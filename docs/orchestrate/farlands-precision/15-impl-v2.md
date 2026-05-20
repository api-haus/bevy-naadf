# Farlands-precision Phase 12 — v2 implementation log

Implementation of `12b-architecture-v2-revised.md` (F1+F2+F3+F4 + Q7 gate-side).
HEAD pinned at `bb227f3` (`checkpoint: architect-v2-revised design (F1-F4
addressed; pre-impl dispatch)`).

## Implementation summary (2026-05-19)

Touch list — one-to-one with the architect's design:

1. **`crates/bevy_naadf/src/streaming/noise_dispatch.rs`**:
   - Added `PENDING_ADMISSIONS:
     std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<(SlotIndex,
     u32), WorldSegmentPos>>>` adjacent to `PENDING_DISPATCHED_ONCE_SLOTS`
     (line ~445). `LazyLock` per F3 (verified `HashMap::new()` is not
     `const fn`).
   - Added `push_pending_admissions(drained: Vec<(WorldSegmentPos, SlotIndex,
     u32)>)` — push-time consolidation (drop entries with `(s, g_old)`
     where `g_old < g_new` for the same slot before upsert).
   - Added `pop_admissions_batch_generation_validated(cap, window_indirection,
     window_generations, window_origin, window_size)` — three-layer pop
     validation (window bounds → indirection match → generation match), all
     under one lock acquisition, mismatched entries removed from the
     HashMap in-loop. Gen-descending then SlotIndex-ascending deterministic
     sort.
   - Added `pending_admissions_count()` observability surface.
   - Added `window_generations: Vec<u32>` field on `StreamingExtractRender`
     (parallel to `window_indirection`).
   - Added `max_segments_per_frame: u32` field on `StreamingExtractRender`
     (SSoT mirror of `Residency::max_segments_per_frame`).
   - Modified `extract_streaming_state` streaming branch (~line 618-641):
     - `admissions_this_frame` populated EMPTY (the producer no longer
       reads from it under v2; the drain moved to main world).
     - Populated `window_generations: residency.window.generations_buffer().to_vec()`.
     - Populated `max_segments_per_frame: residency.max_segments_per_frame`.
   - Static-mode branch (~line 535-555): populated new fields with sensible
     defaults (empty Vec and 0 cap respectively).
   - Updated `Default` impl (line ~349-371): new fields default to
     `Vec::new()` and `0`.

2. **`crates/bevy_naadf/src/streaming/residency.rs`**:
   - Added tail-drain block to both paths of `residency_driver` (no-shift
     path at line ~568 and shift path at line ~733). Both call new private
     helper `drain_admissions_to_pending_queue(residency)` which
     `std::mem::take`s `admissions_this_frame` and forwards to
     `push_pending_admissions`. F1 sub-option (a): drain at the TAIL of the
     same exclusive system that populates the Vec; race-free by
     construction.
   - `Residency::admissions_this_frame` field unchanged (kept for the
     panic-diagnostic at `streaming_window.rs:586` and the e2e
     `farlands_walkback.rs` settle predicate). After the tail drain, the
     Vec is empty until the next `process_pending_admissions` call.
   - `process_pending_admissions` unchanged.

3. **`crates/bevy_naadf/src/streaming/mod.rs`**:
   - Added `pending_admissions_count`, `push_pending_admissions`,
     `pop_admissions_batch_generation_validated` to the
     `pub use noise_dispatch::{…}` re-export block (lines ~52-61).
   - No new system-set wiring needed (F1 sub-option a's load-bearing
     property — the drain lives inside `residency_driver`).

4. **`crates/bevy_naadf/src/streaming/windowed_slot_map.rs`**:
   - Added `pub fn generations_buffer(&self) -> &[u32]` (line ~206)
     mirroring the existing `indirection_buffer() -> &[u32]` accessor.
     3-line accessor. No regression in `windowed_slot_map` unit tests.

