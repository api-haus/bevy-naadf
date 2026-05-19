# Farlands-precision Phase 12 — v2 architecture **revised** (post-review)

Pinned to HEAD `be45131` (`checkpoint: v2 architecture design + reviewer FAIL
findings (pre-architect-v2 revision)`). Worktree
`/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world`.

This file is a SUPERSEDING revision of `12-architecture-v2.md` after the FAIL
verdict in `14-review-v2-findings.md`. Everything the reviewer approved
(Q6 push-time generation consolidation; Q7 `SettleAtSpawn` → `InitialWarmup`
gate-side change; the basic cross-world `Mutex<HashMap<…>>` accumulator
pattern) is preserved verbatim. Only the load-bearing SITE of the drain,
the simulator shape, the `HashMap::new`-in-`const` claim, and the wording of
the "soft revalidation" guard are amended.

## Design (2026-05-19) — revision

### Load-bearing data-flow change AFTER F1 relocation

The pre-revision design drained `Residency::admissions_this_frame` from the
render-world `extract_streaming_state` system, once per render frame. The
reviewer (F1) showed this leaves the bug intact: when main runs 2× render,
the second main frame's `admissions_this_frame.clear()` at
`crates/bevy_naadf/src/streaming/residency.rs:529` wipes the first main
frame's admissions BEFORE the next extract drains them — net throughput
stays at `cap` per render frame = 4, same as v1.

**The revised flow drains on the main side, immediately after
`process_pending_admissions` populates the Vec, every main frame** —
chosen sub-option (a) per F1's recommended amendment.

Post-revision data flow:

```
main PreUpdate                                    render ExtractSchedule         render PostProcess
─────────────                                     ──────────────────────         ──────────────────
apply_dispatch_acks (PreUpdate, before driver)
  drains PENDING_DISPATCHED_ONCE_SLOTS
  → Residency::dispatched_once

residency_driver (PreUpdate):
  admissions.clear()
  Pass 1-3 (shift, bind)
  Pass 4: process_pending_admissions
    fills admissions = Vec<(W, S, gen)>
  TAIL BLOCK (new, in same exclusive system):
    if !admissions.is_empty():
      drain via std::mem::take →
      push_pending_admissions(drained)
      // PENDING_ADMISSIONS queue grows
      // across main frames; render-world
      // cadence is irrelevant to producer-side
      // accumulation.
                                                  extract_streaming_state:
                                                    StreamingExtractRender mirrors
                                                    the OTHER fields of the
                                                    extract (window_indirection,
                                                    window_origin, sea_level, …)
                                                    AS BEFORE.
                                                    admissions_this_frame field is
                                                    populated EMPTY (the producer
                                                    no longer reads from it).
                                                                                  producer (mod.rs:3208):
                                                                                    POP up to cap=N entries
                                                                                    from PENDING_ADMISSIONS
                                                                                    (gen-descending order
                                                                                    → highest gen per slot;
                                                                                    soft stale-bind check via
                                                                                    window_indirection mirror)
                                                                                    for each (W, S, gen):
                                                                                      dispatch noise+chunk_calc+bounds
                                                                                      push (S, gen) ACK
```

What's different from `12-architecture-v2.md`:

- **The push site is in MAIN world, not render world.** Specifically, at
  the tail of `residency_driver` (chosen sub-option (a); see "Decisions"
  for the (a)/(b)/(c) walk).
- **`extract_streaming_state` no longer touches `admissions_this_frame`
  beyond setting it to an empty Vec for backward-compat of the panic-
  diagnostic at `e2e/streaming_window.rs:586`.** The drain that v2-original
  put there is REMOVED.
- **`StreamingExtractRender` does NOT gain a `max_segments_per_frame`
  field for the producer's cap** (v2-original threaded the residency's cap
  through the extract to the producer). It DOES gain a
  `window_generations: Vec<u32>` field (parallel to `window_indirection`)
  — this is the F4 amendment, chosen option (a). The producer reads the
  cap from a sibling source (see touch-list item 3 below).
- **`pop_admissions_batch_indirection_validated` is renamed and re-scoped
  to a TRUE generation check** using the new `window_generations` mirror
  (per F4 option (a)). The "soft stale-bind only" framing the reviewer
  flagged is replaced with an actual generation match.
- **`HashMap::new()`-is-`const` claim is dropped.** The static is wrapped
  in `std::sync::LazyLock` (F3).
- **The composition simulator gets THREE primitives**: `simulate_main_frame`,
  `simulate_extract_barrier` (mirrors residual extract semantics — sea
  level, cold-start flag, indirection — but NOT a drain), `simulate_render_frame`
  (per F2 sub-option β; chosen because the drain genuinely moves to inside
  `simulate_main_frame` under F1 sub-option (a)).

### Why sub-option (a) (drain at tail of `residency_driver`) and not (b) or (c)

Sub-option (a): drain the Vec in the SAME exclusive-system that produced it.
The push happens immediately after `process_pending_admissions` returns at
`residency.rs:681` (the `process_pending_admissions(&mut residency);` call at
the end of `residency_driver`).

