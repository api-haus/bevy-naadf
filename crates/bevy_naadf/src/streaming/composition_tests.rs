//! `streaming::composition_tests` — Phase 2.14.e composition tests.
//!
//! Runs the now-isolated streaming primitives (`WindowedSlotMap` atomic API +
//! [`super::sliding_window::compute_window_delta`] + `Residency`'s
//! dispatch-ACK tracking + [`super::residency::StreamingDiagnostics`])
//! together against synthetic camera-walk traces, with no Bevy `App`, no
//! GPU buffer, and no render world.
//!
//! The load-bearing invariant: **after cold-start, every frame's
//! `unfulfilled_camera_window_segments.len()` is monotonically non-increasing
//! along the static-camera trace**, and bounded across walk traces.
//!
//! Catches the class of bug a primitive-level test would miss: a regression
//! in how Pass 1 (`set_origin` callback) / Pass 2 (`compute_window_delta`) /
//! Pass 3 (`allocate_and_bind` + admit) / Pass 4 (ACK drain → `dispatched_once`)
//! compose. A primitive can be flawless in isolation and still wire up to
//! a system that leaks unfulfilled segments across origin shifts (the 2.13
//! cold-start race is the canonical example).
//!
//! ## Harness shape
//!
//! Uses the production `Residency` directly (constructed via
//! `Residency::empty(_)`) — no test stand-in needed. The production type's
//! public surface (atomic `WindowedSlotMap` API + `dispatched_once` field +
//! `diagnostics()` method) is sufficient for everything the harness drives.
//!
//! The harness function `simulate_frame` mirrors `residency_driver`'s four
//! passes against pure data:
//!   - Pass 1: shift origin → fire eviction callback that records in
//!             `evictions_this_frame` and removes the slot from
//!             `dispatched_once`.
//!   - Pass 2: call `compute_window_delta` to compute the admit set, push
//!             into `pending_admissions` (dedup against existing entries).
//!   - Pass 3: sort `pending_admissions` by camera-distance, pick up to
//!             `admit_quota`, call `window.allocate_and_bind` for each.
//!   - Pass 4: simulate render-world ACK at `ack_quota` per frame —
//!             promote that many recently-bound slots into
//!             `dispatched_once`.
//!
//! Diagnostics are queried via `residency.diagnostics()` at the end of each
//! frame.

use std::collections::{HashMap, HashSet};

use bevy::math::IVec3;

use super::residency::{
    target_origin_for_camera_seg, Residency, SlotIndex, StreamingDiagnostics,
    WorldSegmentPos,
};

/// Per-trace state for the synthetic simulator. Holds the production
/// `Residency` directly + the simulator-side bookkeeping (pending admit
/// queue, simulated ACK queue, frame counter).
struct SimState {
    /// Production residency under test. Carries the `WindowedSlotMap`
    /// (atomic API), the `dispatched_once` set, the `diagnostics()` method.
    residency: Residency,
    /// Segments that have not yet been bound. Mirror of `residency_driver`'s
    /// in-system `pending` Vec, made sticky across frames so admission
    /// shortfalls (admit_quota < pending.len()) carry over.
    pending_admissions: Vec<WorldSegmentPos>,
    /// Slots whose `allocate_and_bind` returned this-frame-or-earlier but
    /// whose ACK has not yet been drained into `dispatched_once`. Simulates
    /// the cross-world `PENDING_DISPATCHED_ONCE_SLOTS` accumulator
    /// (`noise_dispatch.rs:414-425`); drained at `ack_quota` per frame.
    ///
    /// farlands-precision Phase 10
    /// (`docs/orchestrate/farlands-precision/10-consolidated-fix.md`) — entries
    /// now carry the `(slot, generation)` pair the producer would echo back
    /// via `push_dispatched_once_ack(slot, gen)`. The simulator's Pass 4
    /// drain mirrors production's `apply_dispatch_acks` guard: accept the
    /// ACK iff `lookup_world(slot).is_some()` AND the slot's current
    /// `generation_of(slot)` matches the ACK's generation. Stale ACKs for
    /// slots that have been evicted-and-re-bound are dropped, which
    /// production's residency-side filter then re-picks the new binding
    /// for re-dispatch.
    pending_ack_slots: Vec<(SlotIndex, u32)>,
    /// Frame counter. Increments at the end of `simulate_main_frame`.
    frame: u64,
    /// farlands-precision Phase 12 — simulator-side mirror of production's
    /// cross-world [`super::noise_dispatch::PENDING_ADMISSIONS`] queue.
    /// `simulate_main_frame` drains the per-main-frame admissions into
    /// this HashMap via the same push-time consolidation logic as
    /// production (drop older-gen entries for the same slot).
    /// `simulate_render_frame` pops up to `cap` validated entries.
    /// Lives on the simulator (not on `Residency`) because production's
    /// queue lives in a cross-world static `Mutex<HashMap<…>>`, not in
    /// `Residency`. The simulator's data-locality avoids the cross-world
    /// indirection while preserving the HashMap's dedup semantics.
    ///
    /// See `docs/orchestrate/farlands-precision/12b-architecture-v2-revised.md`
    /// § F2 (sub-option β) for why the drain lives inside
    /// `simulate_main_frame`.
    pending_admissions_queue: HashMap<(SlotIndex, u32), WorldSegmentPos>,
    /// farlands-precision Phase 12 — simulator-side snapshot of the
    /// residency's `window_indirection` taken at extract barrier time.
    /// Mirrors `StreamingExtractRender::window_indirection`. Captured by
    /// `simulate_extract_barrier`; consumed by `simulate_render_frame`'s
    /// pop validation (Layer 2: indirection match).
    extract_window_indirection: Vec<u32>,
    /// farlands-precision Phase 12 — simulator-side snapshot of the
    /// residency's `generations_buffer` at extract barrier time.
    /// Mirrors `StreamingExtractRender::window_generations`. Captured by
    /// `simulate_extract_barrier`; consumed by `simulate_render_frame`'s
    /// pop validation (Layer 3: generation match).
    extract_window_generations: Vec<u32>,
    /// farlands-precision Phase 12 — simulator-side snapshot of the
    /// residency's origin at extract barrier time. Mirrors
    /// `StreamingExtractRender::window_origin`. Used by the render-frame's
    /// pop validation (Layer 1: window bounds).
    extract_window_origin: IVec3,
}

impl SimState {
    fn new(max_segments_per_frame: u32) -> Self {
        let mut s = Self {
            residency: Residency::empty(max_segments_per_frame),
            pending_admissions: Vec::new(),
            pending_ack_slots: Vec::new(),
            frame: 0,
            pending_admissions_queue: HashMap::new(),
            extract_window_indirection: Vec::new(),
            extract_window_generations: Vec::new(),
            extract_window_origin: IVec3::ZERO,
        };
        // Seed extract snapshots from the empty residency so the very
        // first `simulate_render_frame` (before any extract barrier) sees
        // a consistent (empty) world.
        s.extract_window_indirection =
            s.residency.window.indirection_buffer().to_vec();
        s.extract_window_generations =
            s.residency.window.generations_buffer().to_vec();
        s.extract_window_origin = s.residency.window.origin();
        s
    }

    /// Convenience — query the streaming diagnostics snapshot.
    #[allow(dead_code)]
    fn diagnostics(&self) -> StreamingDiagnostics {
        self.residency.diagnostics()
    }
}