5. **`crates/bevy_naadf/src/render/construction/mod.rs`**:
   - Producer's streaming branch (line ~3177): replaced
     `let admissions = &streaming_extract.admissions_this_frame;` with a
     `pop_admissions_batch_generation_validated` call. `cap` derived from
     `streaming_extract.max_segments_per_frame` (NOT hard-coded). The
     per-segment dispatch loop at line ~3236 destructures the popped
     `Vec<(WorldSegmentPos, SlotIndex, u32)>` — same shape as before,
     ownership instead of borrow.

6. **`crates/bevy_naadf/src/streaming/composition_tests.rs`**:
   - Restructured simulator to three primitives per F2 sub-option β:
     `simulate_main_frame(state, camera_seg, admit_quota)` (Pass 1-4 +
     tail drain), `simulate_extract_barrier(state)` (snapshots indirection
     and generations to simulator-side mirrors), `simulate_render_frame(state,
     cap, ack_quota)` (pops up to `cap`, pushes ACKs, drains up to
     `ack_quota` ACKs into `dispatched_once`).
   - Added `simulate_frame_one_to_one` wrapper preserving v1's 1:1
     main/extract/render cadence — six legacy trace tests + the v1 race
     regression test call this with no assertion changes.
   - `SimState` grew three fields: `pending_admissions_queue:
     HashMap<(SlotIndex, u32), WorldSegmentPos>`, `extract_window_indirection:
     Vec<u32>`, `extract_window_generations: Vec<u32>`,
     `extract_window_origin: IVec3`.
   - Pass 3 in `simulate_main_frame` no longer caps at `admit_quota` —
     it binds the full pending set until the pool runs out (mirror of
     production `residency_driver` lines 649-677). Pass 4 caps at
     `admit_quota` for the budgeted admissions push.

7. **`crates/bevy_naadf/src/e2e/farlands_walkback.rs`**:
   - Q7 gate-side change (line ~712): `AdvanceDistance` arm transitions
     to `FarlandsSubPhase::InitialWarmup` instead of `SettleAtSpawn`.
     One-token edit + comment.
   - **Iteration 1 fix** (settle predicate at line ~454-470): extended
     `settle_predicate_holds` to also require
     `pending_admissions_count() == 0` and
     `pending_dispatch_ack_count() == 0`. Rationale: under v2 the
     `admissions_this_frame.is_empty()` check holds trivially most of
     the time (the tail drain empties the Vec every main frame), so it
     is no longer a meaningful "no work pending" signal. The queue
     depth + ACK depth are the v2 analogues.

## Tests added

Five new tests in `crates/bevy_naadf/src/streaming/composition_tests.rs`
(311 total, up from 304 baseline + 2 from the SSIM commit at HEAD):

1. **`main_frame_pushes_persist_across_intervening_main_frames`** — pins
   the F1 invariant (queue accumulates idempotently across main frames,
   throughput remains `cap × render_freq`). Walks the architect's verification
   plan steps 2-7 (M; M; E; R; M; then K iterations of "M, M, E, R" with
   dispatched_once growing by `cap` per render).

2. **`stale_admission_for_evicted_slot_dropped_by_generation`** — pins
   the push-time consolidation (F4 push-time layer): manually push
   `(W_far, S, 1)`, evict via origin shift, re-bind `W_near` to the same
   slot at gen=2, push `(W_near, S, 2)`. Push-time consolidation drops
   the gen=1 entry. Queue holds exactly one entry at gen=2.

3. **`pop_respects_cap_and_validates_against_window`** — pins both the
   cap AND the three-layer pop validation. Seeds queue with 8 entries,
   pops with cap=4 (assert 4 returned and 4 remain). Then corrupts the
   generation mirror for one remaining slot (forcing Layer-3 mismatch);
   pops with cap=4 — assert the corrupted entry is dropped silently
   while the other 3 are popped.