- (a) is single-system, no scheduling surface to widen. The race window
  the reviewer warned about ("next frame's `admissions.clear()` wipes the
  Vec before drain") is structurally impossible — both the populate and
  the drain happen inside `residency_driver` with the same `&mut Residency`
  borrow.
- (b) (separate `Update`/`PostUpdate` system) requires `.after(residency_driver)`
  AND `.before(<next PreUpdate>)` ordering. The latter is implicit (PreUpdate
  is a separate schedule), but introduces a `ResMut<Residency>` system
  to a schedule that doesn't currently have any. Adds scheduling surface
  without correctness benefit.
- (c) (drop the main-side cap, push every camera-window unfulfilled slot)
  is appealing — it makes the main-side queue larger and the render-world
  cap the sole rate gate. But it widens the cost of `process_pending_admissions`:
  the function's per-frame sort cost at `residency.rs:744-754` is currently
  bounded by `iter_bound().filter(!dispatched_once).count()` ≤ ~`window_size`
  = 512 entries → 4600 comparisons (negligible). With (c) the same sort
  fires plus a push of up to ~512 entries per main frame; total cost is
  still negligible (~512 * (8 bytes triple + HashMap insert) = ~ 20 us at
  most). The real downside is loss of the soft-regression-sentinel
  property the v2-original called out: today `admissions_this_frame.len()
  > max_segments_per_frame` would signal a residency-layer bug; under (c)
  the natural bound becomes ~512 and that signal is lost. Conservative
  choice: keep the cap.

Net: chosen (a). Walked steady-state queue size below.

### Steady-state queue size walk (main 2× render, cap=4) under (a)

- Main frame N: `process_pending_admissions` picks 4 slots; tail drains
  4 into `PENDING_ADMISSIONS` HashMap. HashMap dedups against itself —
  if same slot/gen as already-present, idempotent. Size after N: 4.
- Main frame N+1: another `process_pending_admissions` call. Because no
  render frame fired in between, no ACK arrived, so `dispatched_once`
  is unchanged → the **same** 4 slots are picked. Drain → HashMap upsert
  on identical `(S, gen)` keys → idempotent. Size after N+1: **still 4**.

WAIT. That's the v2-original failure mode resurfacing, isn't it?

No — this is correct, by Q4's walk. The queue dedups idempotently on
identical `(S, gen)`. The 4 entries are NOT lost; they survive the
intervening main frame's overwrite of the Vec because the drain happens
WITHIN `residency_driver` and lands in the cross-world queue BEFORE
`admissions_this_frame.clear()` at line 529 fires next frame. The queue
holds (S, gen=1) until a render frame pops it. Once popped:

- Render frame fires: producer pops 4 entries (cap). PENDING_ADMISSIONS
  size after pop: 0.
- Producer dispatches; pushes 4 ACKs to PENDING_DISPATCHED_ONCE_SLOTS.
- Main frame N+2: `apply_dispatch_acks` drains the ACKs; the 4 slots
  enter `dispatched_once`. `process_pending_admissions` now picks 4
  DIFFERENT slots (the 4 next-closest unfulfilled). Drain → queue size 4
  with 4 NEW entries.
- Main frame N+3: same set re-picked (idempotent merge). Size still 4.
- Render frame fires: pops 4. Size 0.

Steady-state pattern: queue oscillates 0 ↔ 4 entries with main 2× render.
At cap=4 with main 2× render, throughput = 4 dispatches per render frame
= 4 per ~16.7 ms = 240 admissions / sec. v1 achieved ~120 (2 per render
frame). **F1 satisfied: throughput is now `cap × render_freq`, decoupled
from main_freq.**

What if main runs 10× render and cold-start is wide (512 slots
unfulfilled)? Same walk: main frame N picks 4, drain → queue 4. Main
frame N+1 picks same 4 (no ACKs yet), drain → queue 4 (idempotent).
… Main frames N..N+9 all pick the same 4, idempotent. Render frame
fires, pops 4. Main N+10 onward: picks the NEXT 4. Net throughput =
4 per render frame; queue stays bounded at ≤ cap.

**Conclusion**: the queue at steady state is ≤ cap = 4 under (a). The
queue is a *backstop against the cadence mismatch from
`admissions_this_frame.clear()` overwriting* — its job is to survive
the clear, not to accumulate work. Memory footprint: 4 × ~28 bytes ≈
112 bytes. Negligible.

This corrects the v2-original's "≤ ~600 entries" claim (F5 — the
reviewer flagged this as over-stated but harmless; under the revised
design it's actually ≤ cap most of the time; the ≤ 600 envelope only
kicks in if a teleport admits a wider set of (S, gen) pairs before any
render frame fires — which still bounds at 2 × window_size = 1024 in
worst case from the F4 generation-rebind race; still negligible).

### Detailed touch list (file:line + signature change)

1. **`crates/bevy_naadf/src/streaming/noise_dispatch.rs`** —
   - Add `pub static PENDING_ADMISSIONS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<(SlotIndex, u32), WorldSegmentPos>>> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));`
     adjacent to `PENDING_DISPATCHED_ONCE_SLOTS` at line 442 (sibling
     pattern). `LazyLock` because `HashMap::new()` is NOT `const fn`
     (F3 reviewer-verified). Lock acquisition is `PENDING_ADMISSIONS.lock()`
     after deref through `LazyLock`'s `Deref<Target = Mutex<…>>`. No
     functional difference at call sites; same `MutexGuard<HashMap<…>>`.
   - Add `pub fn push_pending_admissions(drained: Vec<(WorldSegmentPos, SlotIndex, u32)>)`
     adjacent to `push_dispatched_once_ack` (line 457). Behaviour: acquire
     the lock; for each `(W_new, S, gen_new)` in `drained`, scan the
     existing HashMap entries to drop any `(S, gen_old)` with `gen_old < gen_new`
     (the entries are stale by construction — single-threaded main world
     ordering guarantees `gen_new` is the latest). Then upsert
     `(S, gen_new) → W_new`. The scan is O(N) per push where N is the
     HashMap size; under the steady-state walk above, N ≤ cap (4), so
     the scan is trivially cheap. (Even under the F4 worst case where N
     could briefly hold ~512 entries during a teleport burst, the scan
     is still microseconds.)
   - Add `pub fn pop_admissions_batch_generation_validated(cap: usize, window_indirection: &[u32], window_generations: &[u32], window_origin: bevy::math::IVec3, window_size: [u32; 3]) -> Vec<(WorldSegmentPos, SlotIndex, u32)>` —
     renamed from `pop_admissions_batch_indirection_validated` to reflect
     the F4-option-(a) TRUE generation check (not the "soft stale-bind"
     framing). Behaviour:
     1. Acquire the lock.
     2. Snapshot all entries to a `Vec<((SlotIndex, u32), WorldSegmentPos)>`.
     3. Sort gen-descending then SlotIndex-ascending (determinism).
     4. For each candidate, compute `local = world_seg - window_origin`;
        if any local coord is outside `[0, window_size[axis])` skip
        (the seg-pos drifted out of the window since push). Then
        `idx = pack(local)`; if `window_indirection[idx] != slot.0`,
        skip (slot now bound to a different world segment, OR slot
        unbound entirely). Then `if window_generations[slot.0 as usize] != gen`,
        skip (the bind exists but at a DIFFERENT generation — stale).
        All three checks while holding the lock; mismatched entries
        are REMOVED from the HashMap during the iteration so they
        don't linger.
     5. Take up to `cap` validated `(W, S, gen)` triples; REMOVE them
        from the HashMap; return them.
     6. Release the lock.
   - Add `pub fn pending_admissions_count() -> usize` — mirrors
     `pending_clear_on_bind_count` / `pending_dispatch_ack_count`.

