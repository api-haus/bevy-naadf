//! `streaming::residency` — sliding-window residency manager
//! (`docs/orchestrate/streaming-world/02-design.md` §§ A.1–A.5, carried over
//! into `02b-design-plan-b.md` § D, REWORKED in Phase 2.6 per
//! `02c-design-windowed-slot-map.md`).
//!
//! Owns:
//! - The [`WindowedSlotMap`](super::WindowedSlotMap) primitive (slot pool +
//!   bidirectional world↔slot mapping + GPU-uploaded window indirection
//!   table). Per Phase 2.6 (`02c` § A) this replaces the previous
//!   `slot_to_world` / `world_to_slot` / `slot_state` triple.
//! - Per-frame `admissions` / `evictions` deltas the render-world dispatcher
//!   consumes via `ExtractResource`.
//! - The `residency_driver` system that detects camera-segment boundary
//!   crossings, computes the target resident set, and produces the admission /
//!   eviction lists.
//!
//! Q1 (residency-only `i32` widening) is enforced here: world-segment positions
//! are stored as `IVec3` (a `WorldSegmentPos` newtype); slot indices are u32.
//! The renderer never sees the world `IVec3` — only the indirection table
//! flat indices `pack(local_xyz)`.
//!
//! ## Slot lifecycle is now IMPLICIT (Phase 2.6 D4)
//!
//! - In `window.free_list` ⟺ Empty.
//! - In `window.iter_bound()` AND in `admissions_this_frame` ⟺ Generating.
//! - In `window.iter_bound()` AND NOT in `admissions_this_frame` ⟺ Resident.
//!
//! Phase 2.5's explicit `SlotState` enum + the `Last`-stage
//! `finalise_admissions_as_resident` system are GONE. The transition from
//! Generating→Resident happens implicitly when `residency_driver` clears
//! `admissions_this_frame` at the next `PreUpdate` entry.

use std::collections::HashSet;

use bevy::prelude::*;

use crate::{WORLD_GEN_SEGMENT_SIZE_IN_GROUPS, WORLD_SIZE_IN_SEGMENTS};

use super::windowed_slot_map::WindowedSlotMap;

/// `SEGMENT_CHUNKS = 16` per `WORLD_GEN_SEGMENT_SIZE_IN_GROUPS * 4`. Mirrors
/// the constant the W5 driver loop derives at `mod.rs:2423`.
pub const SEGMENT_CHUNKS: u32 = WORLD_GEN_SEGMENT_SIZE_IN_GROUPS * 4;

/// `SEGMENT_VOXELS = 256` — voxels per segment per axis.
pub const SEGMENT_VOXELS: i32 = (SEGMENT_CHUNKS as i32) * 16;

/// World-segment coordinate (in segments, NOT chunks NOR voxels).
/// Newtype because `IVec3` flies around the codebase in chunk/voxel space and
/// the unit confusion would be lethal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorldSegmentPos(pub IVec3);

/// Window-local slot index, `[0, total_slots) = [0, 512)` for the fixed
/// `(16, 2, 16)` window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SlotIndex(pub u32);

/// Main-world residency manager `Resource` (Phase 2.6 — `02c` § G.3).
///
/// Phase 2.6 collapses the previous (slot_to_world, world_to_slot, slot_state)
/// triple into one [`WindowedSlotMap`]. The renderer-side GPU upload (the
/// indirection buffer at `@group(0) @binding(8)`) comes from
/// `window.indirection_buffer()`.
#[derive(Resource, Clone)]
pub struct Residency {
    /// Phase 2.6 — the closed-API slot pool + bidirectional mapping + GPU
    /// indirection table. Replaces the previous `slot_to_world` / `world_to_slot`
    /// / `slot_state` triple. See `windowed_slot_map.rs`.
    pub window: WindowedSlotMap,
    /// Per-frame admissions (world-segment pos, slot it was assigned to,
    /// **binding-generation counter** at the moment Pass 3 bound the slot)
    /// — drained by the render-world dispatch each frame.
    ///
    /// farlands-precision Phase 10
    /// (`docs/orchestrate/farlands-precision/10-consolidated-fix.md`): the
    /// generation is propagated through `extract_streaming_state` →
    /// `naadf_gpu_producer_node` → `push_dispatched_once_ack(slot, gen)` so
    /// that `apply_dispatch_acks` can discriminate ACKs for the current
    /// binding from stale ACKs for a prior binding of the same slot
    /// (the slot may have been evicted + re-bound between the producer's
    /// submit and the ACK drain).
    pub admissions_this_frame: Vec<(WorldSegmentPos, SlotIndex, u32)>,
    /// Per-frame evictions (the slot that just became Empty). The eviction
    /// path doesn't currently re-issue W2 records — Phase 2 evictions just
    /// mark the slot Empty and the per-frame bounds chain refresh accounts for
    /// the change.
    pub evictions_this_frame: Vec<SlotIndex>,
    /// Max admissions per frame (CLI: `--max-segments-per-frame`, default 4).
    pub max_segments_per_frame: u32,
    /// Frame counter for budget bookkeeping (mostly diagnostic).
    pub frame_counter: u64,
    /// Last camera segment seen — used to detect "did the camera cross a
    /// boundary?" without unnecessary recomputation.
    pub last_camera_seg: Option<IVec3>,
    /// Phase 2.6 replacement for the old `Vec<SlotState>` enum. Tracks
    /// slot indices that have been pushed to `admissions_this_frame` at
    /// least once since they were last bound. Cleared on eviction (the
    /// `set_origin` callback that returns evicted slots to the pool also
    /// strips them from this set). A slot in this set is implicitly
    /// "Resident" (already dispatched); a bound slot NOT in this set is
    /// "Generating" (queued for dispatch).
    pub dispatched_once: HashSet<SlotIndex>,
    /// streaming-world Phase 2.12
    /// (`docs/orchestrate/streaming-world/02e-design-phase-2-12.md` § B,
    /// MUST-1) — slots whose binding changed and whose `chunks_buffer`
    /// region must be cleared by the render-world `clear_streaming_bound_slots`
    /// system before any reader (renderer, W3 chain, per-admission producer)
    /// consumes them.
    ///
    /// **Sticky semantics (Phase 2.12 fix iteration)**: this queue does NOT
    /// auto-clear at the start of each frame. It is APPENDED to by
    /// `WindowedSlotMap::bind()` calls in `residency_driver` Pass 3, and
    /// only DRAINED when the render-world's clear system actually issues
    /// the GPU clears. This avoids a race where Frame 0's residency pushes
    /// 512 slots onto the queue but `WorldGpu` isn't yet allocated by
    /// `prepare_world_gpu` (an asynchronous build-once system that may
    /// take 1-3 frames to land); a per-frame auto-clear of the queue would
    /// silently drop those 512 entries.
    ///
    /// The render world drains it via the `take_clear_on_bind_slots()`
    /// helper exposed on `Residency` — the extract reads the queue + clears
    /// it atomically in the main world. Outcome: when origin shifts and N
    /// slots get rebound, the indirection points NEW window-local positions
    /// at slots whose `chunks_buffer` data is freshly zero (= UNIFORM_EMPTY
    /// = sky) instead of the previous segment's data (= ghost-of-old-
    /// terrain). Per-admission encoders then fill them with real data over
    /// the next ~8 frames at 4/frame.
    pub clear_on_bind_queue: Vec<SlotIndex>,
}

impl Residency {
    /// Build a freshly-empty residency table with `total_slots = wx*wy*wz`
    /// entries. The window is camera-centred at install time (the first
    /// `residency_driver` tick produces the initial admissions list).
    pub fn empty(max_segments_per_frame: u32) -> Self {
        let window_size = UVec3::new(
            WORLD_SIZE_IN_SEGMENTS.x,
            WORLD_SIZE_IN_SEGMENTS.y,
            WORLD_SIZE_IN_SEGMENTS.z,
        );
        Self {
            window: WindowedSlotMap::new(window_size),
            admissions_this_frame: Vec::new(),
            evictions_this_frame: Vec::new(),
            max_segments_per_frame,
            frame_counter: 0,
            last_camera_seg: None,
            dispatched_once: HashSet::new(),
            clear_on_bind_queue: Vec::new(),
        }
    }

    /// Window total slot count.
    pub fn total_slots() -> u32 {
        WORLD_SIZE_IN_SEGMENTS.x * WORLD_SIZE_IN_SEGMENTS.y * WORLD_SIZE_IN_SEGMENTS.z
    }

    /// streaming-v2 Phase 3b — SSoT predicate "is the streaming preset
    /// active?" Per approved divergence § 6.2 of `01-context.md`. Body is
    /// `self.window.capacity() > 1` — matches the old branch's 4-6 inline
    /// copies byte-for-byte. The free fn `streaming::is_streaming(opt:
    /// Option<&Residency>)` in `mod.rs` delegates here for `Option<Res<...>>`
    /// callers.
    #[inline]
    pub fn is_streaming(&self) -> bool {
        self.window.capacity() > 1
    }