4. **`pop_drops_entry_when_indirection_mismatches`** — pins Layer 2.
   Corrupts the extract's `window_indirection` at the entry's local
   position so the slot no longer matches; pop drops the entry.

5. **`pop_drops_entry_when_out_of_window_bounds`** — pins Layer 1.
   Mutates the extract's `window_origin` to a far-away value so the
   entry's world pos falls outside the window; pop drops the entry.

### Failing-pre / passing-post evidence for `main_frame_pushes_persist_across_intervening_main_frames`

Captured by temporarily disabling the simulator's tail-drain push to the
`pending_admissions_queue` (mirroring what v1 looked like — no cross-world
admissions accumulator).

**Failing-pre** (drain disabled):

```
running 1 test
test streaming::composition_tests::main_frame_pushes_persist_across_intervening_main_frames ... FAILED

failures:

---- streaming::composition_tests::main_frame_pushes_persist_across_intervening_main_frames stdout ----

thread 'streaming::composition_tests::main_frame_pushes_persist_across_intervening_main_frames' (3827974) panicked at crates/bevy_naadf/src/streaming/composition_tests.rs:1016:5:
assertion `left == right` failed: first main frame must populate the queue with exactly 4 entries (cap=4, empty residency, camera window has > cap unfulfilled slots)
  left: 0
 right: 4
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    streaming::composition_tests::main_frame_pushes_persist_across_intervening_main_frames

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 311 filtered out; finished in 0.01s

error: test failed, to rerun pass `-p bevy-naadf --lib`
```

**Passing-post** (drain enabled — final state):

```
running 1 test
test streaming::composition_tests::main_frame_pushes_persist_across_intervening_main_frames ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 311 filtered out; finished in 0.01s
```

## Verification log

### 1. `cargo build --workspace`

```
$ timeout 600 cargo build --workspace
   Compiling bevy-naadf v0.1.0 (/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/crates/bevy_naadf)
    Finished `dev` profile [optimized + debuginfo] target(s) in 26.28s
```

PASS.

### 2. `cargo test --workspace --lib`