2. **`crates/bevy_naadf/src/streaming/residency.rs`** —
   - At the tail of `residency_driver` (line 681, immediately AFTER
     `process_pending_admissions(&mut residency);`), append:
     ```rust
     // farlands-precision Phase 12 — drain main's per-frame admissions
     // into the cross-world queue WITHIN the same exclusive system so
     // the next-frame `admissions_this_frame.clear()` at line 529
     // cannot wipe entries before the render world has a chance to pop.
     let drained: Vec<(WorldSegmentPos, SlotIndex, u32)> =
         std::mem::take(&mut residency.admissions_this_frame);
     if !drained.is_empty() {
         super::noise_dispatch::push_pending_admissions(drained);
     }
     ```
     **No re-borrow of `residency` needed beyond the existing `&mut`**.
     `process_pending_admissions` already takes `&mut Residency`;
     the take consumes the field at the end of the same closure.
   - `Residency::admissions_this_frame` (line 83): KEEP the field. Two
     reasons:
     (1) the e2e panic-diagnostic at `e2e/streaming_window.rs:586`
         iterates it during `Update` (BETWEEN PreUpdate's
         `residency_driver` finishing and the next-frame PreUpdate's
         `clear()`). During Update the Vec is empty under the new
         drain (we just took it), so the diagnostic sees zero
         admissions — semantically this is "no admissions to display
         this frame from main's perspective", which is correct (they're
         in the cross-world queue now). The diagnostic doesn't panic
         on empty; it just contributes zero to its histogram. Verified
         consistent.
     (2) backward-compat for any future code path that wants to
         observe the same-frame admissions before they're pushed to
         the queue (e.g. a future diagnostic or test).
   - `Residency::admissions_this_frame.clear()` at line 529: UNCHANGED.
     It now operates on an already-empty Vec (the tail drain emptied
     it last frame; the per-frame populate hasn't run yet). Idempotent
     and cheap.
   - `process_pending_admissions` (lines 731-787): UNCHANGED. Its
     per-frame cap at line 732 is preserved (justification under
     "Decisions → F1 sub-option (a) vs (c)" below).

3. **`crates/bevy_naadf/src/streaming/noise_dispatch.rs`**
   (`StreamingExtractRender`) —
   - **Add field** `pub window_generations: Vec<u32>` parallel to
     `window_indirection` (line 292). Length 512 (matches `window_size`
     product). Populated at `extract_streaming_state` line 631 from
     `residency.window.generations_buffer()` — a NEW public read-only
     accessor on `WindowedSlotMap` returning `&[u32]` (the existing
     `generation_of(slot)` is per-slot O(1); the new accessor exposes
     the whole `Vec<u32>` for the bulk-clone-on-extract pattern that
     `indirection_buffer()` already follows).
   - **Add field** `pub max_segments_per_frame: u32` (the v2-original's
     proposed addition is retained — it's still needed for the producer
     to know the pop cap; the residency's CLI-configurable cap is the
     SSoT per `feedback-ssot-vs-agentic-divergence`). Populated at
     `extract_streaming_state` line 618 from `residency.max_segments_per_frame`
     (the field already exists at `residency.rs:90`).
   - **Modify `extract_streaming_state`** at the streaming branch
     (line 618-641): remove the `admissions_this_frame: residency.admissions_this_frame.clone()`
     (line 621), replace with `admissions_this_frame: Vec::new()`.
     **No drain call here** — the drain happens in main world at the
     tail of `residency_driver`. Add `window_generations:
     residency.window.generations_buffer().to_vec()` and
     `max_segments_per_frame: residency.max_segments_per_frame`.
   - **Default for `StreamingExtractRender`** at line 349-371: add
     `window_generations: Vec::new()` and `max_segments_per_frame: 0`
     (the latter chosen rather than 4 because `Default` is for the
     "no streaming" case where the field is read by no one).

4. **`crates/bevy_naadf/src/streaming/windowed_slot_map.rs`** —
   - Add `pub fn generations_buffer(&self) -> &[u32]` returning
     `self.generations.as_slice()`. Mirrors the existing
     `indirection_buffer() -> &[u32]` accessor (referenced at
     `noise_dispatch.rs:631`).

5. **`crates/bevy_naadf/src/render/construction/mod.rs`** —
   - At the producer's streaming branch (`mod.rs:3177`): replace
     `let admissions = &streaming_extract.admissions_this_frame;` with
     a `pop_admissions_batch_generation_validated` call:
     ```rust
     // farlands-precision Phase 12 — pop up to `cap` admissions from
     // the cross-world `PENDING_ADMISSIONS` queue. The pop helper
     // drops entries whose (slot, gen) no longer matches the current
     // indirection+generation mirror, AND consolidates duplicates
     // (already done at push-time via `push_pending_admissions`'s
     // drop-older-gens scan). The hard generation revalidation at
     // `apply_dispatch_acks` (residency.rs:828-836) remains as the
     // final correctness layer for ACK consumption.
     let cap = streaming_extract.max_segments_per_frame as usize;
     let admissions: Vec<(WorldSegmentPos, SlotIndex, u32)> =
         crate::streaming::pop_admissions_batch_generation_validated(
             cap,
             &streaming_extract.window_indirection,
             &streaming_extract.window_generations,
             streaming_extract.window_origin,
             [
                 crate::WORLD_SIZE_IN_SEGMENTS.x,
                 crate::WORLD_SIZE_IN_SEGMENTS.y,
                 crate::WORLD_SIZE_IN_SEGMENTS.z,
             ],
         );
     ```
   - Producer's loop at line 3208 stays as-is in destructure shape
     (`for (world_seg, slot, slot_gen) in admissions.iter()`); the
     only change is that `admissions` is now an owned `Vec<…>` instead
     of `&Vec<…>` reference. The post-submit ACK push at line 3435
     unchanged.

6. **`crates/bevy_naadf/src/streaming/mod.rs`** —
   - Re-export the new public symbols in the `pub use noise_dispatch::{…}`
     block (lines 52-61): `pending_admissions_count`,
     `push_pending_admissions`, `pop_admissions_batch_generation_validated`.
   - **No system-set wiring change**: the drain lives INSIDE
     `residency_driver`, which is already registered at lines 268-274
     (`PreUpdate`, ordered `apply_dispatch_acks → residency_driver`).
     Sub-option (a) requires no additional system. **This is the load-
     bearing safety of (a) over (b).**

7. **`crates/bevy_naadf/src/streaming/composition_tests.rs`** — three
   primitives per F2 sub-option β (drain lives inside main_frame; see
   "Decisions → F2"):
   - Refactor `simulate_frame` (line 104-249) into THREE helpers:
     1. `simulate_main_frame(state, camera_seg, admit_quota)` — performs
        Passes 1-4 (shift, evict, bind, admit) AND the tail drain
        (mirror of production's tail drain at the new
        `residency_driver` shape). Mutates the simulator's own
        `pending_admissions_queue: HashMap<(SlotIndex, u32),
        WorldSegmentPos>` (the simulator-side mirror of
        `PENDING_ADMISSIONS`).
     2. `simulate_extract_barrier(state)` — semantically the
        no-drain extract. Updates the simulator's mirror of the
        extract's OTHER fields (`window_origin`, `window_indirection`,
        `window_generations`, `cold_start_complete`) by copying from
        `state.residency.window`. **Does NOT touch the admissions
        queue** (the queue lives in main-side state). Effectively
        a snapshot.
     3. `simulate_render_frame(state, cap, ack_quota)` — pops up to
        `cap` entries from `pending_admissions_queue` via the same
        push/pop logic as production (gen-descending sort, generation
        check against `window_generations` mirror), pushes ACKs to
        the simulator's `pending_ack_slots`. The `ack_quota`
        parameter retains v1's semantics: how many ACKs the next
        main frame drains (the production analogue of
        `apply_dispatch_acks` arriving at the next PreUpdate).
   - Add a backward-compat wrapper `simulate_frame_one_to_one(state,
     camera_seg, admit_quota, ack_quota)` that calls
     `simulate_main_frame` → `simulate_extract_barrier` →
     `simulate_render_frame` in sequence — preserves the existing
     1:1 cadence semantics for the six existing trace tests.
   - Existing six trace tests + the v1 race regression test
     (`ack_for_rebound_slot_is_dropped_by_generation_guard`) call
     `simulate_frame_one_to_one` per legacy step; nothing in their
     assertions changes.
   - **New test** `main_frame_pushes_persist_across_intervening_main_frames`:
     simulates the F1 cadence-divergence scenario where two main
     frames fire between render frames. Walk:
     1. `state = SimState::new(cap=4)`.
     2. `simulate_main_frame(state, IVec3::ZERO, 4)` — picks 4
        camera-window slots; tail-drains 4 to queue. Queue size 4.
     3. `simulate_main_frame(state, IVec3::ZERO, 4)` — re-picks the
        SAME 4 (no intervening ACKs; `dispatched_once` unchanged);
        tail-drains 4 to queue with the same `(S, gen)` keys.
        HashMap upsert is idempotent — queue size **still 4**.
        (THIS IS THE KEY ASSERTION: production's
        `admissions_this_frame.clear()` between the two main frames
        does NOT wipe the queue, because the queue lives in the
        cross-world Mutex, not in `admissions_this_frame`.)
     4. `simulate_extract_barrier(state)` — snapshot, no drain.
     5. `simulate_render_frame(state, 4, 4)` — pops 4; queue size 0;
        ACKs pushed.
     6. `simulate_main_frame(state, IVec3::ZERO, 4)` — drains ACKs
        first (4 slots enter `dispatched_once`); picks 4 NEW slots
        (camera-window, not in `dispatched_once`); tail-drains 4
        to queue. Queue size 4.
     7. Assert: after K iterations of "two main, one render, one
        render" the `dispatched_once_slots` count is `4 × K`,
        proving the rate is `cap × render_freq` regardless of how
        many main frames intervened. **THIS IS THE F1 INVARIANT.**
     - **Without the F1 fix**, step 3's drain wouldn't happen (the
       v2-original at extract drain would observe only main frame
       2's wiped Vec). With the F1 fix, the drain happens inside
       each `simulate_main_frame` call, exactly as production now
       does inside each `residency_driver` call. Test fails before
       the fix lands; passes after. Genuine pin.
   - **New test** `stale_admission_for_evicted_slot_dropped_by_generation`:
     mirrors the v1 race but for the admission queue rather than the
     ACK queue. Push `(W_far, S, 1)` via `simulate_main_frame`;
     `simulate_main_frame` again with a camera teleport that evicts
     S and rebinds it to W_near at gen=2 — push triggers the push-
     helper's drop-older-gens scan, leaving only `(W_near, S, 2)`.
     `simulate_render_frame` pops; gen=2 only.
   - **New test** `pop_respects_cap_and_validates_against_window`:
     pre-seed the queue with 8 entries (via direct
     `push_pending_admissions` calls in the test), then pop with
     `cap = 4` — assert exactly 4 returned, queue retains 4.
     Mutate the generation mirror to mark one of the remaining slots
     gen-mismatched; pop another batch — assert the mismatched
     entry is dropped silently while popping.
   - Expected test count growth: 304 (HEAD) → 307 (three new tests
     above, matching the v2-original target).

8. **`crates/bevy_naadf/src/e2e/farlands_walkback.rs`** — Q7 gate-side
   change (reviewer approved as-is per F7):
   - Line 712: `state.sub_phase = FarlandsSubPhase::SettleAtSpawn;` →
     `state.sub_phase = FarlandsSubPhase::InitialWarmup;`
   - One-token edit. No regression risk (F7 walked, PASS).

9. **`crates/bevy_naadf/src/e2e/streaming_window.rs`** — line 586
   panic-diagnostic — UNCHANGED (F8 verified consistent). The iterator
   over `residency.admissions_this_frame` produces zero entries during
   `Update` under the new drain, which the diagnostic correctly handles.

## Decisions & rejected alternatives

### F1 — drain site relocation

**Chosen: sub-option (a) — tail block at the end of `residency_driver`.**

Alternatives walked:

- **(a) Tail of `residency_driver`** [CHOSEN] — single-system,
  no scheduling surface. The `&mut Residency` borrow already exists; the
  drain is one `std::mem::take` + one `push_pending_admissions` call,
  both within the same closure. No race window between populate (Pass 4)
  and drain (tail). **Why this wins**: minimal scheduling surface,
  structurally race-free, the existing `apply_dispatch_acks →
  residency_driver` PreUpdate ordering already guarantees the drain
  fires AFTER the previous frame's ACK consolidation. Mirrors the
  shape of v1's `apply_dispatch_acks` (single-system PreUpdate drain
  of a cross-world Mutex queue).