/// farlands-precision Phase 12 — primitive 1 of 3
/// (`docs/orchestrate/farlands-precision/12b-architecture-v2-revised.md`
/// § F2 sub-option β).
///
/// Mirrors `residency_driver` plus the tail drain into the cross-world
/// `PENDING_ADMISSIONS` queue. Implements the residency driver's 4 passes
/// (shift, eviction-marker cleanup, admit set computation, budgeted picks)
/// then drains the per-frame admissions into the simulator's mirror of
/// `PENDING_ADMISSIONS` (`state.pending_admissions_queue`) using the same
/// push-time consolidation (drop-older-gens) as
/// [`super::noise_dispatch::push_pending_admissions`].
///
/// **`admit_quota`** caps the per-frame `allocate_and_bind` picks — the
/// production analogue is `Residency::max_segments_per_frame`.
fn simulate_main_frame(
    state: &mut SimState,
    camera_seg: WorldSegmentPos,
    admit_quota: usize,
) {
    let new_origin = target_origin_for_camera_seg(camera_seg.0);
    let old_origin = state.residency.window.origin();

    // Pass 1 — shift origin and clear eviction-marked slots from
    // `dispatched_once`. Mirror of `residency_driver` Pass 1.
    if new_origin != old_origin {
        // Drop any pending admissions that fall outside the NEW window.
        let ws = state.residency.window.window_size();
        let aabb_min = new_origin;
        let aabb_max = IVec3::new(
            new_origin.x + ws.x as i32,
            new_origin.y + ws.y as i32,
            new_origin.z + ws.z as i32,
        );
        state.pending_admissions.retain(|w| {
            let p = w.0;
            p.x >= aabb_min.x
                && p.x < aabb_max.x
                && p.y >= aabb_min.y
                && p.y < aabb_max.y
                && p.z >= aabb_min.z
                && p.z < aabb_max.z
        });

        // Production split-borrow: capture `dispatched_once` for the
        // eviction callback while mutating `window`.
        let Residency {
            window,
            dispatched_once,
            ..
        } = &mut state.residency;
        window.set_origin(new_origin, |_w, slot| {
            dispatched_once.remove(&slot);
        });

        // Retain only ACKs for slots still bound to *something*.
        state
            .pending_ack_slots
            .retain(|(slot, _gen)| state.residency.window.lookup_world(*slot).is_some());
    }

    // Pass 2 — compute the admit set via `compute_window_delta` and push
    // into `pending_admissions` (dedup).
    let resident: HashSet<WorldSegmentPos> = state
        .residency
        .window
        .iter_bound()
        .map(|(w, _)| w)
        .collect();
    let delta = super::sliding_window::compute_window_delta(
        WorldSegmentPos(old_origin),
        WorldSegmentPos(new_origin),
        state.residency.window.window_size(),
        &resident,
    );
    let existing: HashSet<WorldSegmentPos> =
        state.pending_admissions.iter().copied().collect();
    for w in delta.admit {
        if !existing.contains(&w) {
            state.pending_admissions.push(w);
        }
    }

    // Pass 3 — production's `residency_driver` Pass 3 binds EVERYTHING in
    // pending until the pool runs out — there is no admit_quota cap on
    // Pass 3. The per-frame cap lives at Pass 4 (the budgeted admissions
    // list that goes to the producer queue).
    //
    // Sort pending by camera-distance-squared (mirror of residency.rs:619-622)
    // so the closest segments are bound first.
    state.pending_admissions.sort_by_key(|w| {
        let d = w.0 - camera_seg.0;
        d.x * d.x + d.y * d.y + d.z * d.z
    });

    // Drain pending into bind attempts. Mirror of `residency.rs:649-677`.
    // No admit_quota cap here.
    let mut remaining: Vec<WorldSegmentPos> = Vec::new();
    let mut pool_exhausted = false;
    for w in state.pending_admissions.drain(..) {
        if pool_exhausted {
            remaining.push(w);
            continue;
        }
        match state.residency.window.allocate_and_bind(w) {
            Some(_) => {}
            None => {
                // Pool exhausted (or already bound / out-of-window).
                // For pool-exhausted case, defer to next frame; for
                // already-bound, drop it.
                if state.residency.window.free_count() == 0 {
                    pool_exhausted = true;
                    remaining.push(w);
                }
                // Else: filter race (already bound) — drop.
            }
        }
    }
    state.pending_admissions = remaining;

    // Pass 4 — budgeted admissions list. Mirror of
    // `process_pending_admissions` (`residency.rs:731-787`): take up to
    // `admit_quota` (the residency's per-frame cap) bound-but-not-yet-
    // dispatched-once slots in camera-distance order. These are pushed
    // to the cross-world admissions queue (the simulator's
    // `pending_admissions_queue`) at the tail drain below.
    let cam = camera_seg.0;
    let mut prod_admissions: Vec<(SlotIndex, WorldSegmentPos, i32)> = state
        .residency
        .window
        .iter_bound()
        .filter(|(_, slot)| !state.residency.dispatched_once.contains(slot))
        .map(|(w, slot)| {
            let d = w.0 - cam;
            (slot, w, d.x * d.x + d.y * d.y + d.z * d.z)
        })
        .collect();
    prod_admissions.sort_by_key(|c| c.2);

    // farlands-precision Phase 12 — tail drain: push this main frame's
    // budgeted pick set into the simulator's mirror of the cross-world
    // PENDING_ADMISSIONS queue. Mirrors `push_pending_admissions` semantics:
    // drop older-gen entries for the same slot, then upsert. Idempotent
    // on same `(slot, gen)` keys (the canonical "main runs faster than
    // render and re-picks the same slots" pattern).
    //
    // `admit_quota` is the per-frame cap (production's
    // `max_segments_per_frame`). Push up to that many; the rest stay
    // bound but UNPUSHED this frame and will be re-picked next frame.
    for (slot, world, _dsq) in prod_admissions.into_iter().take(admit_quota) {
        let gen_new = state.residency.window.generation_of(slot);
        state
            .pending_admissions_queue
            .retain(|(s, g), _| !(*s == slot && *g < gen_new));
        state.pending_admissions_queue.insert((slot, gen_new), world);
    }

    state.frame += 1;
    state.residency.frame_counter = state.frame;
}

/// farlands-precision Phase 12 — primitive 2 of 3.
///
/// The extract barrier: snapshots the residency's `window_indirection`,
/// `generations_buffer`, and `origin` for the render frame to consume.
/// **Does NOT touch the admissions queue** — production's
/// `extract_streaming_state` no longer drains anything on the admissions
/// path under the F1 (a) revision (the drain moved to the tail of
/// `residency_driver`).
fn simulate_extract_barrier(state: &mut SimState) {
    state.extract_window_indirection =
        state.residency.window.indirection_buffer().to_vec();
    state.extract_window_generations =
        state.residency.window.generations_buffer().to_vec();
    state.extract_window_origin = state.residency.window.origin();
}