    /// Compute slot index from window-local segment coordinates. Kept as a
    /// static helper because the Phase 2.5+ tests pin its formula (and the
    /// `WindowedSlotMap::pack` test cross-checks against it).
    pub fn slot_index_of(local_xyz: [u32; 3]) -> u32 {
        let [lx, ly, lz] = local_xyz;
        lx + ly * WORLD_SIZE_IN_SEGMENTS.x
            + lz * WORLD_SIZE_IN_SEGMENTS.x * WORLD_SIZE_IN_SEGMENTS.y
    }

    /// Decompose slot index into window-local segment coordinates.
    /// Phase 2.6: this is now only meaningful for `chunk_offset` math in the
    /// streaming dispatch (`slot.0` → window-local `(lx, ly, lz)` → chunk
    /// offset into the slot-indexed `chunks_buffer`).
    pub fn local_of(slot: u32) -> [u32; 3] {
        let wx = WORLD_SIZE_IN_SEGMENTS.x;
        let wy = WORLD_SIZE_IN_SEGMENTS.y;
        let lx = slot % wx;
        let ly = (slot / wx) % wy;
        let lz = slot / (wx * wy);
        [lx, ly, lz]
    }

    /// World-origin offset in segments. Convenience getter that forwards to
    /// `self.window.origin()`.
    pub fn origin(&self) -> IVec3 {
        self.window.origin()
    }

    /// True when the world-segment falls inside the current window.
    pub fn is_in_window(&self, s: WorldSegmentPos) -> bool {
        self.window.is_in_window(s)
    }

    /// Resolve a world-segment to a slot index, if resident.
    pub fn slot_of(&self, s: WorldSegmentPos) -> Option<SlotIndex> {
        self.window.lookup_slot(s)
    }

    /// streaming-world Phase 2.11
    /// (`docs/orchestrate/streaming-world/03n-diagnosis-aadf-building.md` punch-list
    /// item 1) — `true` once the cold-start admission burst has fully drained
    /// (every slot in the window has been admitted at least once).
    ///
    /// Used by the render-world to gate the W3 regime-1 seed dispatch.
    /// Pre-Phase-2.11 the seed fired on the first admission frame —
    /// at which point only 4 of 512 segments had real data and the W3 chain
    /// baked stale long-skip AADFs through 508 yet-to-be-admitted zero-chunks.
    /// Gating the seed on this method delays it until ALL 512 slots are
    /// chunk_calc-current, so the W3 chain's first expansion pass reads
    /// only real data.
    ///
    /// Implementation: returns `dispatched_once.len() == total_slots()`. The
    /// `dispatched_once` set is populated by `process_pending_admissions`
    /// (one slot per admission) and cleared per-slot on eviction
    /// (`set_origin` → `dispatched_once.remove`). At steady-state after
    /// cold-start, every bound slot is in `dispatched_once`, so this returns
    /// `true`. During a steady-state boundary crossing, evicted slots are
    /// removed from `dispatched_once`, this drops to `false` until the new
    /// admissions all dispatch, then climbs back to `true`.
    pub fn is_cold_start_complete(&self) -> bool {
        (self.dispatched_once.len() as u32) == Self::total_slots()
    }

    // ---------------------------------------------------------------------
    // streaming-world Phase 2.14.d — `StreamingDiagnostics` analytical surface
    //
    // The user's redirect that drove this phase:
    //   "the case with unfulfilled slots in the middle must be catched
    //    analytically — the system must know if it HAS unfulfilled slots in
    //    the middle at startup, not via screenshots"
    //
    // These methods give callers (e.g. a future periodic-logging system in
    // Phase 2.14.f, the existing e2e gates, regression tests) a programmatic
    // way to ask: "is the current camera window fully fulfilled, and if not,
    // which segments are missing?" without screenshot diffing.
    //
    // Scope per audit at `04-audit-primitives.md` § "Proposed
    // StreamingDiagnostics surface":
    // - `diagnostics()`        — full snapshot, O(window_size).
    // - `slot_counters()`      — cheap O(1) tuple for hot-path readers.
    // - `unfulfilled_camera_window_segments()` — analytical scan, O(window_size).
    // ---------------------------------------------------------------------

    /// Cheap O(1) tuple `(free, bound, in_flight, dispatched_once)` for
    /// hot-path observability without the unfulfilled-window scan.
    ///
    /// `in_flight` is structurally 0 under the Phase 2.14.b atomic API
    /// (`WindowedSlotMap::{allocate_and_bind, free_segment}` + callback-based
    /// `set_origin`). It is computed as `capacity - free - bound` so that a
    /// future regression that re-introduces a non-atomic mutator surfaces
    /// here immediately. If you see a non-zero value in production, that's a
    /// regression in `WindowedSlotMap` — the atomic API guarantees no slot
    /// is missing from both `free_list` and `world_to_slot`.
    pub fn slot_counters(&self) -> (u32, u32, u32, u32) {
        let capacity = self.window.capacity();
        let free = self.window.free_count();
        let bound = self.window.iter_bound().count() as u32;
        // Saturating subtraction guards against a transient inconsistency
        // during a debug read (diagnostics are best-effort telemetry).
        let in_flight = capacity.saturating_sub(free).saturating_sub(bound);
        let dispatched_once = self.dispatched_once.len() as u32;
        (free, bound, in_flight, dispatched_once)
    }

    /// O(window_size) scan returning every camera-window segment that is
    /// unfulfilled — either:
    /// - not currently bound to a slot, OR
    /// - bound to a slot whose dispatch ACK has not yet landed.
    ///
    /// Both failure modes look identical from the renderer's perspective:
    /// the camera-window position has no current `chunks_buffer` content
    /// (or stale content from a prior eviction). The unfulfilled set
    /// captures both cases.
    ///
    /// Per the Q&A (Q3 "Full 512"), the scan covers the entire current
    /// window. Callers wanting to filter to the camera-near ring (e.g.
    /// `dsq ≤ 2` for the cold-start gate) do so on the returned `Vec`.
    ///
    /// Iteration order matches the existing X-fastest convention used by
    /// `super::sliding_window::compute_window_delta` and
    /// `WindowedSlotMap::pack` — `for lz / for ly / for lx`. Test
    /// `diagnostics_partial_bind_some_unfulfilled` pins the exact
    /// expected segment positions, so the order is observable.
    pub fn unfulfilled_camera_window_segments(&self) -> Vec<WorldSegmentPos> {
        let origin = self.window.origin();
        let ws = self.window.window_size();
        let mut out: Vec<WorldSegmentPos> =
            Vec::with_capacity((ws.x * ws.y * ws.z) as usize);
        for lz in 0..ws.z as i32 {
            for ly in 0..ws.y as i32 {
                for lx in 0..ws.x as i32 {
                    let seg = WorldSegmentPos(origin + IVec3::new(lx, ly, lz));
                    let dispatched = match self.window.lookup_slot(seg) {
                        Some(slot) => self.dispatched_once.contains(&slot),
                        None => false,
                    };
                    if !dispatched {
                        out.push(seg);
                    }
                }
            }
        }
        out
    }

    /// Compute the full `StreamingDiagnostics` snapshot on demand.
    ///
    /// O(window_size) for the unfulfilled scan + O(1) for the counter
    /// queries. At the streaming preset's fixed 16×2×16 = 512 window, this
    /// is trivially cheap (a single linear scan over 512 hashmap lookups
    /// + 512 HashSet contains-queries).
    ///
    /// Per Q2 ("lowest surface — Residency method"), this is a method
    /// rather than a stored Resource — recomputing on demand avoids a stale
    /// mirror, and the cost is negligible at this window size.
    pub fn diagnostics(&self) -> StreamingDiagnostics {
        let (free, bound, in_flight, dispatched_once) = self.slot_counters();
        // `generating = bound - dispatched_once`. Saturating-sub guards
        // against a transient race in case a future caller queries
        // diagnostics from a non-PreUpdate context where `dispatched_once`
        // could momentarily exceed `bound`. The actual production driver
        // path keeps these consistent, but diagnostics are best-effort.
        let generating = bound.saturating_sub(dispatched_once);
        let unfulfilled = self.unfulfilled_camera_window_segments();
        let ws = self.window.window_size();
        let total = ws.x * ws.y * ws.z;
        StreamingDiagnostics {
            free_slots: free,
            bound_slots: bound,
            in_flight_slots: in_flight,
            dispatched_once_slots: dispatched_once,
            generating_slots: generating,
            pending_clear_on_bind: super::noise_dispatch::pending_clear_on_bind_count(),
            pending_dispatch_acks: super::noise_dispatch::pending_dispatch_ack_count(),
            frame_counter: self.frame_counter,
            cold_start_complete: self.is_cold_start_complete(),
            camera_window_segments_total: total,
            camera_window_segments_unfulfilled: unfulfilled.len() as u32,
            unfulfilled_camera_window_segments: unfulfilled,
        }
    }
}