- **(b) New main-world system in `Update` or `PostUpdate`**
  `drain_admissions_to_render_queue.after(residency_driver)`. Rejected:
  introduces a `ResMut<Residency>` system to a schedule that doesn't
  currently use one, widens scheduling surface for no correctness
  benefit. The "before next PreUpdate" ordering is implicit (different
  schedule) but the surface is wider — a future system added to
  `PostUpdate` that also takes `ResMut<Residency>` would have to be
  ordered against this drain. (a) eliminates this surface.
- **(c) Drop main-side cap; push every camera-window unfulfilled slot
  per frame.** Rejected: widens the queue's peak size from `cap` to up
  to `window_size`, costs a soft-regression sentinel (`feedback-ssot-vs-
  agentic-divergence` flag: today `admissions_this_frame.len() > cap`
  signals a bug; under (c) the natural bound is `window_size`). The
  marginal throughput benefit is zero — under (a), the queue's
  idempotent dedup already produces `cap × render_freq` throughput.
  (c)'s only advantage is a slightly larger queue under bursty
  generation churn, but the F4 worst-case analysis below already
  bounds this at 2 × `window_size` per teleport burst (a few
  microseconds of HashMap ops).

What fact would flip the call? If the implementer finds that
`residency_driver`'s `&mut Residency` borrow can NOT be re-borrowed at
the tail block (because `process_pending_admissions(&mut residency)`
above ends a mutable borrow but the closure structure prevents a fresh
take), they should adopt (b) — a new `Update` system that takes its
own `ResMut<Residency>` and drains. The single-system property is
nice-to-have; (b) is the equally-correct fallback.