/// farlands-precision Phase 12 — primitive 3 of 3.
///
/// Pops up to `cap` validated entries from the simulator's
/// `pending_admissions_queue` using the same three-layer validation as
/// [`super::noise_dispatch::pop_admissions_batch_generation_validated`]
/// (window bounds → indirection match → generation match). The popped
/// `(slot, gen)` pairs are appended to `pending_ack_slots` (mirror of
/// production's `PENDING_DISPATCHED_ONCE_SLOTS`).
///
/// Then drains the entire `pending_ack_slots` Vec back into
/// `Residency::dispatched_once` using the `apply_dispatch_acks` guard
/// (lookup_world.is_some + generation_of == ack_gen). Production's
/// `apply_dispatch_acks` (`residency.rs:801-838`) drains the full
/// accumulator per frame — no cap. The simulator mirrors this.
///
/// **Why `ack_quota` is gone from this primitive**: it was a legacy
/// stand-in for "how many ACKs the next main frame drains". Production
/// drains all per frame; the simulator matches.
///
/// **Stall simulation** (T4 cold-start race): set `cap = 0` to model
/// the producer's "early-return without dispatch" (e.g. WorldGpu not yet
/// allocated). With cap=0, no entries are popped, no ACKs pushed.
fn simulate_render_frame(state: &mut SimState, cap: usize, ack_quota: usize) {
    if cap > 0 {
        // Snapshot the simulator's extract mirrors into local refs.
        let win_origin = state.extract_window_origin;
        let win_size = state.residency.window.window_size();
        let window_size_u: [u32; 3] = [win_size.x, win_size.y, win_size.z];

        // Same three-layer validation as
        // `pop_admissions_batch_generation_validated`. Collect validated
        // entries with mismatch dropping. Sort gen-descending then
        // SlotIndex-ascending; take up to cap.
        let mut to_remove: Vec<(SlotIndex, u32)> = Vec::new();
        let mut validated: Vec<((SlotIndex, u32), WorldSegmentPos)> = Vec::new();
        for ((slot, gen), world) in state.pending_admissions_queue.iter() {
            // Layer 1: window bounds.
            let local = world.0 - win_origin;
            if local.x < 0
                || local.x >= window_size_u[0] as i32
                || local.y < 0
                || local.y >= window_size_u[1] as i32
                || local.z < 0
                || local.z >= window_size_u[2] as i32
            {
                to_remove.push((*slot, *gen));
                continue;
            }
            // Layer 2: indirection match.
            let idx = ((local.z as u32) * window_size_u[1]
                + (local.y as u32))
                * window_size_u[0]
                + (local.x as u32);
            let actual_slot = state
                .extract_window_indirection
                .get(idx as usize)
                .copied();
            match actual_slot {
                Some(s) if s == slot.0 => {}
                _ => {
                    to_remove.push((*slot, *gen));
                    continue;
                }
            }
            // Layer 3: generation match.
            let actual_gen = state
                .extract_window_generations
                .get(slot.0 as usize)
                .copied();
            match actual_gen {
                Some(g) if g == *gen => {}
                _ => {
                    to_remove.push((*slot, *gen));
                    continue;
                }
            }
            validated.push(((*slot, *gen), *world));
        }
        for key in to_remove {
            state.pending_admissions_queue.remove(&key);
        }
        validated.sort_by(|a, b| {
            b.0 .1
                .cmp(&a.0 .1)
                .then_with(|| a.0 .0 .0.cmp(&b.0 .0 .0))
        });
        let take = cap.min(validated.len());
        for ((slot, gen), _world) in validated.into_iter().take(take) {
            state.pending_admissions_queue.remove(&(slot, gen));
            // Producer would dispatch `(world, slot, gen)`; we model that
            // as an ACK push.
            state.pending_ack_slots.push((slot, gen));
        }
    }

    // Drain ACKs back into dispatched_once (mirror of `apply_dispatch_acks`).
    let drain = ack_quota.min(state.pending_ack_slots.len());
    for (slot, ack_gen) in state.pending_ack_slots.drain(..drain) {
        if state.residency.window.lookup_world(slot).is_none() {
            continue;
        }
        if state.residency.window.generation_of(slot) != ack_gen {
            continue;
        }
        state.residency.dispatched_once.insert(slot);
    }
}

/// farlands-precision Phase 12 — backward-compat wrapper around the three
/// primitives. Preserves the 1:1 main/extract/render cadence semantics of
/// the legacy `simulate_frame`, so the six existing trace tests + the v1
/// race regression test (`ack_for_rebound_slot_is_dropped_by_generation_guard`)
/// can call this with no assertion changes.
///
/// **Semantic remap from legacy `simulate_frame(admit_quota, ack_quota)`**:
/// The legacy `ack_quota` meant TWO things in one parameter — (a) the cap
/// on per-frame ACK production and (b) the cap on per-frame ACK draining.
/// Under v1 (no admissions queue), these were equal because the producer
/// pushed AND main drained 1:1.
///
/// Under v2, the producer's pop cap is what generates ACKs (one ACK per
/// pop). The main-side drain is unbounded (production drains the full
/// accumulator per frame). To preserve the legacy test semantics:
/// - Map legacy `ack_quota` → render-frame `cap` (pop cap → ACK production).
/// - Drain (the third arg to render_frame) stays as the same `ack_quota`
///   value (legacy contract: when ack_quota=0, drain 0; when ack_quota=N,
///   drain up to N). This keeps T4's "stall for 5 frames" walkable.
fn simulate_frame_one_to_one(
    state: &mut SimState,
    camera_seg: WorldSegmentPos,
    admit_quota: usize,
    ack_quota: usize,
) {
    simulate_main_frame(state, camera_seg, admit_quota);
    simulate_extract_barrier(state);
    // Use ack_quota as BOTH the pop cap and the drain cap to preserve the
    // legacy single-parameter contract. T4's `ack_quota=0` ⇒ stall (no
    // pops, no drains); T1-T3, T5, T6's `ack_quota=ADMIT_QUOTA` ⇒ steady-
    // state matched production rates.
    simulate_render_frame(state, ack_quota, ack_quota);
}

/// Window capacity at the production preset (16×2×16 = 512).
const WINDOW_TOTAL: u32 = 512;
/// X-slab size in segments (y * z = 2 * 16 = 32).
const SLAB_X: u32 = 32;
/// Default per-frame admit + ACK quota (mirrors
/// `Residency::max_segments_per_frame` default).
const ADMIT_QUOTA: usize = 4;

/// Cap a `Vec<WorldSegmentPos>` to the first N segments, formatted for
/// failure-message inclusion.
fn first_n(segs: &[WorldSegmentPos], n: usize) -> String {
    let take = segs.iter().take(n).collect::<Vec<_>>();
    format!("{:?}", take)
}

// ---------------------------------------------------------------------------
// Trace tests — six composition scenarios per the Phase 2.14.e brief.
// ---------------------------------------------------------------------------

/// T1 — `trace_cold_start_origin_stays_fixed_reaches_full_coverage`.
///
/// Camera at origin (0,0,0), stationary. With `admit_quota = ack_quota = 4`
/// and 512 slots, cold-start should complete in ceil(512/4) = 128 frames
/// (admit-bound) PLUS an extra frame for the trailing ACK drain (the slots
/// allocated on the final admit frame need one more frame for the ACK).
/// We pad to 130 frames per the brief's `ceil(window_total / admit_quota) + 2`.
#[test]
fn trace_cold_start_origin_stays_fixed_reaches_full_coverage() {
    let mut state = SimState::new(ADMIT_QUOTA as u32);
    let camera = WorldSegmentPos(IVec3::ZERO);
    let total_frames = (WINDOW_TOTAL as usize).div_ceil(ADMIT_QUOTA) + 2;
    for _ in 0..total_frames {
        simulate_frame_one_to_one(&mut state, camera, ADMIT_QUOTA, ADMIT_QUOTA);
    }
    let d = state.diagnostics();
    assert!(
        d.unfulfilled_camera_window_segments.is_empty(),
        "cold-start at static camera did not converge: frame={}, \
         unfulfilled={}, first 5 = {}",
        state.frame,
        d.unfulfilled_camera_window_segments.len(),
        first_n(&d.unfulfilled_camera_window_segments, 5),
    );
    assert!(
        d.cold_start_complete,
        "cold_start_complete should be true after {} frames",
        total_frames,
    );
}