/// streaming-world Phase 2.14.d — analytical snapshot of the residency
/// layer. Built on demand by [`Residency::diagnostics`].
///
/// The user's binding requirement: the streaming system must be able to
/// answer "do I have unfulfilled slots in the middle?" programmatically,
/// not via screenshot inspection. This struct is that answer's return
/// type.
///
/// Layout per audit at `04-audit-primitives.md` § "Proposed
/// StreamingDiagnostics surface":
///
/// - **Counters** (every-frame cheap, O(1) to compute): `free_slots`,
///   `bound_slots`, `in_flight_slots`, `dispatched_once_slots`,
///   `generating_slots`, `pending_clear_on_bind`, `pending_dispatch_acks`,
///   `frame_counter`.
/// - **Analytical** (one-shot at startup / on shift, O(window_size)):
///   `cold_start_complete`, `camera_window_segments_total`,
///   `camera_window_segments_unfulfilled`,
///   `unfulfilled_camera_window_segments`.
///
/// `in_flight_slots` is structurally 0 under the Phase 2.14.b atomic
/// `WindowedSlotMap` API — kept here as a regression sentinel. Any
/// non-zero value indicates a `WindowedSlotMap` mutator has reintroduced
/// the in-flight escape that the atomic API was designed to close.
#[derive(Debug, Clone)]
pub struct StreamingDiagnostics {
    // -------- Cheap counters (O(1)) --------------------------------------
    /// Slots currently in the free pool (`WindowedSlotMap::free_count`).
    pub free_slots: u32,
    /// Slots currently bound to a world segment (`WindowedSlotMap::iter_bound().count()`).
    pub bound_slots: u32,
    /// Slots accounted neither as free nor as bound. Should always be 0
    /// under the Phase 2.14.b atomic API; kept as a regression sentinel.
    pub in_flight_slots: u32,
    /// Slots whose dispatch ACK has landed (in `Residency::dispatched_once`).
    pub dispatched_once_slots: u32,
    /// Slots bound but not yet ACK'd (`bound - dispatched_once`,
    /// saturating). At cold-start this is 512 → 0; in steady-state shift
    /// it briefly grows then drains.
    pub generating_slots: u32,
    /// Depth of `noise_dispatch::PENDING_CLEAR_ON_BIND_SLOTS`. Non-zero
    /// when binds are queued for the render-world clear that hasn't
    /// drained yet (cold-start while `WorldGpu` is being built, mainly).
    pub pending_clear_on_bind: usize,
    /// Depth of `noise_dispatch::PENDING_DISPATCHED_ONCE_SLOTS`. Non-zero
    /// when ACKs have been submitted by the render world but haven't been
    /// merged by main-world `apply_dispatch_acks` yet (~1 frame steady).
    pub pending_dispatch_acks: usize,
    /// Per-frame counter from `Residency::frame_counter`. Mostly diagnostic
    /// — useful for "this snapshot is from frame N" reporting.
    pub frame_counter: u64,

    // -------- Analytical (O(window_size)) --------------------------------
    /// True iff every slot in the window has been dispatched at least once
    /// — i.e. `dispatched_once.len() == total_slots()`. Same predicate as
    /// `Residency::is_cold_start_complete`.
    pub cold_start_complete: bool,
    /// Total segments in the current camera window
    /// (= `window_size.x * y * z` = 512 at default settings).
    pub camera_window_segments_total: u32,
    /// Count of camera-window segments that are NOT fulfilled. Zero iff
    /// every window position has a bound slot whose dispatch has been
    /// ACK'd. Non-zero at cold-start (decreases as admissions drain).
    pub camera_window_segments_unfulfilled: u32,
    /// Explicit list of unfulfilled camera-window segments (positions in
    /// world-segment coords). Useful for the user-facing "where exactly
    /// are the holes" question without needing a framebuffer capture.
    /// Length matches `camera_window_segments_unfulfilled`.
    pub unfulfilled_camera_window_segments: Vec<WorldSegmentPos>,
}

/// Convert a world-voxel `IVec3` position to a `WorldSegmentPos` via
/// `pos_int.div_euclid(SEGMENT_VOXELS)`. Negative coords floor toward `-inf`
/// (which is what we want — a segment at world-origin (0,0,0) covers voxels
/// `[0, SEGMENT_VOXELS)`).
pub fn world_voxel_to_segment(world_voxel: IVec3) -> WorldSegmentPos {
    WorldSegmentPos(IVec3::new(
        world_voxel.x.div_euclid(SEGMENT_VOXELS),
        world_voxel.y.div_euclid(SEGMENT_VOXELS),
        world_voxel.z.div_euclid(SEGMENT_VOXELS),
    ))
}

/// `WorldSegmentPos → world-voxel origin (IVec3)`. The (0,0,0) voxel of the
/// segment.
pub fn segment_to_voxel_origin(s: WorldSegmentPos) -> IVec3 {
    s.0 * SEGMENT_VOXELS
}

/// Compute the residency origin that places the camera segment at the centre
/// of the X/Z window. Y is FIXED at 0 — the streaming preset uses the bottom
/// row of the 2-tall window for ground content (`world_y ∈ [0, 256)`) and the
/// top row for above-ground (`world_y ∈ [256, 512)`). The camera Y is
/// otherwise unconstrained — the window covers the full world-Y extent. Per
/// `02-design.md` § A.3 ("Y is full-height — both Y segments always
/// resident"). Translation: origin.y is ALWAYS 0; the camera's world-Y
/// position is the full world Y range (no sliding in Y).
pub fn target_origin_for_camera_seg(cam_seg: IVec3) -> IVec3 {
    let half_x = (WORLD_SIZE_IN_SEGMENTS.x as i32) / 2;
    let half_z = (WORLD_SIZE_IN_SEGMENTS.z as i32) / 2;
    let _ = cam_seg.y; // intentionally unused — Y origin pinned at 0.
    IVec3::new(cam_seg.x - half_x, 0, cam_seg.z - half_z)
}

/// VRAM budget pre-flight check per `02-design.md` § A.4. Panics with a clear
/// diagnostic when the configured budget is below the slab requirement.
pub fn assert_vram_budget_sufficient(vram_budget_mib: u32) {
    let required_mib = compute_slab_total_mib();
    if (vram_budget_mib as u64) < required_mib {
        panic!(
            "streaming-world VRAM budget pre-flight FAILED: configured \
             --vram-budget-mib {} MiB is below the required slab total {} MiB. \
             Slab covers: segment_voxel_buffer (~128 MiB) + WorldGpu.chunks_buffer \
             (~64 MiB) + WorldGpu.blocks + WorldGpu.voxels + hash_map + bound_* \
             buffers. Bump the budget to at least {} MiB, or reduce \
             WORLD_SIZE_IN_SEGMENTS (not supported — drift-guard test at \
             lib.rs:920-946 pins the constants).",
            vram_budget_mib, required_mib, required_mib,
        );
    }
}

/// Compute slab total in MiB. Conservative — covers `segment_voxel_buffer +
/// chunks_buffer + blocks/voxels worst-case + hash_map + bounds queues`.
pub fn compute_slab_total_mib() -> u64 {
    let segment_voxel_mib = (SEGMENT_CHUNKS as u64).pow(3) * 2048 * 4 / (1024 * 1024);
    let world_chunks = (crate::WORLD_SIZE_IN_CHUNKS.x as u64)
        * (crate::WORLD_SIZE_IN_CHUNKS.y as u64)
        * (crate::WORLD_SIZE_IN_CHUNKS.z as u64);
    let chunks_buffer_mib = world_chunks * 2 * 4 / (1024 * 1024);
    let blocks_mib = 256;
    let voxels_mib = 256;
    let hash_map_mib = 16;
    let bounds_mib = 24;
    let misc_mib = 4;

    segment_voxel_mib + chunks_buffer_mib + blocks_mib + voxels_mib + hash_map_mib
        + bounds_mib + misc_mib
}

/// Camera segment for the current frame, in `WorldSegmentPos` units.
///
/// The camera Transform / `PositionSplit::pos_int` is **window-local** (Phase
/// 2.5 — `pin_streaming_window_camera` pre-translates the world Transform by
/// `-origin * SEGMENT_VOXELS` each frame so the renderer reads correct
/// indirection slots). To recover the absolute world voxel coord — the
/// quantity that determines which world-segment the camera is in — we add the
/// current `origin * SEGMENT_VOXELS` back.
fn camera_segment_pos(camera_pos_int: IVec3, residency_origin: IVec3) -> WorldSegmentPos {
    let world_voxel = camera_pos_int + residency_origin * SEGMENT_VOXELS;
    world_voxel_to_segment(world_voxel)
}

/// Phase 2.9 (`03j-diagnosis-camera-nudge-loop.md`) — camera segment derived
/// directly from the production-side `CameraAbsolutePosition` resource. The
/// preferred path: bypasses the window-local→absolute round-trip that
/// `camera_segment_pos` does, so a hypothetical out-of-sync Transform (e.g.
/// during the same frame `track_and_pin_camera` has yet to re-pin) cannot
/// drive the driver into an endless reposition loop.
fn camera_segment_pos_from_abs(abs_pos_int: IVec3) -> WorldSegmentPos {
    world_voxel_to_segment(abs_pos_int)
}