### F2 — composition simulator shape

**Chosen: three primitives with the drain INSIDE `simulate_main_frame`
— F2 sub-option β.**

Under F1 sub-option (a), the production drain lives inside
`residency_driver` — which is exactly the call `simulate_main_frame`
mirrors. So the drain primitive naturally lives inside
`simulate_main_frame` (option β). The reviewer's recommended option α
(drain in `simulate_extract_barrier`) corresponds to F1 sub-option (a)
being NOT chosen; under (a), the drain at extract would be a behaviour
the production no longer has, and simulating it would be fiction.

**Rejected:**

- **Option α (drain in `simulate_extract_barrier`)**: rejected because
  it mirrors the v2-original (failed) production shape, not the F1-
  revised shape. The simulator must mirror production; if production
  drains in `residency_driver`, the simulator drains in
  `simulate_main_frame`.
- **Two-primitive shape (`simulate_main_frame` + `simulate_render_frame`,
  no extract-barrier primitive)**: tempting because under (a) the
  extract barrier is a no-op for admissions. But the extract barrier
  still updates the simulator's mirror of `window_indirection` /
  `window_generations` — semantically a snapshot. Keeping it as a
  dedicated primitive (option β with three primitives) makes the
  "what does the extract do?" question explicit and surfaces any
  future change to its behaviour.

What fact would flip the call? If a future revision moves the drain
back to the extract (e.g. if F1 sub-option (a) is reverted), option α
becomes correct again.

### F3 — `LazyLock` vs `once_cell::sync::Lazy`

**Chosen: `std::sync::LazyLock<std::sync::Mutex<HashMap<…>>>`.**

Reviewer verified at the workspace toolchain (rustc 1.95.0) that
`HashMap::new()` is not `const fn`; the v2-original claim was wrong.
The workspace has no existing `LazyLock` or `Lazy` usage (verified by
`grep -rn 'LazyLock\|once_cell\|sync::Lazy' crates/bevy_naadf/src/`
returning nothing) and no `once_cell` crate dependency (verified by
`grep -rn 'once_cell' .../Cargo.toml`). So the choice between
`LazyLock` and `Lazy` is pick-one-with-no-precedent. Picked
`LazyLock` because:

- it's stdlib (stable since 1.80; current toolchain is 1.95);
- adding a `once_cell` dependency for one static is gratuitous when
  stdlib has the type;
- the API is essentially identical for our use (`Deref<Target = Mutex<…>>`).

**Rejected:**

- **`once_cell::sync::Lazy`** — would add a new crate dep for one
  static. The workspace already pulls `once_cell` transitively via
  bevy, but importing it as a direct dep widens the surface.