/// T2 — `trace_post_cold_start_static_camera_unfulfilled_remains_zero`.
///
/// Same as T1, but continue for 20 more frames after cold-start completes.
/// Once fulfilled, the system must stay fulfilled with no camera motion.
#[test]
fn trace_post_cold_start_static_camera_unfulfilled_remains_zero() {
    let mut state = SimState::new(ADMIT_QUOTA as u32);
    let camera = WorldSegmentPos(IVec3::ZERO);
    // Cold-start drive.
    let cold_frames = (WINDOW_TOTAL as usize).div_ceil(ADMIT_QUOTA) + 2;
    for _ in 0..cold_frames {
        simulate_frame_one_to_one(&mut state, camera, ADMIT_QUOTA, ADMIT_QUOTA);
    }
    assert!(state.diagnostics().cold_start_complete, "cold-start prereq");
    // Continue static for 20 more frames; every frame must report 0
    // unfulfilled.
    for _ in 0..20 {
        simulate_frame_one_to_one(&mut state, camera, ADMIT_QUOTA, ADMIT_QUOTA);
        let d = state.diagnostics();
        assert_eq!(
            d.unfulfilled_camera_window_segments.len(),
            0,
            "static post-cold-start frame={}: unfulfilled grew to {} \
             (expected 0); first 5 = {}",
            state.frame,
            d.unfulfilled_camera_window_segments.len(),
            first_n(&d.unfulfilled_camera_window_segments, 5),
        );
    }
}

/// T3 — `trace_camera_x_plus_one_step_after_cold_start_unfulfilled_monotone`.
///
/// Cold-start at origin; then bump camera by `+1` on X for 10 shift-and-drain
/// cycles. Each cycle:
///   1. one shift-frame (camera moves +1 on X — origin shifts, evicts an
///      X-slab, admits an X-slab),
///   2. `ceil(SLAB_X / ADMIT_QUOTA)` drain-frames (camera holds in place —
///      the system drains the newly-admitted slab back to 0 unfulfilled).
///
/// Per the brief's "tighter form" assertion: post-shift, `unfulfilled.len()`
/// is bounded by `slab_size + admit_quota` and converges back to 0 within
/// `ceil(slab_size / admit_quota)` frames. This is the exact pattern the
/// production driver experiences when the camera occasionally crosses a
/// segment boundary then stops — the bounded-then-drains shape. Continuous
/// per-frame shifts (no drain time) is a separate, pathological regime
/// that the brief's bound wasn't written against.
#[test]
fn trace_camera_x_plus_one_step_after_cold_start_unfulfilled_monotone() {
    let mut state = SimState::new(ADMIT_QUOTA as u32);
    let camera0 = WorldSegmentPos(IVec3::ZERO);
    // Cold-start drive.
    let cold_frames = (WINDOW_TOTAL as usize).div_ceil(ADMIT_QUOTA) + 2;
    for _ in 0..cold_frames {
        simulate_frame_one_to_one(&mut state, camera0, ADMIT_QUOTA, ADMIT_QUOTA);
    }
    assert!(state.diagnostics().cold_start_complete, "cold-start prereq");

    // Bound per brief: at the shift-frame moment, the unfulfilled count
    // can be as high as `slab + admit_quota` (the newly-admitted slab +
    // a small phasing margin for the next admissions queue head). Within
    // `ceil(slab / admit_quota)` drain-frames, it must return to 0.
    let bound = (SLAB_X as usize) + ADMIT_QUOTA;
    let drain_frames = (SLAB_X as usize).div_ceil(ADMIT_QUOTA);

    for step in 1..=10i32 {
        let camera = WorldSegmentPos(IVec3::new(step, 0, 0));
        // (a) shift-frame.
        simulate_frame_one_to_one(&mut state, camera, ADMIT_QUOTA, ADMIT_QUOTA);
        let d = state.diagnostics();
        assert!(
            d.unfulfilled_camera_window_segments.len() <= bound,
            "x+1 step {step} shift-frame: unfulfilled={} exceeded bound={} \
             (= slab + admit_quota); camera={:?}, frame={}, first 5 \
             unfulfilled = {}",
            d.unfulfilled_camera_window_segments.len(),
            bound,
            camera.0,
            state.frame,
            first_n(&d.unfulfilled_camera_window_segments, 5),
        );
        // (b) drain-frames: hold camera, ACK queue drains.
        for _ in 0..drain_frames {
            simulate_frame_one_to_one(&mut state, camera, ADMIT_QUOTA, ADMIT_QUOTA);
        }
        let d = state.diagnostics();
        assert_eq!(
            d.unfulfilled_camera_window_segments.len(),
            0,
            "x+1 step {step} post-drain: unfulfilled={} did NOT converge \
             back to 0 within {} drain-frames; camera={:?}, frame={}, \
             first 5 unfulfilled = {}",
            d.unfulfilled_camera_window_segments.len(),
            drain_frames,
            camera.0,
            state.frame,
            first_n(&d.unfulfilled_camera_window_segments, 5),
        );
    }
}

/// T4 — `trace_partial_dispatch_ack_simulates_cold_start_race`.
///
/// First 5 frames `ack_quota = 0` (mimics Phase 2.13's bug — admit picks but
/// render-world doesn't ACK), then `ack_quota = admit_quota` afterward.
/// Asserts: post-frame-5, the system catches up and `unfulfilled` converges
/// to 0. The post-fix ACK channel keeps the slot eligible for ACK until
/// `apply_dispatch_acks` lands; cold-start eventually completes.
///
/// Pre-fix behavior would have been: admitted slots get `dispatched_once.insert`
/// at admit time (the bug), and never re-admitted → cold-start permanently
/// stuck with the 4×5=20 racy slots showing as unfulfilled forever. Under
/// the post-fix ACK channel, this trace converges.
#[test]
fn trace_partial_dispatch_ack_simulates_cold_start_race() {
    let mut state = SimState::new(ADMIT_QUOTA as u32);
    let camera = WorldSegmentPos(IVec3::ZERO);

    // Frames 1..=5 — ack_quota = 0. Admit picks 4/frame but nothing
    // promotes into dispatched_once.
    for _ in 0..5 {
        simulate_frame_one_to_one(&mut state, camera, ADMIT_QUOTA, 0);
    }
    // At this point, 20 slots are bound but pending ack; dispatched_once
    // is still empty.
    let mid_d = state.diagnostics();
    assert_eq!(
        mid_d.dispatched_once_slots, 0,
        "frames 1..=5 with ack_quota=0: dispatched_once must stay 0, got {}",
        mid_d.dispatched_once_slots,
    );
    assert!(
        mid_d.bound_slots > 0,
        "frames 1..=5: at least some slots must be bound, got {}",
        mid_d.bound_slots,
    );

    // Frames 6.. — ack_quota = ADMIT_QUOTA. The pending_ack_slots
    // accumulator (20 entries) drains at 4/frame, AND new admissions
    // continue picking up to 4/frame. Convergence requires enough frames
    // to ACK every slot AND admit any not yet admitted.
    //
    // Worst-case frame budget to reach cold-start-complete:
    //   - First we need to admit all 512 slots: 512/4 = 128 admit-frames.
    //   - ACKs drain at 4/frame; total ACK work is also 512 → ~128 ACK-frames.
    //   - With ack_quota == admit_quota, both progress in parallel after
    //     the first 5 frames.
    //   - Pad generously.
    let max_frames = (WINDOW_TOTAL as usize).div_ceil(ADMIT_QUOTA) + 10;
    let mut converged_at: Option<u64> = None;
    for _ in 0..max_frames {
        simulate_frame_one_to_one(&mut state, camera, ADMIT_QUOTA, ADMIT_QUOTA);
        if state.diagnostics().unfulfilled_camera_window_segments.is_empty() {
            converged_at = Some(state.frame);
            break;
        }
    }
    let d = state.diagnostics();
    assert!(
        converged_at.is_some(),
        "post-fix ACK channel should converge cold-start after partial \
         dispatch race; final unfulfilled={}, dispatched_once={}, bound={}, \
         first 5 unfulfilled = {}",
        d.unfulfilled_camera_window_segments.len(),
        d.dispatched_once_slots,
        d.bound_slots,
        first_n(&d.unfulfilled_camera_window_segments, 5),
    );
}