/// `PreUpdate` system — detect camera-segment crossings, recompute the target
/// resident set, populate `admissions_this_frame` + `evictions_this_frame`,
/// honour the `--max-segments-per-frame` budget.
///
/// Phase 2.6: drives `WindowedSlotMap` via its closed API
/// (`allocate` / `bind` / `unbind` / `set_origin`). Slot-position is now
/// pool-driven, NOT geometric — the renderer-side indirection table
/// (uploaded at `@binding(8)`) translates window-local chunk coords through
/// slot indices to the correct positions in `chunks_buffer`.
///
/// `residency` is `Option<ResMut>` because the resource is only present when
/// `GridPreset::ProceduralStreaming` was installed at startup. Non-streaming
/// presets see `None` and early-return.
pub fn residency_driver(
    residency: Option<ResMut<Residency>>,
    camera: Option<
        Single<&crate::camera::position_split::PositionSplit, With<bevy::prelude::Camera3d>>,
    >,
    abs_pos: Option<Res<super::CameraAbsolutePosition>>,
) {
    let Some(mut residency) = residency else {
        return;
    };
    residency.frame_counter = residency.frame_counter.wrapping_add(1);
    residency.admissions_this_frame.clear();
    residency.evictions_this_frame.clear();
    // streaming-world Phase 2.12 (`02e-design-phase-2-12.md` § B,
    // MUST-1) — `clear_on_bind_queue` is STICKY across frames. Do NOT
    // auto-clear it here: the render-world `clear_streaming_bound_slots`
    // system drains it via the extract path when it actually issues GPU
    // clears (gated on `WorldGpu` being available; `WorldGpu` is
    // allocated by `prepare_world_gpu`, an asynchronous build-once system
    // that may take 1-3 frames). A per-frame auto-clear here would race
    // and silently drop the initial 512 cold-start binds.

    // Phase 2.9 fix — prefer the production-side absolute position tracker
    // when available (the streaming preset's main camera path). Falls back
    // to the window-local→absolute round-trip on `PositionSplit` only when
    // the resource is absent (e2e gate before Phase 2.9 refactor, or any
    // future entry point that bypasses the production camera install).
    let cam_seg_world = if let Some(abs) = abs_pos.as_deref() {
        camera_segment_pos_from_abs(abs.pos_int)
    } else {
        let Some(camera) = camera else {
            // No camera yet — the very first frame of the e2e harness can hit
            // this. Defer until camera exists.
            return;
        };
        camera_segment_pos(camera.pos_int, residency.origin())
    };

    // First-tick init: place the origin so the camera is centered.
    let do_shift = match residency.last_camera_seg {
        None => true,
        Some(prev) => prev != cam_seg_world.0,
    };

    if !do_shift {
        // No segment change — but we may still have pending admissions from
        // the cold-start phase. Process up to `max_segments_per_frame` of them.
        process_pending_admissions(&mut residency);
        // farlands-precision Phase 12 — drain into the cross-world queue
        // INSIDE the same exclusive system. See the matching block at the
        // end of this function for the load-bearing comment + rationale.
        drain_admissions_to_pending_queue(&mut residency);
        return;
    }

    let new_origin = target_origin_for_camera_seg(cam_seg_world.0);
    // Capture the pre-shift origin for the Phase 2.14.c
    // `compute_window_delta` call at Pass 2. After Pass 1's `set_origin`
    // runs, `residency.origin()` returns `new_origin`; the primitive
    // accepts both as parameters for API symmetry (the impl currently
    // ignores `old_origin`, but the parameter is part of the contract).
    let old_origin = residency.origin();
    residency.last_camera_seg = Some(cam_seg_world.0);

    // Pass 1 — shift the origin and evict any pairs that fall outside the
    // new window. Phase 2.14.b — the atomic `set_origin` API fires a
    // per-eviction callback while each slot is still tracked; the slot
    // is internally pushed back to the free pool after the callback
    // returns. The previous two-step `set_origin → free` pattern is
    // gone (it left an in-flight state that violated I2).
    //
    // Split-borrow `residency` so the closure captures
    // `evictions_this_frame` + `dispatched_once` independently from
    // `window` (Rust allows disjoint-field borrows when the fields are
    // named directly).
    let Residency {
        window,
        evictions_this_frame,
        dispatched_once,
        ..
    } = &mut *residency;
    window.set_origin(new_origin, |_w, slot| {
        // Record the eviction for the per-frame delta the renderer
        // consumes via `ExtractResource`.
        evictions_this_frame.push(slot);
        // Drop the dispatched-once marker so the slot can be re-dispatched
        // after a future allocate_and_bind.
        dispatched_once.remove(&slot);
    });

    // Pass 2 — figure out which target segments are not yet resident; queue
    // them for admission (camera-distance first per D.11).
    //
    // Phase 2.14.c — the "iterate the new window + filter against
    // currently-bound" computation lives in
    // [`super::sliding_window::compute_window_delta`] as a pure primitive.
    // We drop the `evict` half here (Pass 1's callback-driven
    // `set_origin` already evicted the relevant slots); we only need
    // `admit`. The primitive's iteration order is `for lz / for ly /
    // for lx` (X-fastest) — byte-identical to the pre-extraction loop
    // shape that downstream slot-assignment + the e2e `oasis-edit-visual`
    // pixel-diff gate (Phase 2.14.g) implicitly depend on.
    let cam_seg = cam_seg_world.0;
    let resident: std::collections::HashSet<WorldSegmentPos> = residency
        .window
        .iter_bound()
        .map(|(w, _)| w)
        .collect();
    let delta = super::sliding_window::compute_window_delta(
        WorldSegmentPos(old_origin),
        WorldSegmentPos(new_origin),
        residency.window.window_size(),
        &resident,
    );
    let mut pending: Vec<WorldSegmentPos> = delta.admit;
    pending.sort_by_key(|w| {
        let d = w.0 - cam_seg;
        d.x * d.x + d.y * d.y + d.z * d.z
    });

    // Pass 3 — bind pending admissions to freshly-allocated slots.
    //
    // Phase 2.6 (`02c` § F): the indirection table makes slot assignment
    // pool-driven; `window.bind(w, slot)` writes `indirection[pack(local)] =
    // slot.0`, so the renderer reads via the indirection table regardless of
    // which slot index `allocate()` chose. Slot identity is preserved across
    // origin shifts — no GPU memcpy on eviction.
    //
    // Phase 2.14.b — atomic API. `allocate_and_bind(w)` collapses the
    // previous two-step `allocate() + bind(w, slot)` (which left a
    // transient in-flight state between the two calls) into one atomic
    // op. Returns `None` only when the pool is empty (the other two
    // None-conditions — out-of-window, already-bound — are filtered out
    // upstream by the `is_in_window` window bounds + the `resident` set
    // diff at Pass 2).
    for w in pending {
        let Some((slot, gen)) = residency.window.allocate_and_bind(w) else {
            // No empty slots left this frame — leave the rest for the next
            // tick (they'll re-enter `pending` because the target set still
            // includes them).
            //
            // farlands-precision Phase 10: the generation returned by
            // `allocate_and_bind` is bumped here but not directly captured
            // — `process_pending_admissions` below re-reads
            // `window.generation_of(slot)` at the push site so each slot
            // pushed onto `admissions_this_frame` carries its own current
            // generation. Reading via `generation_of` rather than carrying
            // the gen through this Pass-3 closure into Pass 4 is safe
            // because no mutator touches `generations` between Pass 3 and
            // Pass 4 (both inside the same system invocation).
            break;
        };
        // streaming-world Phase 2.12 (`02e-design-phase-2-12.md` § B,
        // MUST-1) — record this bind in the clear-on-bind queue so the
        // render world zeroes the slot's `chunks_buffer` region BEFORE
        // any renderer/producer consumes it. This forecloses the
        // "indirection points at slot whose chunks_buffer still holds
        // the previously-evicted segment's data" race (the ghost-of-
        // old-terrain bug from `03p-diagnosis-remaining-bugs.md` § Bug 1).
        //
        // streaming-v2 Phase 3h — gate on `gen >= 2` (a genuine REBIND).
        // `generation_of` returns 1 after a slot's first-ever bind and is
        // bumped on every subsequent `allocate_and_bind`. A cold-start
        // free→bound slot (`gen == 1`) has NO stale data — wgpu
        // zero-initialises every buffer — so it needs no clear. Clearing
        // it is not just redundant: post-3h the producer writes the
        // `chunks` slot region slot-major (the same bytes the clear
        // zeroes), and the cold-start clear races the producer's one-shot
        // fill and wipes the freshly-generated terrain. Only genuine
        // rebinds (`gen >= 2`) — slots that held a now-evicted segment's
        // data — need the anti-ghost clear, and those re-dispatch through
        // the producer so the clear-then-fill ordering holds.
        if gen >= 2 {
            residency.clear_on_bind_queue.push(slot);
        }
        // Don't push to admissions_this_frame yet — the budget gate below
        // caps it. Bound slots that aren't in admissions_this_frame are
        // implicitly Generating (per D4).
    }

    // Pass 4 — budgeted admissions list — pick up to `max_segments_per_frame`
    // bound-but-undispatched slots in camera-distance order.
    process_pending_admissions(&mut residency);

    // streaming-world Phase 2.14.f — extend the per-shift `info!` line
    // with the analytical fields from `StreamingDiagnostics`. The user's
    // load-bearing requirement ("the system must know if it HAS
    // unfulfilled slots in the middle at startup, not via screenshots")
    // is partially answered here on every origin-shift; the periodic
    // logging system in `StreamingPlugin` covers the steady-state +
    // pre-shift cold-start frames where this line does NOT fire.
    //
    // `in_flight` is structurally 0 under the Phase 2.14.b atomic API
    // and remains in the log as a regression sentinel — a non-zero
    // value here means a `WindowedSlotMap` mutator has re-introduced
    // the in-flight escape the atomic API was designed to close.
    let diag = residency.diagnostics();
    bevy::log::info!(
        "streaming-world residency shift: cam_seg={:?}, new_origin={:?}, \
         evictions={}, bound_segments={}, admissions_this_frame={}, \
         cold_start_complete={}, unfulfilled={}, in_flight={}, dispatched_once={}",
        cam_seg_world.0,
        new_origin,
        residency.evictions_this_frame.len(),
        residency.window.iter_bound().count(),
        residency.admissions_this_frame.len(),
        diag.cold_start_complete,
        diag.camera_window_segments_unfulfilled,
        diag.in_flight_slots,
        diag.dispatched_once_slots,
    );

    // farlands-precision Phase 12 — drain main's per-frame admissions into
    // the cross-world `PENDING_ADMISSIONS` queue WITHIN the same exclusive
    // system so the next-frame `admissions_this_frame.clear()` at line ~529
    // cannot wipe entries before the render world has a chance to pop.
    //
    // F1 sub-option (a) (drain at TAIL of residency_driver): single-system,
    // structurally race-free. The push is idempotent under same-`(slot,gen)`
    // re-presentations across consecutive main frames (the canonical case
    // when main runs faster than render). The queue oscillates 0 ↔ cap
    // entries at steady state; throughput becomes `cap × render_freq` instead
    // of `cap × min(main_freq, render_freq)`.
    //
    // See `docs/orchestrate/farlands-precision/12b-architecture-v2-revised.md`
    // § F1 + § Steady-state queue size walk.
    drain_admissions_to_pending_queue(&mut residency);
}