- **A `parking_lot::Mutex`** — would add a new dep. `std::sync::Mutex`
  is fine; the lock is uncontended (rendered single-threaded per
  Bevy's pipelined-render model; main world single-threaded).

What fact would flip the call? If the workspace's MSRV ever drops
below 1.80, switch to `once_cell::sync::Lazy`. Today (rustc 1.95)
this is not a concern.

### F4 — true generation check via mirror, or honest stale-bind only

**Chosen: option (a) — thread `window_generations: Vec<u32>` through
`StreamingExtractRender` parallel to `window_indirection`. The pop
helper performs a TRUE generation check.**

Reasoning:

- The data shape is clean: `WindowedSlotMap` already maintains
  `generations: Vec<u32>` (`windowed_slot_map.rs:206-211`); exposing
  it via a new `generations_buffer() -> &[u32]` accessor mirrors the
  existing `indirection_buffer() -> &[u32]` shape. The extract clones
  512 × 4 bytes = 2 KiB per frame — negligible (same envelope as
  `window_indirection`).
- The cost is one extra field on `StreamingExtractRender`, one extra
  `.to_vec()` clone per extract, one parameter on the pop helper.
  Net: < 30 lines of trivial code.
- The value is correctness clarity: the pop helper genuinely catches
  `(S, gen_old)` against `(S, gen_new)` bind, NOT just `(S, unbound)`.
  The reviewer's F4 concern was that v2-original's "soft revalidation"
  CLAIMED to do this but COULDN'T; under option (a) the claim becomes
  literally true.
- Even with option (a), the push-time consolidation in
  `push_pending_admissions` remains the load-bearing race protection
  (single-threaded main-world ordering guarantees gen-new arrives
  after gen-old; drop-older-gens scan removes the stale entry before
  it can be popped). The pop-time generation check is the
  belt-and-suspenders layer the reviewer correctly noted v2-original
  lacked. Layered defense, not double work.

Q6 race walk under option (a):

1. Main frame N: bind W1→S, gen=1. `process_pending_admissions` pushes
   `(W1, S, 1)`. Tail drain: queue `{(S, 1) → W1}`. **No extract yet.**
2. Main frame N+1 PreUpdate: residency_driver Pass 1 evicts S
   (camera teleport). on-evict strips S from `dispatched_once`. Pass 3
   rebinds W2→S, gen=2. Pass 4 picks `(W2, S, 2)`. Tail drain:
   `push_pending_admissions([(W2, S, 2)])`. Inside the helper:
   - Existing entries on slot S: `{(S, 1) → W1}`.
   - New entry `gen_new = 2 > gen_old = 1`. Drop `(S, 1)`.
   - Insert `(S, 2) → W2`.
   - **Queue state: `{(S, 2) → W2}` only.** Stale W1 entry GONE
     before any extract / render frame fires.
3. Render frame fires. extract_streaming_state snapshots `window_indirection`
   and `window_generations` from main's WindowedSlotMap — both reflect
   the post-rebind state (indirection maps to S; generations[S.0] = 2).
4. Producer calls `pop_admissions_batch_generation_validated(cap, &window_indirection, &window_generations, …)`.
   Sort gen-descending → only candidate is `(S, 2)`. Validation:
   - `world_seg = W2`; `local = W2 - origin` ∈ window: pass.
   - `window_indirection[pack(local)] = S.0`: pass (S is bound at
     this local position).
   - `window_generations[S.0] = 2 == ack_gen = 2`: pass.
   Pop `(W2, S, 2)`. Dispatch. ACK `(S, 2)`.
5. Main frame N+2: apply_dispatch_acks drains `(S, 2)`. Hard guard:
   `lookup_world(S) == Some(W2) && generation_of(S) == 2`. Pass.
   Insert S into `dispatched_once`.

Net: one dispatch fires, for `(W2, S, 2)`. The W1 dispatch never
happens (queue consolidation killed it). Hypothetical: if a future
refactor breaks the push-time consolidation (e.g. accidentally
re-introduces both `(S, 1)` and `(S, 2)` in the queue), the pop-time
generation check catches `(S, 1)` because `window_generations[S.0] = 2`
matches only `(S, 2)`. Layered defense.

**Rejected option (b)** (drop the soft revalidation, document push-time
as the only load-bearing layer): correct given the single-threaded
main-world ordering argument, BUT the design then has to PROVE
exhaustively that push-time consolidation cannot fail. Under (a), the
proof shrinks: even if push consolidates wrongly, pop's generation
mirror catches it. Cheaper to engineer than to prove.

What fact would flip the call? If the implementer finds that
`WindowedSlotMap` doesn't expose its `generations` slice (it does,
verified at `windowed_slot_map.rs:206-211` — `generation_of(slot)`
indexes into `self.generations` directly, so adding
`generations_buffer() -> &[u32]` is a 3-line accessor) — but even
then a simple `Vec<u32>::from_iter((0..capacity).map(|i| self.generation_of(SlotIndex(i as u32))))`
inside extract would work, costing 512 × O(1) gen-of calls = 512 array
indices, ~5 us.

## Assumptions made

1. **`residency_driver`'s `&mut Residency` borrow can accommodate a
   tail-block `std::mem::take` on `admissions_this_frame`.**
   `process_pending_admissions(&mut residency)` at line 681 ends a
   mutable borrow; immediately after, `std::mem::take(&mut residency.admissions_this_frame)`
   is a fresh mutable borrow on the same `&mut residency` binding —
   non-overlapping with the prior call. Rust's NLL accepts this. If
   the implementer finds an unexpected borrow-checker issue (e.g.
   the `let Residency { window, evictions_this_frame, dispatched_once, .. } = &mut *residency;`
   destructure at line 589-594 escapes its scope unexpectedly), F1
   sub-option (b) — a fresh system with its own `ResMut<Residency>`
   — is the equally-correct fallback.

2. **Bevy's `ResMut<Residency>` in a `PreUpdate` system + the
   single-threaded main-world scheduling means
   `residency_driver` and `apply_dispatch_acks` cannot run in
   parallel.** Verified at `streaming/mod.rs:268-274` — the two are
   wired with `.after(apply_dispatch_acks)` ordering on a single
   schedule. Bevy executes these sequentially.

3. **`StreamingExtractRender.window_generations` is up-to-date at
   producer time.** Same envelope as `window_indirection`: extracted
   at the same site (line 631), read at the same producer entry
   (line 3177 area). The extract→producer ordering is enforced by
   the `RenderSystems::Queue` → `Core3d::PostProcess` → render-graph
   passes pipeline; the producer reads via `Res<StreamingExtractRender>`
   which is rebuilt at every ExtractSchedule.

4. **Main-vs-render cadence ratio is arbitrary.** v2-revised is correct
   under ANY ratio (main faster, main slower, equal). The ratio
   matters only for queue-size dynamics; the F4 walks bound the queue
   at ≤ 2 × `window_size` worst case (the F1 walks bound it at ≤ cap
   in steady state).

5. **`WindowedSlotMap::generations_buffer()` is trivial to add.** The
   existing `indirection_buffer()` returns `&[u32]` from
   `self.indirection_buffer.as_slice()`. The new
   `generations_buffer()` returns `self.generations.as_slice()` —
   verified at `windowed_slot_map.rs:206-211` that `generations:
   Vec<u32>` is the underlying storage.

6. **The simulator's three primitives don't need a Bevy `App`.** The
   composition tests at `composition_tests.rs:1-50` already drive
   `Residency::empty(_)` directly with no app, no GPU, no render
   world. Adding a `pending_admissions_queue: HashMap<…>` field to
   `SimState` is in the same shape — purely data-driven.