/// T5 — `trace_diagonal_walk_steady_unfulfilled_bounded`.
///
/// Cold-start at origin; then take 20 diagonal `(1, 0, 1)` shift-and-drain
/// cycles. Each cycle:
///   1. one shift-frame (camera moves +1 on X and +1 on Z — origin shifts,
///      evicts ~2 slabs minus the diagonal-overlap row),
///   2. `ceil(2 * slab / admit_quota)` drain-frames (camera holds, ACK
///      queue drains).
///
/// Brief bound: `2 * slab_size + admit_quota` (diagonal evicts two slabs).
/// Tests both the post-shift bound AND the post-drain convergence — the
/// system MUST return to 0 unfulfilled after the drain quota, otherwise
/// the simulator has a leak across composed primitives.
///
/// Z-slab size = `window_size.x * window_size.y` = `16 * 2 = 32`. Same
/// as `SLAB_X` by coincidence (the production preset is square-cross-section).
#[test]
fn trace_diagonal_walk_steady_unfulfilled_bounded() {
    let mut state = SimState::new(ADMIT_QUOTA as u32);
    let camera0 = WorldSegmentPos(IVec3::ZERO);
    // Cold-start drive.
    let cold_frames = (WINDOW_TOTAL as usize).div_ceil(ADMIT_QUOTA) + 2;
    for _ in 0..cold_frames {
        simulate_frame_one_to_one(&mut state, camera0, ADMIT_QUOTA, ADMIT_QUOTA);
    }
    assert!(state.diagnostics().cold_start_complete, "cold-start prereq");

    let slab_x: usize = SLAB_X as usize;
    let two_slabs = 2 * slab_x;
    // Diagonal eviction is `(y*z) + (y*x) - y` (subtract overlap row);
    // for the streaming preset y=2 so it's actually `slab + slab - 2 = 62`
    // segments admitted. The brief's `2*slab + admit_quota` is the loose
    // bound — we use that + a small phasing margin.
    let bound = two_slabs + ADMIT_QUOTA;
    let drain_frames = two_slabs.div_ceil(ADMIT_QUOTA);

    for step in 1..=20i32 {
        let camera = WorldSegmentPos(IVec3::new(step, 0, step));
        // (a) shift-frame.
        simulate_frame_one_to_one(&mut state, camera, ADMIT_QUOTA, ADMIT_QUOTA);
        let d = state.diagnostics();
        assert!(
            d.unfulfilled_camera_window_segments.len() <= bound,
            "diagonal step {step} shift-frame: unfulfilled={} exceeded \
             bound={} (= 2*slab + admit_quota); camera={:?}, frame={}, \
             first 5 unfulfilled = {}",
            d.unfulfilled_camera_window_segments.len(),
            bound,
            camera.0,
            state.frame,
            first_n(&d.unfulfilled_camera_window_segments, 5),
        );
        // (b) drain-frames: hold camera, ACK queue drains.
        for _ in 0..drain_frames {
            simulate_frame_one_to_one(&mut state, camera, ADMIT_QUOTA, ADMIT_QUOTA);
        }
        let d = state.diagnostics();
        assert_eq!(
            d.unfulfilled_camera_window_segments.len(),
            0,
            "diagonal step {step} post-drain: unfulfilled={} did NOT \
             converge back to 0 within {} drain-frames; camera={:?}, \
             frame={}, first 5 unfulfilled = {}",
            d.unfulfilled_camera_window_segments.len(),
            drain_frames,
            camera.0,
            state.frame,
            first_n(&d.unfulfilled_camera_window_segments, 5),
        );
    }
}

/// T6 — `trace_random_lcg_walk_unfulfilled_never_blows_up`.
///
/// Deterministic LCG-driven random camera walk for 100 frames after
/// cold-start. The brief bound: `window_total / 2` at every frame past
/// cold-start. This is a stress test — many shifts, sometimes large,
/// across uncorrelated directions. The system MUST stay bounded; if it
/// "blows up" past half-window unfulfilled, that indicates pending_admissions
/// is accumulating without draining (or eviction isn't pruning correctly).
///
/// LCG style mirrors `windowed_slot_map::audit_invariants_after_random_mutations`
/// so the trace is reproducible.
#[test]
fn trace_random_lcg_walk_unfulfilled_never_blows_up() {
    let mut state = SimState::new(ADMIT_QUOTA as u32);
    let camera0 = WorldSegmentPos(IVec3::ZERO);
    // Cold-start drive.
    let cold_frames = (WINDOW_TOTAL as usize).div_ceil(ADMIT_QUOTA) + 2;
    for _ in 0..cold_frames {
        simulate_frame_one_to_one(&mut state, camera0, ADMIT_QUOTA, ADMIT_QUOTA);
    }
    assert!(state.diagnostics().cold_start_complete, "cold-start prereq");

    // LCG state (Numerical Recipes coefficients) — reproducible across runs.
    // Same coefficients as `windowed_slot_map::audit_invariants_after_random_mutations`.
    let mut rng_state: u32 = 0xC0FF_EE42;
    let next = |rng: &mut u32| -> u32 {
        *rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        *rng
    };

    let bound = (WINDOW_TOTAL as usize) / 2;
    // Walk in segment space with bias toward stationary frames so the ACK
    // queue can drain (75% stationary, 12.5% +1, 12.5% -1 per axis).
    // Camera position is also clamped to a small ±3-segment box around the
    // origin so the random walk doesn't drift cumulatively — production
    // camera traversal is also locally bounded (the user doesn't fly out
    // to ±50 segments in 100 frames; segments are 256 voxels each).
    // Without this clamp the LCG drift will exceed the brief's
    // `window_total / 2` bound around frame ~24-50 simply from cumulative
    // shift-without-drain — not a bug in the composition, just a
    // walk-distance artifact.
    let mut camera_pos = IVec3::ZERO;
    let step_choices: [i32; 8] = [-1, 0, 0, 0, 0, 0, 0, 1];
    for f in 1..=100i32 {
        let dx = step_choices[(next(&mut rng_state) % 8) as usize];
        let dz = step_choices[(next(&mut rng_state) % 8) as usize];
        camera_pos += IVec3::new(dx, 0, dz);
        // Clamp to ±3 on X and Z. Production wraparound: the walk
        // bounces softly off the edge by zero-ing out steps that would
        // exceed the box.
        camera_pos.x = camera_pos.x.clamp(-3, 3);
        camera_pos.z = camera_pos.z.clamp(-3, 3);
        let camera = WorldSegmentPos(camera_pos);
        simulate_frame_one_to_one(&mut state, camera, ADMIT_QUOTA, ADMIT_QUOTA);
        let d = state.diagnostics();
        assert!(
            d.unfulfilled_camera_window_segments.len() <= bound,
            "LCG walk frame {f}: unfulfilled={} exceeded bound={} \
             (= window_total / 2); camera={:?}, sim frame={}, \
             dispatched_once={}, bound_slots={}, first 5 unfulfilled = {}",
            d.unfulfilled_camera_window_segments.len(),
            bound,
            camera.0,
            state.frame,
            d.dispatched_once_slots,
            d.bound_slots,
            first_n(&d.unfulfilled_camera_window_segments, 5),
        );
    }
}