/// farlands-precision Phase 12 — extracted helper called from both branches
/// of `residency_driver` (no-shift path AND shift path) immediately after
/// `process_pending_admissions` populates `admissions_this_frame`. Drains
/// the Vec via `std::mem::take` and pushes the consolidated entries into
/// the cross-world [`super::noise_dispatch::PENDING_ADMISSIONS`] queue.
///
/// Inline 3-line helper for the SAME exclusive-system body — the
/// `process_pending_admissions(&mut residency)` call returns the borrow,
/// and `std::mem::take(&mut residency.admissions_this_frame)` is a fresh
/// non-overlapping mutable borrow on the same binding. Rust's NLL accepts
/// this; no closure or split-borrow needed.
fn drain_admissions_to_pending_queue(residency: &mut Residency) {
    let drained: Vec<(WorldSegmentPos, SlotIndex, u32)> =
        std::mem::take(&mut residency.admissions_this_frame);
    if !drained.is_empty() {
        super::noise_dispatch::push_pending_admissions(drained);
    }
}

/// Pick up to `max_segments_per_frame` Generating slots in camera-distance
/// order and place them into `admissions_this_frame`.
///
/// Phase 2.6 — a slot is implicitly "Generating" iff it is bound AND has been
/// admitted (i.e. produced) at least once in a prior tick whose admission
/// already extracted/dispatched. For Phase 2.6 we treat ALL bound-but-not-yet-
/// dispatched slots as candidates. To avoid double-dispatch (the bug Phase
/// 2.5's slot-state enum was protecting against), we track a per-Residency
/// `dispatched_slots` HashSet — slots are added when the producer dispatches
/// them on a given tick. Phase 2.6's implementation captures this implicitly
/// via [`Self::admissions_this_frame`]: each tick clears it; each tick adds
/// the next budgeted batch; the producer-node consumes the list each tick.
///
/// To support Phase 2.5's "drain pending Generating over multiple ticks"
/// behaviour, we need a parallel "already-dispatched-once" marker. Phase
/// 2.6 implements this as a `dispatched_once_marker: HashSet<SlotIndex>`
/// — set on each tick's `admissions_this_frame.push()`, never cleared
/// during streaming. (Cleared only on eviction — see `set_origin`'s
/// callback chain.)
fn process_pending_admissions(residency: &mut Residency) {
    let cap = residency.max_segments_per_frame as usize;
    if cap == 0 {
        return;
    }
    let cam_seg = residency.last_camera_seg.unwrap_or(IVec3::ZERO);

    // Build candidate list: bound segments whose slot has NOT yet been
    // dispatched (i.e. not yet appeared in admissions_this_frame on a
    // prior tick).
    //
    // We track "dispatched-once" implicitly via the
    // `Residency::dispatched_once` set, plumbed through below.
    let mut candidates: Vec<(SlotIndex, WorldSegmentPos, i32)> = residency
        .window
        .iter_bound()
        .filter(|(_, slot)| !residency.dispatched_once.contains(slot))
        .map(|(w, slot)| {
            let d = w.0 - cam_seg;
            let dsq = d.x * d.x + d.y * d.y + d.z * d.z;
            (slot, w, dsq)
        })
        .collect();
    // streaming-v2 Phase 3i (H4 fix) — DETERMINISTIC candidate ordering.
    //
    // `iter_bound()` iterates `WindowedSlotMap::world_to_slot`, a `HashMap`
    // (`windowed_slot_map.rs:133`) — its iteration order is
    // process-randomised (`RandomState`). A pure `sort_by_key(|c| c.2)`
    // (distance-squared only) is stable, so EQUIDISTANT candidates retain
    // that random `iter_bound()` relative order. The streaming window is a
    // symmetric 16×2×16 grid, so equidistant ties are pervasive — the
    // `.take(cap)` below then picks a NON-DETERMINISTIC set of the nearest
    // `cap` segments each tick.
    //
    // That is the source of the producer's run-to-run dispatch-order
    // non-determinism (Phase 3i probe 4: `PAIR_FP` — the pairing SET — is
    // constant run-to-run, but `ORDER_FP` — the dispatch ORDER — varies).
    // The producer chain is internally address-incoherent (`calc_block`
    // append-cursor `blocks`/`voxels` vs slot-major `block_bounds`/
    // `voxel_bounds` `dispatch_offset` — see `04-impl-3i-impl.md`
    // § Investigation + Side notes), so a different dispatch order yields a
    // different `blocks`/`voxels`/`chunks` buffer → the bimodal
    // "full world OR all-sky" render.
    //
    // Fix: tie-break the sort by `(world_seg, slot)` so the candidate order
    // — hence the per-tick `.take(cap)` admission batch, hence the
    // producer's global dispatch order — is a fixed deterministic function
    // of the (deterministic) camera path on EVERY run. This does NOT fix
    // the underlying allocator incoherence (a flagged `/refactor`); it
    // removes the non-determinism that turns that incoherence into a
    // run-to-run coin flip.
    candidates.sort_by(|a, b| {
        a.2.cmp(&b.2)
            .then_with(|| a.1 .0.x.cmp(&b.1 .0.x))
            .then_with(|| a.1 .0.y.cmp(&b.1 .0.y))
            .then_with(|| a.1 .0.z.cmp(&b.1 .0.z))
            .then_with(|| a.0 .0.cmp(&b.0 .0))
    });

    for (slot, world, _dsq) in candidates.into_iter().take(cap) {
        // farlands-precision Phase 10 — capture the slot's CURRENT
        // binding generation at the moment of pushing onto
        // `admissions_this_frame`. The producer node echoes this value
        // back via `push_dispatched_once_ack(slot, gen)` at submit time;
        // `apply_dispatch_acks` drops ACKs whose generation no longer
        // matches the slot's current binding (evict + re-bind race).
        let gen = residency.window.generation_of(slot);
        residency.admissions_this_frame.push((world, slot, gen));
        // streaming-world Phase 2.13
        // (`docs/orchestrate/streaming-world/03r-diagnosis-cold-start-gap.md`
        // MUST-1) — the previous `residency.dispatched_once.insert(slot)`
        // call lived here. It was REMOVED because it fired BEFORE the
        // render-world producer node had a chance to run; the producer's
        // 11+ early-return guards (pipelines compiling, `WorldGpu` not
        // yet allocated, bind groups not yet built, …) silently skipped
        // the per-segment dispatch every frame they triggered, while the
        // main-world filter at line 502 excluded the burned slots from
        // re-pick forever (until eviction). Result: 4-24 camera-nearest
        // slots stayed UNIFORM_EMPTY = sky, producing the visible
        // cold-start gap at the camera spawn position (`03r` § Image-8
        // segment identification).
        //
        // Fix: the render-world producer pushes the slot id onto
        // `PENDING_DISPATCHED_ONCE_SLOTS` (`noise_dispatch.rs`) AFTER each
        // successful `render_queue.submit`. The main-world
        // `apply_dispatch_acks` system (PreUpdate, `.before(residency_driver)`)
        // drains that accumulator into `dispatched_once`. A slot now
        // only enters `dispatched_once` after the GPU work for it has
        // been submitted — surviving the Frame-0 race.
    }
}