7. **`std::sync::LazyLock` works in `static` position.** Verified by
   the stdlib docs and rustc 1.95 — `static FOO: LazyLock<T> = LazyLock::new(|| …);`
   is the canonical pattern. The closure `|| std::sync::Mutex::new(std::collections::HashMap::new())`
   has no captures so is `Fn + Send + Sync` automatically.

8. **`generation_of(SlotIndex)` and `window_generations[slot.0 as usize]`
   return the same value.** Verified at `windowed_slot_map.rs:206-211`:
   `pub fn generation_of(&self, slot: SlotIndex) -> u32 { self.generations[slot.0 as usize] }`.

9. **The producer's 11 early-return paths at `mod.rs:3128-3175` interact
   correctly with the new pop site.** If any guard fires (e.g.
   pipelines not yet compiled), the producer does NOT pop. The queue
   retains its entries; the next render frame that passes all guards
   pops as usual. Desirable — no admissions lost just because a single
   frame had an unready GPU resource. Note: the new pop happens AFTER
   all 11 guards (immediately before the per-segment dispatch loop at
   line 3208), so a guard-firing frame is a true no-op on the queue.

10. **No new dependencies.** `std::sync::{LazyLock, Mutex}`,
    `std::collections::HashMap`, `std::mem::take` are all stdlib.
    The `LazyLock` was added in 1.80; current toolchain is 1.95.

11. **Existing v1 invariants are preserved.** The generation tag
    plumbed through `PENDING_DISPATCHED_ONCE_SLOTS` at
    `noise_dispatch.rs:442` is unchanged. The `apply_dispatch_acks`
    hard generation guard at `residency.rs:828-836` is unchanged.
    The Q6 race walk above re-confirms the layered defense holds
    under the revised drain site.

## Race walks reviewed

### Q4 race walk under F1 sub-option (a) — main re-picks same slot N times before render fires

Walked under the revised drain site (tail of `residency_driver`,
not extract):

1. Main frame N PreUpdate: `apply_dispatch_acks` drains (empty queue
   on first iteration). `residency_driver` Pass 1-3 binds S. Pass 4
   picks `(W, S, 1)` (gen=1). Tail drain: `push_pending_admissions([(W, S, 1)])`.
   Queue: `{(S, 1) → W}`.
2. Main frame N+1 PreUpdate: `apply_dispatch_acks` drains (empty —
   render hasn't fired yet). `residency_driver` Pass 1 has nothing to
   evict (no camera move). Pass 4 picks `(W, S, 1)` AGAIN (same gen
   because no rebind happened; `dispatched_once` empty). Tail drain:
   `push_pending_admissions([(W, S, 1)])`. Inside helper: existing
   entry `(S, 1) → W` matches new entry `(S, 1) → W`. Upsert
   idempotent — queue still `{(S, 1) → W}`. **No accumulation. No
   loss. No bug.**
3. … 97 more main frames repeat step 2. Queue stays at size 1.
4. Render frame fires. Producer pops `(S, 1)`. Dispatch. ACK pushed.
5. Main frame N+100 PreUpdate: `apply_dispatch_acks` drains
   `[(S, 1)]`. Hard guard: `lookup_world(S) == Some(W) && generation_of(S) == 1`.
   Pass. Insert S into `dispatched_once`. Filter at `process_pending_admissions`
   now excludes S. **One dispatch fired. No duplicates. No
   waste.**

Compare to v2-original Q4 walk step 4: that walk concluded "queue ends
up with a single entry, not 100" — but with the v2-original drain at
extract, that single entry was the LATEST main frame's snapshot, and
the prior 99 main frames' admissions were LOST. Under (a), the queue
holds the same single entry too — but the drain happens every main
frame, so no admissions are lost; they're just deduped against
themselves. **The semantic is identical for the same-`(S, gen)` case;
the difference shows up only when the cadences diverge AND the
admissions across frames differ.**

### Q4 race walk with DIFFERENT slots per main frame (real F1 scenario)

This is the case v2-original failed:

1. Main frame N: `process_pending_admissions` picks slots {A, B, C, D}.
   Tail drain: queue `{(A,1), (B,1), (C,1), (D,1)}` → 4 entries.
2. Main frame N+1 (no render in between, no ACKs back): `apply_dispatch_acks`
   drains (still empty). `residency_driver` picks the SAME {A, B, C, D}
   because `dispatched_once` is still empty (filter unchanged). Tail
   drain: idempotent upsert on `(A,1)`, `(B,1)`, `(C,1)`, `(D,1)`.
   Queue still 4 entries.
3. Render frame fires. Producer pops 4. Queue empty.
4. Main frame N+2 (next PreUpdate): `apply_dispatch_acks` drains the
   4 ACKs. {A, B, C, D} enter `dispatched_once`. Pass 4 picks
   {E, F, G, H} (next 4 closest). Tail drain: queue size 4.
5. Render frame fires. Pops 4. Queue empty.

Net: 4 dispatches per render frame regardless of whether main fired
twice between the renders. **Throughput is `cap × render_freq`, not
`cap × min(main_freq, render_freq)`.** F1 satisfied.

What about main frame N+1 picking a DIFFERENT 4 due to an out-of-band
ACK arrival? With the F1 (a) ordering (`apply_dispatch_acks →
residency_driver`), if a render frame fires BETWEEN main N and main
N+1, then `apply_dispatch_acks` at the start of main N+1's PreUpdate
sees the ACKs; `dispatched_once` updates; `process_pending_admissions`
picks 4 NEW slots {E, F, G, H}. Tail drain pushes
`{(E,1), (F,1), (G,1), (H,1)}` into queue. Queue now `{(A..D, 1)}`
(NOT YET POPPED — depends on render frame ordering) ∪ `{(E..H, 1)}` =
8 entries. Next render frame pops 4 (gen-descending; all same gen, so
SlotIndex-ascending — say {A, B, C, D}). Queue: 4 entries `{E..H}`.
Next render frame pops 4. Queue empty.

Wait — does this case violate the "queue ≤ cap" claim above? Yes, briefly,
under the scenario where render fires once between two main frames AND
main picks 4 new slots. Worst-case queue size = 2 × cap = 8 entries.
Under generation-rebind worst case (F4 walk), it could briefly hold
~512 entries for a teleport burst. Still bounded.

### Q6 race walk under F1 (a) + F4 (a) — gen=1 + gen=2 in flight

Already walked above under "F4 — true generation check via mirror".
Confirmed: push-time consolidation drops the gen=1 entry before any
render frame fires; pop-time generation check is the belt-and-suspenders.

### Q7 gate re-entry — UNCHANGED from v2-original

F7 verified the v2-original walk PASSes; gate-side change at
`farlands_walkback.rs:712` is a one-token edit. Re-walked: `AdvanceDistance
→ InitialWarmup` triggers the predicate-driven exit; no infinite loop;
terminates at `AllDone` when `distance_idx >= FARLANDS_DISTANCES.len()`.

## Verification plan

For the impl agent to run:

1. **`timeout 600 cargo build --workspace`** — proves compilation.
   Expected: clean. Field additions on `StreamingExtractRender`
   (`window_generations: Vec<u32>`, `max_segments_per_frame: u32`)
   propagate via `Clone + Debug + Default`. The `Default` impl at
   line 349-371 grows by 2 lines.

2. **`timeout 600 cargo test --workspace --lib`** — runs all
   `composition_tests`. Expected:
   - The six legacy trace tests (`trace_cold_start_origin_stays_fixed_…`,
     etc.) PASS via the `simulate_frame_one_to_one` wrapper.
   - The v1 race regression `ack_for_rebound_slot_is_dropped_by_generation_guard`
     PASSES unchanged.
   - **New test `main_frame_pushes_persist_across_intervening_main_frames`
     PASSES** — proves F1 invariant (queue survives intervening
     main frames). Would FAIL under v2-original's drain site (the
     extract drain would lose admissions across main 2× render
     scenarios).
   - **New test `stale_admission_for_evicted_slot_dropped_by_generation`
     PASSES** — proves push-time drop-older-gens consolidation
     under F4.
   - **New test `pop_respects_cap_and_validates_against_window`
     PASSES** — proves the cap and the in-lock validation against
     the (indirection, generation) mirror pair.
   - Cumulative: 304 → 307 lib tests.