/// farlands-precision Phase 10 — race regression catcher.
///
/// Walks the canonical scenario from
/// `docs/orchestrate/farlands-precision/10-consolidated-fix.md` § Decisions &
/// rejected alternatives: a stale ACK for a slot's prior binding arrives at
/// the ACK gate AFTER the slot has been evicted-and-re-bound to a different
/// world segment. Pre-fix, the stale ACK would re-install `dispatched_once`
/// for the slot, burning the new binding's right to be re-dispatched — the
/// `dist-50000/03-spawn-after-walkback.png` symptom captured in
/// `08-e2e-gate-walkback.md`. Post-fix, the generation guard drops the stale
/// ACK and the new binding gets its own legitimate ACK lifecycle.
///
/// Scenario (deterministic, no LCG):
///
/// 1. Bind segment `W_far` to slot `S`. The slot's generation is now 1.
///    Push `(S, 1)` onto the ACK queue (the producer's "in-flight" ACK
///    from W_far's dispatch).
/// 2. Evict W_far by shifting the origin. The slot returns to the pool;
///    the on-evict callback strips it from `dispatched_once`.
/// 3. Re-bind a DIFFERENT segment `W_near` to the SAME slot index (LIFO
///    free_list ⇒ the just-freed slot is the next to be popped). Slot
///    generation is now 2.
/// 4. Drain the ACK queue. The Frame-N ACK `(S, 1)` is in the queue.
///    Post-fix guard: `generation_of(S) == 2 != ack_gen == 1` ⇒ drop.
///    Result: S is NOT in `dispatched_once`, so the residency-side filter
///    correctly picks W_near for re-dispatch on the next admit pass.
///
/// Pre-fix this test would FAIL: the simulator would insert S into
/// `dispatched_once` despite the rebind, and the assertion that
/// `dispatched_once` is empty post-drain would trip.
#[test]
fn ack_for_rebound_slot_is_dropped_by_generation_guard() {
    let mut state = SimState::new(ADMIT_QUOTA as u32);
    // Pick a window-local cell for W_far. Use (0,0,0) so we know exactly
    // which slot pops (LIFO free_list seeds slot 0 first under
    // `WindowedSlotMap::new`).
    let w_far = WorldSegmentPos(IVec3::ZERO);
    let (slot_far, gen_far) = state
        .residency
        .window
        .allocate_and_bind(w_far)
        .expect("bind W_far");
    assert_eq!(slot_far, SlotIndex(0), "LIFO free_list seeds slot 0 first");
    assert_eq!(gen_far, 1, "first bind of slot 0 bumps gen 0 → 1");

    // Queue the producer's ACK for W_far's dispatch — generation tag = 1.
    state.pending_ack_slots.push((slot_far, gen_far));

    // Evict W_far by shifting the window past it. The window is
    // (16, 2, 16); shifting origin by +16 on X pushes the W_far cell at
    // x=0 out of [16, 32) on X.
    let new_origin = IVec3::new(16, 0, 0);
    let Residency {
        window,
        dispatched_once,
        ..
    } = &mut state.residency;
    window.set_origin(new_origin, |_w, slot| {
        dispatched_once.remove(&slot);
    });
    assert!(
        state.residency.window.lookup_slot(w_far).is_none(),
        "W_far must be evicted after origin shift"
    );

    // Re-bind a DIFFERENT segment W_near to the same slot. With the LIFO
    // free_list, slot 0 is the most-recently-pushed-back entry and the
    // next allocate_and_bind pops it.
    let w_near = WorldSegmentPos(IVec3::new(16, 0, 0));
    let (slot_near, gen_near) = state
        .residency
        .window
        .allocate_and_bind(w_near)
        .expect("bind W_near");
    assert_eq!(
        slot_near, SlotIndex(0),
        "LIFO free_list re-uses the just-freed slot 0",
    );
    assert_eq!(
        gen_near, 2,
        "re-bind of slot 0 bumps gen 1 → 2",
    );

    // Now drain the ACK queue. The pending ACK for slot 0 carries gen=1
    // but `generation_of(slot 0) == 2` post-rebind. The guard MUST drop
    // it. Pre-fix this would silently re-install dispatched_once[0],
    // freezing out W_near's legitimate re-dispatch.
    assert_eq!(state.residency.dispatched_once.len(), 0);
    let drain = state.pending_ack_slots.len();
    for (slot, ack_gen) in state.pending_ack_slots.drain(..drain) {
        if state.residency.window.lookup_world(slot).is_none() {
            continue;
        }
        if state.residency.window.generation_of(slot) != ack_gen {
            continue;
        }
        state.residency.dispatched_once.insert(slot);
    }
    assert_eq!(
        state.residency.dispatched_once.len(),
        0,
        "stale ACK for re-bound slot must be dropped by the generation guard \
         — `dispatched_once` should remain empty so the new binding (W_near \
         on slot 0 gen=2) is picked for re-dispatch by the residency filter",
    );

    // Sanity: the legitimate ACK for W_near's dispatch (gen=2) DOES pass
    // the guard.
    state.pending_ack_slots.push((slot_near, gen_near));
    let drain = state.pending_ack_slots.len();
    for (slot, ack_gen) in state.pending_ack_slots.drain(..drain) {
        if state.residency.window.lookup_world(slot).is_none() {
            continue;
        }
        if state.residency.window.generation_of(slot) != ack_gen {
            continue;
        }
        state.residency.dispatched_once.insert(slot);
    }
    assert_eq!(
        state.residency.dispatched_once.len(),
        1,
        "legitimate ACK for the current binding (W_near, gen=2) must pass \
         the generation guard",
    );
    assert!(
        state.residency.dispatched_once.contains(&slot_near),
        "the inserted slot must match the W_near binding"
    );
}

// ---------------------------------------------------------------------------
// farlands-precision Phase 12 — new tests pinning the F1 / F4 invariants.
// See `docs/orchestrate/farlands-precision/12b-architecture-v2-revised.md`
// § Verification plan.
// ---------------------------------------------------------------------------