/// streaming-world Phase 2.13
/// (`docs/orchestrate/streaming-world/03r-diagnosis-cold-start-gap.md` MUST-1)
/// — main-world `PreUpdate` system that drains the cross-world
/// `PENDING_DISPATCHED_ONCE_SLOTS` accumulator and marks each ack'd slot
/// Resident in `Residency::dispatched_once`. Runs `.before(residency_driver)`
/// so the next residency tick's filter at
/// [`process_pending_admissions`] sees fresh acks before it picks the
/// frame's admissions.
///
/// Cheap: drains one `Vec<SlotIndex>` per frame (typically 0-4 entries at
/// steady-state; up to ~24 across cold-start). Early-returns when the
/// `Residency` resource is missing (non-streaming presets).
pub fn apply_dispatch_acks(residency: Option<ResMut<Residency>>) {
    // farlands-precision Phase 10
    // (`docs/orchestrate/farlands-precision/10-consolidated-fix.md`) — ACK
    // entries now carry the slot's binding generation at the moment of
    // dispatch. We accept the ACK iff:
    //
    //   (1) the slot is still bound to SOME world segment (i.e.
    //       `lookup_world(slot).is_some()`), AND
    //   (2) the slot's current binding generation equals the ACK's
    //       generation.
    //
    // If either check fails the ACK is dropped silently — the slot has
    // been evicted (1) or evicted-and-re-bound (2) since the producer
    // submitted; the new binding owns its own dispatch lifecycle and will
    // produce its own ACK.
    let acks: Vec<(SlotIndex, u32)> = match super::noise_dispatch::PENDING_DISPATCHED_ONCE_SLOTS
        .lock()
    {
        Ok(mut acc) => std::mem::take(&mut *acc),
        Err(_) => return,
    };
    if acks.is_empty() {
        return;
    }
    let Some(mut residency) = residency else {
        return;
    };
    for (slot, ack_gen) in acks {
        // Guard 1: slot must still be bound (current binding != None).
        if residency.window.lookup_world(slot).is_none() {
            continue;
        }
        // Guard 2: slot's current binding generation must match the ACK.
        if residency.window.generation_of(slot) != ack_gen {
            continue;
        }
        residency.dispatched_once.insert(slot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn slot_index_round_trip() {
        for lx in 0..WORLD_SIZE_IN_SEGMENTS.x {
            for ly in 0..WORLD_SIZE_IN_SEGMENTS.y {
                for lz in 0..WORLD_SIZE_IN_SEGMENTS.z {
                    let idx = Residency::slot_index_of([lx, ly, lz]);
                    assert_eq!(Residency::local_of(idx), [lx, ly, lz]);
                }
            }
        }
    }

    #[test]
    fn window_geometry_total_slots() {
        assert_eq!(Residency::total_slots(), 16 * 2 * 16);
    }

    #[test]
    fn world_voxel_to_segment_negative_handles_floor() {
        let s = world_voxel_to_segment(IVec3::new(-1, 0, 0));
        assert_eq!(s.0, IVec3::new(-1, 0, 0));
        let s = world_voxel_to_segment(IVec3::new(0, 0, 0));
        assert_eq!(s.0, IVec3::new(0, 0, 0));
        let s = world_voxel_to_segment(IVec3::new(-SEGMENT_VOXELS, 0, 0));
        assert_eq!(s.0, IVec3::new(-1, 0, 0));
        let s = world_voxel_to_segment(IVec3::new(SEGMENT_VOXELS, 0, 0));
        assert_eq!(s.0, IVec3::new(1, 0, 0));
    }

    #[test]
    fn target_origin_centers_camera_xz() {
        let cam = IVec3::new(50, 0, 50);
        let origin = target_origin_for_camera_seg(cam);
        assert_eq!(cam.x - origin.x, 8);
        assert_eq!(cam.z - origin.z, 8);
        assert_eq!(origin.y, 0, "Y origin must be fixed at 0");
    }

    #[test]
    fn target_origin_y_always_zero() {
        for cam_y in [-5, -1, 0, 1, 2, 5, 100] {
            let cam = IVec3::new(0, cam_y, 0);
            let origin = target_origin_for_camera_seg(cam);
            assert_eq!(origin.y, 0, "Y origin must be 0 regardless of camera Y={cam_y}");
        }
    }

    #[test]
    fn empty_residency_has_all_empty_slots() {
        let r = Residency::empty(4);
        assert_eq!(r.window.capacity(), 512);
        assert_eq!(r.window.free_count(), 512);
        assert!(r.window.iter_bound().next().is_none());
    }

    #[test]
    fn vram_budget_sufficient_passes_at_default() {
        super::assert_vram_budget_sufficient(1024);
    }

    #[test]
    #[should_panic(expected = "VRAM budget pre-flight FAILED")]
    fn vram_budget_panics_below_floor() {
        super::assert_vram_budget_sufficient(0);
    }

    /// Phase 2.9 (`03j-diagnosis-camera-nudge-loop.md`) regression catcher
    /// — under the absolute-position tracker the segment computation must
    /// NOT depend on the residency origin. Past bug: `camera_segment_pos`
    /// added `origin * SEGMENT_VOXELS` to the (already-absolute) Transform
    /// position, double-counting the origin and driving an endless
    /// reposition loop the moment the camera crossed a segment boundary.
    ///
    /// This test simulates the post-shift bug pattern: a camera holding
    /// world position `(2304, 288, 2048)` (one segment past the centre)
    /// with `origin = (1, 0, 0)` (the shift the driver applied last
    /// frame). The correct camera segment is `(9, 1, 8)` (= `2304/256`).
    /// `camera_segment_pos_from_abs` returns this directly; the legacy
    /// `camera_segment_pos` formula would have returned `(10, 1, 8)`
    /// (= `(2304-256)/256 + origin = 8 + 1` only IF `pos_int` is window-
    /// local — but under the bug `pos_int` is absolute, so the formula
    /// over-counts to `(10, 1, 8)` and the cam_seg drifts).
    #[test]
    fn camera_segment_pos_from_abs_is_origin_independent() {
        // Camera at absolute world position 1 segment +X of centre.
        let abs_pos_int = IVec3::new(2304, 288, 2048);
        let cam_seg_abs = camera_segment_pos_from_abs(abs_pos_int);
        assert_eq!(cam_seg_abs.0, IVec3::new(9, 1, 8));

        // Repeat at a shifted origin — the result must NOT change.
        let _origin_shifted = IVec3::new(1, 0, 0);
        // `camera_segment_pos_from_abs` takes only the abs pos — verify it
        // doesn't expose any origin parameter (compile-time test, ish).
        let cam_seg_abs_again = camera_segment_pos_from_abs(abs_pos_int);
        assert_eq!(cam_seg_abs.0, cam_seg_abs_again.0);
    }

    /// Phase 2.9 — under the pre-fix `camera_segment_pos(pos_int, origin)`
    /// formula, an absolute Transform + a shifted origin double-counted
    /// the origin (driving the reposition loop). Pin the bug-and-fix
    /// distinction in the unit suite so a future refactor that
    /// resurrects the formula has a clear regression signal.
    #[test]
    fn legacy_camera_segment_pos_double_counts_under_absolute_pos_int() {
        // Camera at absolute world (2304, 288, 2048), origin shifted to (1,0,0).
        // With pos_int treated as window-local (the C# / e2e contract):
        //   pos_int_local = abs - origin*SEG = (2304 - 256, 288, 2048) = (2048, 288, 2048)
        //   world_voxel = pos_int_local + origin*SEG = (2304, 288, 2048) ✓ correct
        let pos_int_window_local = IVec3::new(2048, 288, 2048);
        let origin = IVec3::new(1, 0, 0);
        let seg = camera_segment_pos(pos_int_window_local, origin);
        assert_eq!(seg.0, IVec3::new(9, 1, 8));

        // The bug: when `pos_int` is ABSOLUTE (no window-local pre-translation),
        // the formula adds `origin*SEG` ON TOP, producing an over-shifted
        // segment that drives the endless reposition loop.
        let pos_int_absolute = IVec3::new(2304, 288, 2048); // not window-local!
        let buggy_seg = camera_segment_pos(pos_int_absolute, origin);
        assert_eq!(
            buggy_seg.0,
            IVec3::new(10, 1, 8),
            "the legacy formula over-counts origin when pos_int is already absolute — \
             Phase 2.9 fix routes through camera_segment_pos_from_abs to bypass this"
        );
    }

    /// streaming-world Phase 2.11
    /// (`03n-diagnosis-aadf-building.md` punch-list item 1) — the
    /// `is_cold_start_complete` predicate gates the W3 regime-1 seed on the
    /// streaming preset. Empty residency reports false; after every slot has
    /// been admitted at least once it reports true; after an eviction that
    /// drops a slot from `dispatched_once`, it reverts to false until the
    /// new admission re-populates the set.
    #[test]
    fn is_cold_start_complete_tracks_full_admission() {
        let mut residency = Residency::empty(4);
        // Empty: 0 of 512 slots admitted.
        assert!(!residency.is_cold_start_complete());

        // Plant + dispatch every slot's worth of admissions.
        for sx in 0..WORLD_SIZE_IN_SEGMENTS.x as i32 {
            for sy in 0..WORLD_SIZE_IN_SEGMENTS.y as i32 {
                for sz in 0..WORLD_SIZE_IN_SEGMENTS.z as i32 {
                    let (slot, _gen) = residency
                        .window
                        .allocate_and_bind(WorldSegmentPos(IVec3::new(sx, sy, sz)))
                        .expect("slot");
                    residency.dispatched_once.insert(slot);
                }
            }
        }
        // Full: 512 slots, all admitted.
        assert!(residency.is_cold_start_complete());

        // Simulate eviction — `set_origin` removes evicted slots from
        // `dispatched_once`. After dropping ANY slot from the set, the
        // cold-start-complete predicate flips back to false.
        let any_slot = *residency.dispatched_once.iter().next().unwrap();
        residency.dispatched_once.remove(&any_slot);
        assert!(!residency.is_cold_start_complete());
    }

    /// Phase 2.6 — migrated regression catcher (Phase 2.5's
    /// `slot_admissions_eventually_drain_to_resident`).
    ///
    /// streaming-world Phase 2.13 update: `process_pending_admissions` no
    /// longer auto-inserts into `dispatched_once`. The drain is now
    /// produced by the render-world ACK accumulator; the unit-test
    /// simulates that by inserting into `dispatched_once` after each
    /// pick (the same effect `apply_dispatch_acks` would have on the
    /// next frame). The original invariant (bound∧!dispatched strictly
    /// decreases tick-over-tick under the ack pipeline) survives.
    #[test]
    fn slot_admissions_eventually_drain_to_resident() {
        let mut residency = Residency::empty(4);
        // Plant 12 bound segments — more than 1 frame's budget so we
        // observe the drain over multiple cycles.
        for slot_i in 0..12u32 {
            let _ = residency
                .window
                .allocate_and_bind(WorldSegmentPos(IVec3::new(slot_i as i32, 0, 0)))
                .expect("slot");
        }
        residency.last_camera_seg = Some(IVec3::ZERO);

        let count_generating = |r: &Residency| -> usize {
            r.window
                .iter_bound()
                .filter(|(_, s)| !r.dispatched_once.contains(s))
                .count()
        };

        let initial = count_generating(&residency);
        assert_eq!(initial, 12);

        let mut prev_count = initial;
        for tick in 0..3 {
            residency.admissions_this_frame.clear();
            residency.evictions_this_frame.clear();
            process_pending_admissions(&mut residency);
            let admitted = residency.admissions_this_frame.len();
            assert_eq!(
                admitted,
                4.min(prev_count),
                "tick {tick}: process_pending_admissions picked {admitted}, \
                 expected min(4, generating={prev_count})",
            );
            // Phase 2.13 — simulate the render-world ack arriving on the
            // SAME tick (the production path runs `apply_dispatch_acks`
            // at `PreUpdate` of the NEXT tick, but for this unit test
            // we collapse the round-trip — the invariant is that an
            // ack'd slot stops being picked, not that the round-trip
            // takes a particular number of ticks).
            // farlands-precision Phase 10: admissions_this_frame is now a
            // triple `(world, slot, gen)`; this test simulates ack arrival
            // by inserting into `dispatched_once` directly (bypassing
            // `apply_dispatch_acks`), so the generation is not consulted
            // here — the slot-only insert mirrors the post-guard behaviour
            // when the ACK passes both `lookup_world.is_some()` and
            // `generation_of(slot) == ack_gen`.
            for (_, slot, _gen) in &residency.admissions_this_frame {
                residency.dispatched_once.insert(*slot);
            }
            let now_count = count_generating(&residency);
            assert!(
                now_count < prev_count,
                "tick {tick}: bound∧!dispatched count did NOT decrease \
                 (was {prev_count}, now {now_count})",
            );
            prev_count = now_count;
        }

        assert_eq!(count_generating(&residency), 0);
        // 12 bound segments, every one dispatched once.
        let mut dispatched: HashSet<u32> = HashSet::new();
        for (_, s) in residency.window.iter_bound() {
            assert!(residency.dispatched_once.contains(&s));
            dispatched.insert(s.0);
        }
        assert_eq!(dispatched.len(), 12);
    }

    /// streaming-world Phase 2.13
    /// (`docs/orchestrate/streaming-world/03r-diagnosis-cold-start-gap.md`
    /// MUST-1) — `process_pending_admissions` no longer marks slots
    /// Resident at pick time. The slot list it picks ends up in
    /// `admissions_this_frame` only; `dispatched_once` stays empty
    /// until the render-world ACK lands.
    ///
    /// Before Phase 2.13 the line `residency.dispatched_once.insert(slot)`
    /// fired alongside the push to `admissions_this_frame`; this regression
    /// catcher asserts that line is GONE.
    #[test]
    fn process_pending_admissions_does_not_mark_dispatched_once() {
        let mut residency = Residency::empty(4);
        for slot_i in 0..4u32 {
            let _s = residency
                .window
                .allocate_and_bind(WorldSegmentPos(IVec3::new(slot_i as i32, 0, 0)))
                .expect("slot");
        }
        residency.last_camera_seg = Some(IVec3::ZERO);
        assert_eq!(residency.dispatched_once.len(), 0);

        process_pending_admissions(&mut residency);
        assert_eq!(
            residency.admissions_this_frame.len(),
            4,
            "expected 4 admissions picked"
        );
        assert_eq!(
            residency.dispatched_once.len(),
            0,
            "Phase 2.13: dispatched_once must NOT be populated until the \
             render-world ACK fires via PENDING_DISPATCHED_ONCE_SLOTS"
        );
    }

    // -----------------------------------------------------------------
    // streaming-world Phase 2.14.d — StreamingDiagnostics tests.
    //
    // Eight tests covering the analytical surface added in this phase.
    // The two Mutex-touching tests
    // (`pending_*_count_reflects_state`) share a single serialization
    // guard so they can run alongside other unit tests without leaking
    // state through the static cross-world accumulators.
    // -----------------------------------------------------------------

    use std::sync::Mutex as StdMutex;

    /// Serialization guard for the cross-world accumulator tests below.
    /// `cargo test` runs tests on multiple threads by default; the
    /// `PENDING_CLEAR_ON_BIND_SLOTS` / `PENDING_DISPATCHED_ONCE_SLOTS`
    /// statics in `noise_dispatch` are process-globals, so any test that
    /// observes their depth must lock this guard to avoid cross-test
    /// interference.
    static CROSS_WORLD_ACC_TEST_GUARD: StdMutex<()> = StdMutex::new(());

    /// Drain both cross-world accumulators. Best-effort: poisoned locks
    /// are reset by replacing the inner Vec on success only.
    fn drain_cross_world_accumulators() {
        if let Ok(mut acc) = super::super::noise_dispatch::PENDING_CLEAR_ON_BIND_SLOTS
            .lock()
        {
            acc.clear();
        }
        if let Ok(mut acc) = super::super::noise_dispatch::PENDING_DISPATCHED_ONCE_SLOTS
            .lock()
        {
            acc.clear();
        }
    }

    /// T1 — `diagnostics_on_empty_residency_reports_all_unfulfilled`.
    /// Fresh Residency: every counter at the empty pole, every camera
    /// window segment is unfulfilled.
    #[test]
    fn diagnostics_on_empty_residency_reports_all_unfulfilled() {
        let residency = Residency::empty(4);
        let cap = residency.window.capacity();
        let d = residency.diagnostics();
        assert_eq!(d.free_slots, cap, "free slots should equal capacity");
        assert_eq!(d.bound_slots, 0);
        assert_eq!(d.in_flight_slots, 0);
        assert_eq!(d.dispatched_once_slots, 0);
        assert_eq!(d.generating_slots, 0);
        assert!(!d.cold_start_complete);
        assert_eq!(d.camera_window_segments_total, cap);
        assert_eq!(d.camera_window_segments_unfulfilled, cap);
        assert_eq!(
            d.unfulfilled_camera_window_segments.len(),
            cap as usize,
            "every window segment must report as unfulfilled"
        );
    }

    /// T2 — `diagnostics_fully_fulfilled_reports_none_unfulfilled`.
    /// After binding every window cell + populating `dispatched_once`,
    /// the unfulfilled set is empty and cold-start reports complete.
    #[test]
    fn diagnostics_fully_fulfilled_reports_none_unfulfilled() {
        let mut residency = Residency::empty(4);
        for sz in 0..WORLD_SIZE_IN_SEGMENTS.z as i32 {
            for sy in 0..WORLD_SIZE_IN_SEGMENTS.y as i32 {
                for sx in 0..WORLD_SIZE_IN_SEGMENTS.x as i32 {
                    let w = WorldSegmentPos(IVec3::new(sx, sy, sz));
                    let (slot, _gen) = residency
                        .window
                        .allocate_and_bind(w)
                        .expect("bind window segment");
                    residency.dispatched_once.insert(slot);
                }
            }
        }
        let d = residency.diagnostics();
        assert!(d.cold_start_complete);
        assert_eq!(d.bound_slots, residency.window.capacity());
        assert_eq!(d.dispatched_once_slots, residency.window.capacity());
        assert_eq!(d.generating_slots, 0);
        assert_eq!(d.camera_window_segments_unfulfilled, 0);
        assert!(d.unfulfilled_camera_window_segments.is_empty());
    }

    /// T3 — `diagnostics_partial_bind_some_unfulfilled`. Bind some,
    /// dispatch a subset. The unfulfilled list contains everything NOT
    /// in `dispatched_once` (i.e. bound-but-not-dispatched AND
    /// unbound-in-window).
    #[test]
    fn diagnostics_partial_bind_some_unfulfilled() {
        let mut residency = Residency::empty(4);
        // Bind 16 segments (one row of x=[0,16) at y=0, z=0).
        let mut bound_segments: Vec<(WorldSegmentPos, SlotIndex)> = Vec::new();
        for sx in 0..16i32 {
            let w = WorldSegmentPos(IVec3::new(sx, 0, 0));
            let (slot, _gen) = residency.window.allocate_and_bind(w).expect("bind");
            bound_segments.push((w, slot));
        }
        // Dispatch only 5 of the 16.
        for (_, slot) in &bound_segments[..5] {
            residency.dispatched_once.insert(*slot);
        }

        let d = residency.diagnostics();
        let cap = residency.window.capacity();
        assert_eq!(d.bound_slots, 16);
        assert_eq!(d.dispatched_once_slots, 5);
        assert_eq!(d.generating_slots, 11, "16 bound minus 5 dispatched = 11");

        // Unfulfilled count: every window segment EXCEPT the 5 dispatched.
        // (Total window count - dispatched count.)
        let expected_unfulfilled = cap - 5;
        assert_eq!(d.camera_window_segments_unfulfilled, expected_unfulfilled);
        assert_eq!(
            d.unfulfilled_camera_window_segments.len(),
            expected_unfulfilled as usize,
        );

        // Verify the 5 dispatched segments are NOT in the unfulfilled list.
        let unfulfilled: HashSet<WorldSegmentPos> = d
            .unfulfilled_camera_window_segments
            .iter()
            .copied()
            .collect();
        for (w, _) in &bound_segments[..5] {
            assert!(
                !unfulfilled.contains(w),
                "dispatched segment {w:?} must not appear in unfulfilled set"
            );
        }
        // Verify the other 11 bound-but-not-dispatched segments ARE in
        // the unfulfilled list (bound but not dispatched = unfulfilled).
        for (w, _) in &bound_segments[5..] {
            assert!(
                unfulfilled.contains(w),
                "bound-but-not-dispatched segment {w:?} must appear as unfulfilled"
            );
        }
    }

    /// T4 — `diagnostics_after_set_origin_window_segments_reflect_new_origin`.
    /// After a `set_origin` shift, the unfulfilled set is over the
    /// NEW window range only; segments outside the new window must NOT
    /// appear.
    #[test]
    fn diagnostics_after_set_origin_window_segments_reflect_new_origin() {
        let mut residency = Residency::empty(4);
        // Bind a few segments at the original origin (0, 0, 0).
        for sx in 0..4i32 {
            let w = WorldSegmentPos(IVec3::new(sx, 0, 0));
            let _slot = residency.window.allocate_and_bind(w).expect("bind");
        }
        // Shift the window by +1 on X. Segment (0, 0, 0) evicts; (1, 0, 0)
        // through (3, 0, 0) stay bound at new local positions.
        residency.window.set_origin(IVec3::new(1, 0, 0), |_w, _s| {});
        assert_eq!(residency.window.origin(), IVec3::new(1, 0, 0));

        let d = residency.diagnostics();
        let cap = residency.window.capacity();
        assert_eq!(d.camera_window_segments_total, cap);

        // Every segment in the unfulfilled list MUST lie within the new
        // window AABB [new_origin, new_origin + window_size).
        let new_origin = IVec3::new(1, 0, 0);
        let ws = residency.window.window_size();
        for seg in &d.unfulfilled_camera_window_segments {
            let p = seg.0;
            assert!(
                p.x >= new_origin.x
                    && p.x < new_origin.x + ws.x as i32
                    && p.y >= new_origin.y
                    && p.y < new_origin.y + ws.y as i32
                    && p.z >= new_origin.z
                    && p.z < new_origin.z + ws.z as i32,
                "unfulfilled segment {seg:?} must lie within new window AABB \
                 [{new_origin:?}, +{ws:?})",
            );
        }
        // Segment (0, 0, 0) was evicted — it must NOT appear.
        let evicted = WorldSegmentPos(IVec3::new(0, 0, 0));
        assert!(
            !d.unfulfilled_camera_window_segments.contains(&evicted),
            "evicted segment {evicted:?} must NOT appear (outside new window)"
        );
    }

    /// T5 — `slot_counters_o1_matches_diagnostics`. The cheap O(1)
    /// tuple agrees with the corresponding fields of the O(window_size)
    /// snapshot.
    #[test]
    fn slot_counters_o1_matches_diagnostics() {
        let mut residency = Residency::empty(4);
        for sx in 0..8i32 {
            let w = WorldSegmentPos(IVec3::new(sx, 0, 0));
            let (slot, _gen) = residency.window.allocate_and_bind(w).expect("bind");
            if sx < 3 {
                residency.dispatched_once.insert(slot);
            }
        }
        let counters = residency.slot_counters();
        let d = residency.diagnostics();
        assert_eq!(
            counters,
            (
                d.free_slots,
                d.bound_slots,
                d.in_flight_slots,
                d.dispatched_once_slots,
            ),
            "slot_counters tuple must match the corresponding diagnostics fields",
        );
    }

    /// T6 — `unfulfilled_camera_window_segments_within_window_only`. Every
    /// returned segment is inside `[origin, origin + window_size)`. No
    /// out-of-window position is ever returned.
    #[test]
    fn unfulfilled_camera_window_segments_within_window_only() {
        let mut residency = Residency::empty(4);
        // Bind a couple of segments + dispatch one.
        let w0 = WorldSegmentPos(IVec3::new(0, 0, 0));
        let w1 = WorldSegmentPos(IVec3::new(1, 0, 0));
        let (slot0, _gen0) = residency.window.allocate_and_bind(w0).expect("bind");
        let _slot1 = residency.window.allocate_and_bind(w1).expect("bind");
        residency.dispatched_once.insert(slot0);

        let origin = residency.window.origin();
        let ws = residency.window.window_size();
        let unfulfilled = residency.unfulfilled_camera_window_segments();
        for seg in &unfulfilled {
            let p = seg.0;
            assert!(
                p.x >= origin.x
                    && p.x < origin.x + ws.x as i32
                    && p.y >= origin.y
                    && p.y < origin.y + ws.y as i32
                    && p.z >= origin.z
                    && p.z < origin.z + ws.z as i32,
                "unfulfilled segment {seg:?} outside window [{origin:?}, +{ws:?})",
            );
        }
        // Total of unfulfilled + dispatched must equal window size.
        assert_eq!(
            unfulfilled.len() as u32 + 1,
            residency.window.capacity(),
            "unfulfilled count + 1 dispatched must equal capacity"
        );
    }

    /// T7 — `pending_clear_on_bind_count_reflects_state`. Push, observe,
    /// drain. Serialized against the other cross-world accumulator test
    /// via `CROSS_WORLD_ACC_TEST_GUARD`.
    #[test]
    fn pending_clear_on_bind_count_reflects_state() {
        let _guard = CROSS_WORLD_ACC_TEST_GUARD
            .lock()
            .expect("serialization guard");
        drain_cross_world_accumulators();
        assert_eq!(super::super::noise_dispatch::pending_clear_on_bind_count(), 0);

        // Push 3 slots onto the accumulator.
        {
            let mut acc = super::super::noise_dispatch::PENDING_CLEAR_ON_BIND_SLOTS
                .lock()
                .expect("lock");
            acc.push(SlotIndex(0));
            acc.push(SlotIndex(1));
            acc.push(SlotIndex(2));
        }
        assert_eq!(super::super::noise_dispatch::pending_clear_on_bind_count(), 3);

        drain_cross_world_accumulators();
        assert_eq!(super::super::noise_dispatch::pending_clear_on_bind_count(), 0);
    }

    /// T8 — `pending_dispatch_ack_count_reflects_state`. Same shape as T7,
    /// but for `PENDING_DISPATCHED_ONCE_SLOTS`.
    #[test]
    fn pending_dispatch_ack_count_reflects_state() {
        let _guard = CROSS_WORLD_ACC_TEST_GUARD
            .lock()
            .expect("serialization guard");
        drain_cross_world_accumulators();
        assert_eq!(super::super::noise_dispatch::pending_dispatch_ack_count(), 0);

        // Push 3 slot+gen pairs via the public helper.
        // farlands-precision Phase 10 — `push_dispatched_once_ack` now takes
        // `(SlotIndex, u32)` so the main-world ACK validator can drop stale
        // ACKs for re-bound slots.
        super::super::noise_dispatch::push_dispatched_once_ack(SlotIndex(10), 1);
        super::super::noise_dispatch::push_dispatched_once_ack(SlotIndex(20), 1);
        super::super::noise_dispatch::push_dispatched_once_ack(SlotIndex(30), 1);
        assert_eq!(super::super::noise_dispatch::pending_dispatch_ack_count(), 3);

        drain_cross_world_accumulators();
        assert_eq!(super::super::noise_dispatch::pending_dispatch_ack_count(), 0);
    }
}