3. **`timeout 600 cargo run --release --bin e2e_render --
   --gate farlands-walkback`** — the canonical verification surface.
   Expected post-fix:
   - All 10 SSIM checks ≥ 0.9 (4 walkback-identity + 6 cold-start
     determinism).
   - Process exit code 0.
   - Gate output: `SSIM verdict — 10/10 checks PASS`.

   Pre-fix baseline: 0/10 PASS (per `11-ssim-and-v1-diagnosis.md`
   tabulated SSIM scores: 0.13 to 0.79; all FAIL).

   **Post-fix SSIM expectations (analytical):**
   - Walkback identity per distance (rows 1-4): SSIM 0.95-0.99
     (genuinely-identical frames at the same camera pose; only TAA
     history differs, converges in 4 stable ticks).
   - Cold-start determinism cross-distance (rows 5-10): SSIM 0.95+
     for `dist-50k vs dist-500k` (both below precision wall);
     0.9-0.95 for pairs involving dist-5M (precision aliasing at
     octave 3 visible but gross structure matches); known-degraded
     case for dist-50M pairs (PRECISION wall, separately tracked).
   - If any non-50M-pair check falls below 0.9 post-fix, the impl
     agent escalates.

**No `cargo run --release --bin bevy-naadf` smokes** per `CLAUDE.md`
binding — the user does the live visual check.

## Risk & escalation

**Risk verdict: low-to-medium — proceed to a single `general-purpose`
impl agent.**

The revision is materially safer than v2-original in the following
ways:

- F1 sub-option (a) puts the drain in a single exclusive system with
  the populate; the v2-original drain-at-extract had a structural
  race that the reviewer correctly identified. Under (a), the race
  is impossible by construction.
- F4 option (a) provides a TRUE generation check at pop-time; the
  v2-original "soft revalidation" was a wording mismatch with what
  the data structure could express. Under (a), the design's claims
  match the implementation's capabilities.
- F3 LazyLock is mechanical; no build-time guesswork.
- F2 three-primitive simulator genuinely models main-2×-render
  cadence; the new test `main_frame_pushes_persist_across_intervening_main_frames`
  fails-before-passes-after, which is the right TDD shape.
- F7 gate-side change preserved (reviewer approved as-is).

Remaining rough edges (call out honestly):

- **The `WindowedSlotMap::generations_buffer()` accessor must be
  added.** Trivial (3 lines), but it touches a primitive that the
  composition tests cover deeply. The impl agent should run the
  full `cargo test --workspace --lib` to confirm no regression in
  the `windowed_slot_map` unit tests after adding the accessor.
- **The new `max_segments_per_frame` field on `StreamingExtractRender`**
  intersects with the `feedback-ssot-vs-agentic-divergence` memory
  — must be populated from `residency.max_segments_per_frame` (the
  SSoT), not hard-coded. The design's touch list (item 3) is
  explicit about this. The impl agent must NOT hard-code 4.
- **The `pop_admissions_batch_generation_validated` helper has
  three validation layers** (window bounds, indirection match,
  generation match). Each must hold the lock and remove mismatched
  entries from the HashMap. The order matters: window bounds first
  (cheapest, skips the rest), indirection second, generation third.
  Test `pop_respects_cap_and_validates_against_window` pins one of
  these layers; the impl agent should add a separate test pinning
  each layer if practical (low-cost paranoia).

**Recommend no pre-impl `delegate-reviewer` dispatch.** The
v2-original→v2-revised loop with the reviewer's findings consumed
the architectural surface; the revised design closes every
high-severity finding. Post-impl, the SSIM gate IS the deterministic
verification surface (Phase 11). 10/10 PASS / FAIL is binary.

**Verdict for the orchestrator: single `general-purpose` impl agent
is the right next step.** The implementation is mechanical-after-
design; the new tests pin the load-bearing invariants pre-impl
(failing) and post-impl (passing); the SSIM gate is the post-impl
verification.

If the post-impl SSIM gate produces a non-50M-pair check below 0.9,
the impl agent escalates to a `delegate-reviewer` dispatch with
the failing check's PNG pair attached. Otherwise, sign off on
10/10 PASS.