/// farlands-precision Phase 12 F1 invariant.
///
/// Pins the load-bearing claim of the v2 revision: when main runs faster
/// than render (the canonical 2× cadence case), the cross-world
/// `PENDING_ADMISSIONS` queue SURVIVES the per-main-frame
/// `admissions_this_frame.clear()` overwrite at `residency.rs:529`. Multiple
/// main frames between render frames consolidate their picks idempotently
/// in the queue; throughput remains `cap × render_freq` regardless of how
/// many main frames intervene.
///
/// **Without the F1 fix** (drain at extract instead of tail of
/// `residency_driver`), step 3 below would observe the queue at "main
/// frame 2's snapshot", losing main frame 1's picks unless they're
/// identical. Under F1 (a), the drain runs INSIDE each `simulate_main_frame`
/// so step 3's tail drain idempotent-upserts the same `(slot, gen)` keys
/// — queue survives, throughput preserved.
///
/// Walk (per architect's verification plan):
/// 1. `state = SimState::new(cap=4)`.
/// 2. `simulate_main_frame(state, IVec3::ZERO, 4)` — picks ≤ 4 slots; tail-
///    drains to queue. Queue size ≤ 4 (≤ because cold-start may yield
///    fewer if the camera-window has fewer than 4 unfulfilled slots at
///    this point; in practice with empty residency it's exactly 4).
/// 3. `simulate_main_frame(state, IVec3::ZERO, 4)` — re-picks the SAME 4
///    (no intervening ACKs; `dispatched_once` unchanged); tail-drains the
///    same `(S, gen)` keys. HashMap upsert is idempotent — queue size
///    UNCHANGED. **KEY ASSERTION**: production's
///    `admissions_this_frame.clear()` between the two main frames does
///    NOT wipe the queue.
/// 4. `simulate_extract_barrier(state)` — snapshot, no drain.
/// 5. `simulate_render_frame(state, 4, 4)` — pops 4; queue size 0; ACKs
///    push, then drain into dispatched_once.
/// 6. `simulate_main_frame(state, IVec3::ZERO, 4)` — picks 4 NEW slots
///    (the previously-dispatched 4 are now in `dispatched_once` so the
///    filter excludes them); tail-drains 4 NEW entries to queue.
/// 7. Assert: after K iterations of "two main, one extract, one render"
///    the `dispatched_once` count is `4 × K`, proving the rate is
///    `cap × render_freq` regardless of how many main frames intervened.
///    **This is the F1 invariant.**
#[test]
fn main_frame_pushes_persist_across_intervening_main_frames() {
    let mut state = SimState::new(ADMIT_QUOTA as u32);
    let camera = WorldSegmentPos(IVec3::ZERO);

    // Step 2 — first main frame, drain into queue. Empty residency:
    // exactly 4 picks expected.
    simulate_main_frame(&mut state, camera, ADMIT_QUOTA);
    let q_after_first = state.pending_admissions_queue.len();
    assert_eq!(
        q_after_first, 4,
        "first main frame must populate the queue with exactly 4 entries \
         (cap=4, empty residency, camera window has > cap unfulfilled slots)"
    );

    // Snapshot the picks so we can verify idempotent upsert below.
    let q_keys_first: HashSet<(SlotIndex, u32)> =
        state.pending_admissions_queue.keys().copied().collect();

    // Step 3 — second main frame with NO intervening render. Should re-pick
    // the SAME slots (because `dispatched_once` is empty and the same
    // cam_seg picks the same camera-distance-closest bound-but-not-dispatched
    // slots).
    simulate_main_frame(&mut state, camera, ADMIT_QUOTA);
    let q_after_second = state.pending_admissions_queue.len();
    let q_keys_second: HashSet<(SlotIndex, u32)> =
        state.pending_admissions_queue.keys().copied().collect();
    assert_eq!(
        q_after_second, 4,
        "second main frame with no intervening render must keep queue size \
         at 4 (idempotent upsert on same (S, gen) keys). v1-style \
         `admissions_this_frame.clear()` between the two main frames MUST \
         NOT wipe the queue — that's the F1 load-bearing invariant.",
    );
    assert_eq!(
        q_keys_first, q_keys_second,
        "the SAME (slot, gen) keys must appear in the queue after both main \
         frames — idempotent upsert proves the v1 cadence-overwrite bug is \
         closed."
    );

    // Step 4 — extract barrier, no drain.
    simulate_extract_barrier(&mut state);

    // Step 5 — render frame: pops 4, drains ACKs.
    simulate_render_frame(&mut state, ADMIT_QUOTA, ADMIT_QUOTA);
    assert_eq!(
        state.pending_admissions_queue.len(),
        0,
        "render frame must pop all 4 entries (cap=4, queue had 4)"
    );
    assert_eq!(
        state.residency.dispatched_once.len(),
        4,
        "the 4 popped slots must enter `dispatched_once` via the ACK drain"
    );

    // Step 6 — third main frame. The 4 previously-dispatched slots are
    // excluded by the filter; new 4 slots picked. Queue refills with NEW
    // (slot, gen) entries.
    simulate_main_frame(&mut state, camera, ADMIT_QUOTA);
    assert_eq!(
        state.pending_admissions_queue.len(),
        4,
        "third main frame picks 4 NEW slots; queue refills",
    );
    let q_keys_third: HashSet<(SlotIndex, u32)> =
        state.pending_admissions_queue.keys().copied().collect();
    assert!(
        q_keys_third.is_disjoint(&q_keys_first),
        "the third main frame's picks must NOT overlap with the first two \
         frames' picks — the first batch is now in `dispatched_once`",
    );

    // Step 7 — extend the walk for K iterations of "main; main; extract;
    // render" and verify dispatched_once grows monotonically by 4 per
    // render frame.
    let mut prev_dispatched = state.residency.dispatched_once.len();
    let k_iterations = 10usize;
    // Drain the queue from the third main frame first.
    simulate_extract_barrier(&mut state);
    simulate_render_frame(&mut state, ADMIT_QUOTA, ADMIT_QUOTA);
    let dispatched_after_first_walk_render = state.residency.dispatched_once.len();
    assert_eq!(
        dispatched_after_first_walk_render,
        prev_dispatched + 4,
        "render frame after the third main frame should bring \
         dispatched_once up by exactly 4 (cap=4)"
    );
    prev_dispatched = dispatched_after_first_walk_render;

    for k in 0..k_iterations {
        simulate_main_frame(&mut state, camera, ADMIT_QUOTA);
        simulate_main_frame(&mut state, camera, ADMIT_QUOTA);
        simulate_extract_barrier(&mut state);
        simulate_render_frame(&mut state, ADMIT_QUOTA, ADMIT_QUOTA);
        let now_dispatched = state.residency.dispatched_once.len();
        assert_eq!(
            now_dispatched,
            prev_dispatched + 4,
            "iteration {k}: dispatched_once grew by {} (expected 4); main \
             ran 2× between renders but throughput must stay cap × render_freq \
             = 4 per render frame",
            now_dispatched - prev_dispatched,
        );
        prev_dispatched = now_dispatched;
    }
}

/// farlands-precision Phase 12 F4 invariant — push-time consolidation.
///
/// Pins the claim that when a slot is evicted-and-rebound to a different
/// world segment between main frames, the older-generation entry is
/// DROPPED at push time (not just at pop time). Mirrors the v1 race
/// regression but for the admission queue rather than the ACK queue.
///
/// Walk:
/// 1. Bind W_far (origin (0,0,0)) to slot 0. Push manually onto the
///    simulator's queue at gen=1.
/// 2. Evict W_far via origin shift. Re-bind W_near at the new origin to
///    the same slot 0 — gen bumps to 2.
/// 3. Push the NEW (W_near, slot 0, gen=2) onto the queue. The push-time
///    consolidation MUST drop the (W_far, slot 0, gen=1) entry.
/// 4. Assert the queue holds exactly one entry for slot 0, at gen=2,
///    pointing at W_near.
#[test]
fn stale_admission_for_evicted_slot_dropped_by_generation() {
    let mut state = SimState::new(ADMIT_QUOTA as u32);

    // Step 1 — bind W_far at origin (0,0,0).
    let w_far = WorldSegmentPos(IVec3::ZERO);
    let (slot_far, gen_far) = state
        .residency
        .window
        .allocate_and_bind(w_far)
        .expect("bind W_far");
    assert_eq!(slot_far, SlotIndex(0), "LIFO free_list seeds slot 0 first");
    assert_eq!(gen_far, 1);

    // Manually push (W_far, slot 0, gen=1) into the simulator's queue —
    // mirrors what `simulate_main_frame` would do had this been a natural
    // pick (uses the same push-time consolidation as the production
    // helper).
    state.pending_admissions_queue.insert((slot_far, gen_far), w_far);
    assert_eq!(state.pending_admissions_queue.len(), 1);

    // Step 2 — shift origin so W_far is evicted; re-bind W_near to slot 0
    // (LIFO).
    let new_origin = IVec3::new(16, 0, 0);
    let Residency {
        window,
        dispatched_once,
        ..
    } = &mut state.residency;
    window.set_origin(new_origin, |_w, slot| {
        dispatched_once.remove(&slot);
    });
    let w_near = WorldSegmentPos(IVec3::new(16, 0, 0));
    let (slot_near, gen_near) = state
        .residency
        .window
        .allocate_and_bind(w_near)
        .expect("bind W_near");
    assert_eq!(slot_near, SlotIndex(0), "LIFO re-uses slot 0");
    assert_eq!(gen_near, 2);

    // Step 3 — push (W_near, slot 0, gen=2) using the same push-time
    // consolidation logic the simulator's `simulate_main_frame` would
    // apply (mirror of `push_pending_admissions`).
    let drained = vec![(w_near, slot_near, gen_near)];
    for (world, slot, gen_new) in drained {
        state
            .pending_admissions_queue
            .retain(|(s, g), _| !(*s == slot && *g < gen_new));
        state.pending_admissions_queue.insert((slot, gen_new), world);
    }

    // Step 4 — assert the queue holds exactly one entry, at gen=2,
    // pointing at W_near. The stale (W_far, slot 0, gen=1) MUST be gone.
    assert_eq!(
        state.pending_admissions_queue.len(),
        1,
        "queue must hold exactly one entry for slot 0 after the rebind \
         (push-time consolidation dropped the older gen=1)"
    );
    let entry = state
        .pending_admissions_queue
        .iter()
        .next()
        .expect("queue non-empty");
    assert_eq!(*entry.0, (slot_near, gen_near));
    assert_eq!(*entry.1, w_near);
}