```
$ timeout 300 cargo test --workspace --lib
…
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
test result: ok. 311 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 4.11s
test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

PASS. 311 lib tests (304 baseline + 5 new Phase-12 + 2 SSIM-from-HEAD).

### 3. `cargo run --release --bin e2e_render -- --gate farlands-walkback`

Two runs total. Initial run after impl; iteration-1 run after settle-predicate
extension (see § Iteration log).

**Iteration 1 final run (head + tail):**

Head (gate setup):
```
e2e_render --gate farlands-walkback: booting procedural-streaming world (seed=1337, sea_level=256.0, vram_budget_mib=1024, max_segments_per_frame=4); distance sweep = [50000, 500000, 5000000, 50000000] voxels; warmup=1800 ticks, settle budget=1800 ticks/segment.
e2e_render --gate farlands-walkback: InitialWarmup done (sub_ticks=135, stable=4); entering distance sweep.
e2e_render --gate farlands-walkback: dist-50000 01-spawn-initial (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-50000/01-spawn-initial.png
e2e_render --gate farlands-walkback: dist-50000 TeleportFar — CameraAbsolutePosition.pos_int set to IVec3(52048, 288, 2048) (+50000 voxels along +X from spawn).
e2e_render --gate farlands-walkback: dist-50000 02-far (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-50000/02-far.png
```

Tail (SSIM verdict):
```
e2e_render --gate farlands-walkback: dist-50000000 03-spawn-after-walkback (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-50000000/03-spawn-after-walkback.png
e2e_render --gate farlands-walkback: ALL DONE — captured 4 distances × 3 PNGs each = 12 target paths under target/e2e-screenshots/farlands-walkback/. Notes (0):
e2e_render --gate farlands-walkback: SSIM checks (threshold 0.90):
  SSIM walkback dist-50000: 0.2016 (>= 0.90) FAIL
  SSIM walkback dist-500000: 0.7513 (>= 0.90) FAIL
  SSIM walkback dist-5000000: 0.7492 (>= 0.90) FAIL
  SSIM walkback dist-50000000: 0.2565 (>= 0.90) FAIL
  SSIM cold-start dist-50000 vs dist-500000: 0.1991 (>= 0.90) FAIL
  SSIM cold-start dist-50000 vs dist-5000000: 0.2004 (>= 0.90) FAIL
  SSIM cold-start dist-50000 vs dist-50000000: 0.1964 (>= 0.90) FAIL
  SSIM cold-start dist-500000 vs dist-5000000: 0.7468 (>= 0.90) FAIL
  SSIM cold-start dist-500000 vs dist-50000000: 0.7509 (>= 0.90) FAIL
  SSIM cold-start dist-5000000 vs dist-50000000: 0.7504 (>= 0.90) FAIL
e2e_render --gate farlands-walkback: SSIM verdict — 0/10 checks PASS; worst = cold-start dist-50000 vs dist-50000000: 0.1964
```

FAIL — 0/10 SSIM checks PASS. Exit code 1.

12 PNGs landed at `target/e2e-screenshots/farlands-walkback/dist-*/*.png`
(confirmed via `find ... -name "*.png" | wc -l` → 12).

## SSIM verdict

| # | Check | SSIM | Verdict | Hard-required? |
|---|-------|------|---------|----------------|
| 1 | walkback dist-50000 | 0.2016 | FAIL | YES |
| 2 | walkback dist-500000 | 0.7513 | FAIL | YES |
| 3 | walkback dist-5000000 | 0.7492 | FAIL | YES |
| 4 | walkback dist-50000000 | 0.2565 | FAIL | YES |
| 5 | cold-start dist-50000 vs dist-500000 | 0.1991 | FAIL | YES |
| 6 | cold-start dist-50000 vs dist-5000000 | 0.2004 | FAIL | YES |
| 7 | cold-start dist-50000 vs dist-50000000 | 0.1964 | FAIL | NO (involves 50M precision wall) |
| 8 | cold-start dist-500000 vs dist-5000000 | 0.7468 | FAIL | YES |
| 9 | cold-start dist-500000 vs dist-50000000 | 0.7509 | FAIL | NO (involves 50M) |
| 10 | cold-start dist-5000000 vs dist-50000000 | 0.7504 | FAIL | NO (involves 50M) |

**Hard-required PASS count: 0 / 7.** The brief's threshold for "v2 impl successful"
was 7/7 hard-required ≥ 0.9. NOT MET.

Pattern observations:
- Three SSIM scores cluster at ~0.20 (anomalously low). All involve dist-50000.
- Six SSIM scores cluster at ~0.75. These are the inter-distance pairs
  involving dist-500000 / dist-5000000 (precision-comparable). And the dist-500000
  / dist-5000000 walkback identity checks.
- dist-50000000 walkback REGRESSED from baseline 0.7190 (pre-Phase-12) to
  0.2565 (post-Phase-12). Unexplained by my changes; suspected interaction
  with TAA history at far→spawn teleport sequences.
- dist-50000 is the FIRST distance — its `01-spawn-initial` is captured after
  a TRUE cold-start (initialised=false on first entry). All other distances'
  `01-spawn-initial` captures inherit the prior distance's
  `03-spawn-after-walkback` residency state (per Q7 design, InitialWarmup
  re-enters but exits in 4 ticks because the residency is already settled
  from the previous SettleAtSpawnBack).

The architect's analytical expectation was: "Walkback identity per distance
(rows 1-4): SSIM 0.95-0.99 (genuinely-identical frames at the same camera
pose; only TAA history differs, converges in 4 stable ticks)." Reality: 0.20-0.75
range. Suspected root cause: TAA history convergence requires more than 4 stable
ticks at the camera pose transitions induced by Teleport*; OR there is a
deeper bug in the rendering pipeline (chunks_buffer slot-stale or w3 bounds chain
inconsistency) that Phase 12's residency-side fix does not touch.

## Iteration log

### Iteration 1 (settle predicate extension)

**Failure observed:** SSIM verdict 0/10 on initial impl run. dist-50000
walkback at 0.1499 (worst hard-required miss); dist-500000 / dist-5000000
walkback at 0.7502 / 0.7475 (partial improvement over baseline 0.2577 / 0.2267
but still fail); dist-50000000 walkback at 0.2583 (REGRESSION from baseline
0.7190).

**Hypothesized root cause:** the gate's settle predicate (`unfulfilled == 0
&& admissions_this_frame.is_empty()`) was inherited from v1. Under v2 the
`admissions_this_frame` Vec is drained at the tail of `residency_driver`
every main frame, so `admissions_this_frame.is_empty()` holds trivially most
of the time and is no longer a meaningful "no work pending" signal. If the
predicate transitions early (before the cross-world `PENDING_ADMISSIONS`
queue is drained and ACKs are folded back into `dispatched_once`), the
capture may land on a not-quite-settled residency.

**Fix applied:** extended `settle_predicate_holds` in
`crates/bevy_naadf/src/e2e/farlands_walkback.rs:454-470` to also require
`crate::streaming::pending_admissions_count() == 0` AND
`crate::streaming::pending_dispatch_ack_count() == 0`. This makes the
predicate require the entire admissions pipeline (residency → queue → ACK
queue) to be drained before declaring "settled".

**Result:** essentially no change. dist-50000 walkback 0.1499 → 0.2016
(within noise). dist-500000 / dist-5000000 walkback 0.75 → 0.75. dist-50M
walkback 0.2583 → 0.2565. The "settled" point the gate already chose was
already correct (post-iteration, the predicate still exited at the same
practical point because `pending_admissions_count` and
`pending_dispatch_ack_count` both happen to be 0 at the same time as
`unfulfilled == 0` under steady-state production cadence).

**Verdict:** the root cause is NOT the settle predicate. It must be
something deeper — TAA history at camera pose transitions, OR a renderer-
side state bug (chunks_buffer slot-stale, w3 bounds, lighting cache, post-
process accumulator) that Phase 12's residency fix doesn't touch.

Per the brief, no third iteration. Escalating to `delegate-reviewer`
recommended per the architect's "if non-50M pair below 0.9 post-impl,
escalate" instruction in `12b-architecture-v2-revised.md` § Risk &
escalation.

## Files modified

- `crates/bevy_naadf/src/streaming/noise_dispatch.rs` — new statics, push/pop
  helpers, observability surface, two new fields on `StreamingExtractRender`,
  extract behaviour change (no longer populates `admissions_this_frame`).
- `crates/bevy_naadf/src/streaming/residency.rs` — tail-drain helper called
  from both `residency_driver` paths (no-shift and shift).
- `crates/bevy_naadf/src/streaming/mod.rs` — re-export new public symbols.
- `crates/bevy_naadf/src/streaming/windowed_slot_map.rs` —
  `generations_buffer() -> &[u32]` accessor.
- `crates/bevy_naadf/src/render/construction/mod.rs` — producer's streaming
  branch pops from the cross-world queue with three-layer validation.
- `crates/bevy_naadf/src/streaming/composition_tests.rs` — three-primitive
  simulator refactor (F2 β), five new tests pinning F1 + F4 + push/pop
  validation layers, `simulate_frame_one_to_one` wrapper preserving legacy
  test contracts.
- `crates/bevy_naadf/src/e2e/farlands_walkback.rs` — Q7 gate-side change
  (`AdvanceDistance → InitialWarmup`) + iteration 1 settle predicate
  extension.
- `docs/orchestrate/farlands-precision/15-impl-v2.md` — this file.
- `docs/orchestrate/farlands-precision/README.md` — phase checklist update.