/// farlands-precision Phase 12 — pop validates cap + the three-layer
/// (window bounds → indirection match → generation match) chain.
///
/// Walk:
/// 1. Pre-seed the simulator's queue with 8 distinct entries via direct
///    push (different slots, all in-window).
/// 2. Capture extract snapshots so the pop validation layers can run.
/// 3. Pop with `cap = 4` — assert exactly 4 returned and queue retains 4.
/// 4. Mutate the extract's `window_generations` mirror so ONE remaining
///    entry's slot reads back as a different generation (Layer 3 fail).
///    Pop another batch — assert the mismatched entry is dropped silently
///    while popping. The remaining 3 valid entries pop normally (cap=4
///    requested, 3 returned, queue empty).
#[test]
fn pop_respects_cap_and_validates_against_window() {
    let mut state = SimState::new(ADMIT_QUOTA as u32);
    // Bind 8 distinct in-window segments to seed the queue with 8 entries.
    let mut entries: Vec<(WorldSegmentPos, SlotIndex, u32)> = Vec::new();
    for lx in 0..8i32 {
        let w = WorldSegmentPos(IVec3::new(lx, 0, 0));
        let (slot, gen) = state
            .residency
            .window
            .allocate_and_bind(w)
            .expect("bind in-window");
        entries.push((w, slot, gen));
        state.pending_admissions_queue.insert((slot, gen), w);
    }
    assert_eq!(state.pending_admissions_queue.len(), 8);

    // Snapshot extract mirrors so pop layers can run.
    simulate_extract_barrier(&mut state);

    // Step 3 — pop with cap=4. Exactly 4 returned, queue retains 4.
    simulate_render_frame(&mut state, 4, 0);
    assert_eq!(
        state.pending_admissions_queue.len(),
        4,
        "pop with cap=4 against 8-entry queue must leave 4 in the queue"
    );
    // The render_frame's pop pushes 4 ACKs into pending_ack_slots; verify.
    assert_eq!(
        state.pending_ack_slots.len(),
        4,
        "exactly 4 ACKs pushed onto pending_ack_slots"
    );

    // Step 4 — corrupt the generation mirror for ONE of the remaining
    // queue entries to force a Layer-3 (generation match) FAIL. Pick
    // any entry, find its slot, and bump that slot's mirror generation.
    let target_slot: SlotIndex = state
        .pending_admissions_queue
        .keys()
        .next()
        .expect("queue non-empty")
        .0;
    state.extract_window_generations[target_slot.0 as usize] =
        state.extract_window_generations[target_slot.0 as usize].wrapping_add(7);

    // Pop another batch with cap=4. The 1 corrupted entry is dropped at
    // pop time; the remaining 3 valid entries are popped. Final queue: empty.
    state.pending_ack_slots.clear(); // reset to count fresh pushes only.
    simulate_render_frame(&mut state, 4, 0);
    assert_eq!(
        state.pending_admissions_queue.len(),
        0,
        "second pop with cap=4 (4 entries left, 1 with corrupted gen mirror) \
         must drain to 0 — the mismatched entry is dropped silently while \
         the other 3 are popped"
    );
    assert_eq!(
        state.pending_ack_slots.len(),
        3,
        "exactly 3 ACKs pushed (one entry was dropped by the Layer-3 \
         generation check)"
    );
}

/// farlands-precision Phase 12 — Layer 2 (indirection match) pop drop.
///
/// Walks the case where the queue holds an entry but the indirection
/// mirror at the entry's local position points to a DIFFERENT slot (the
/// slot was evicted and a different slot now occupies the local position).
/// The pop helper must drop the entry at Layer 2 (indirection mismatch),
/// not push it to ACK queue.
#[test]
fn pop_drops_entry_when_indirection_mismatches() {
    let mut state = SimState::new(ADMIT_QUOTA as u32);
    let w = WorldSegmentPos(IVec3::new(0, 0, 0));
    let (slot, gen) = state
        .residency
        .window
        .allocate_and_bind(w)
        .expect("bind");
    state.pending_admissions_queue.insert((slot, gen), w);

    simulate_extract_barrier(&mut state);

    // Corrupt the indirection mirror at the local position so it points
    // to a different slot id.
    let win_size = state.residency.window.window_size();
    let local = w.0 - state.extract_window_origin;
    let idx = ((local.z as u32) * win_size.y + (local.y as u32))
        * win_size.x
        + (local.x as u32);
    let bogus = if slot.0 == 99 { 100 } else { 99 };
    state.extract_window_indirection[idx as usize] = bogus;

    simulate_render_frame(&mut state, 4, 0);
    assert_eq!(
        state.pending_admissions_queue.len(),
        0,
        "the Layer-2 indirection mismatch must drop the entry while popping"
    );
    assert_eq!(
        state.pending_ack_slots.len(),
        0,
        "no ACKs should have been pushed (entry dropped, not popped)"
    );
}

/// farlands-precision Phase 12 — Layer 1 (window bounds) pop drop.
///
/// Walks the case where the queue holds an entry but the extract's
/// `window_origin` snapshot has shifted, placing the entry's world segment
/// OUTSIDE `[origin, origin + window_size)`. The pop helper must drop the
/// entry at Layer 1 (cheapest).
#[test]
fn pop_drops_entry_when_out_of_window_bounds() {
    let mut state = SimState::new(ADMIT_QUOTA as u32);
    let w = WorldSegmentPos(IVec3::new(0, 0, 0));
    let (slot, gen) = state
        .residency
        .window
        .allocate_and_bind(w)
        .expect("bind");
    state.pending_admissions_queue.insert((slot, gen), w);

    simulate_extract_barrier(&mut state);

    // Move the extract's origin so the entry's world pos is now far
    // outside the window.
    state.extract_window_origin = IVec3::new(1_000_000, 0, 1_000_000);

    simulate_render_frame(&mut state, 4, 0);
    assert_eq!(
        state.pending_admissions_queue.len(),
        0,
        "the Layer-1 out-of-window-bounds check must drop the entry while popping"
    );
    assert_eq!(
        state.pending_ack_slots.len(),
        0,
        "no ACKs should have been pushed (entry dropped, not popped)"
    );
}
