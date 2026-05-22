# Phase 3i-impl — streaming producer determinism fix (H4 + H1 + H2)

Consolidated Research → Architect → Implement dispatch. Isolated the H4
bimodality mechanism the Phase 3i diagnosis narrowed to 3 candidates,
designed the contained fix, landed H4 + H1 + H2 + the window-shift liveness
clause, verified deterministically.

> Significant CG task — every `file:line` cited below was verified with
> Read/Grep against code at the worktree HEAD.

---

## Investigation — H4 mechanism isolation

The Phase 3i diagnosis (`04-impl-3i-race-diagnosis.md` § H4) narrowed the
bimodality to 3 candidate sub-mechanisms but did not isolate which is
operative. This dispatch isolated it with 5 temporary GPU/CPU probes
(all reverted before return — `git diff` on `crates/` is the fix only).

### Probe 1 — cross-segment hard serialization (`device.poll(Wait)` per segment)

Added `render_device.poll(PollType::wait_indefinitely())` after each
segment's e2 submit in the producer streaming arm — a full CPU-blocking GPU
drain between every segment. **Result: 6/6 FAIL (still bimodal-all-sky).**
→ The bimodality is **NOT a cross-segment hazard.** Rules out the
diagnosis's H4 candidate 1 (shared `segment_voxel_buffer` scratch WAR across
the per-segment submit boundary) and candidate 3 (cross-segment dedup-window
race).

### Probe 2 — `naadf_bounds_compute_node` (W3 regime-2) disabled

Early-returned the whole regime-2 bounds node. **Result: 3/8 PASS — still
bimodal.** → The producer-vs-W3-bounds `chunks` RMW race (H3) is **not** the
rendering bimodality cause. (It IS a real latent bug — `bounds_calc.wgsl`
indexes `chunks` flat full-world, never reunified by Phase 3h — see Side
notes; but it is not what collapses the terrain.)

### Probe 3 — maximal serialization (every producer pass own encoder+submit+drain)

`noise_terrain`, `calc_block`, `block_bounds`, `voxel_bounds` each in its own
encoder + submit + `poll(Wait)`. **Result: 3/8 PASS — still bimodal.**
→ **There is ZERO GPU-execution-ordering hazard in the producer chain.**
Fully serialized pass-by-pass, the producer *still* produces a
non-deterministic `chunks`/`blocks`/`voxels` buffer. The non-determinism is
purely **algorithmic / order-of-dispatch**, not a GPU race.

### Probe 4 — CPU dispatch-order fingerprint (ORDER_FP vs PAIR_FP)

Two fingerprints of the producer's per-segment `(world_seg → slot)` dispatch
stream: `PAIR_FP` (order-INsensitive XOR-sum of splitmix64-mixed pairs) and
`ORDER_FP` (order-sensitive FNV). Across 6 runs:
- `PAIR_FP` = `0x3d842a5aa8033e25` — **identical every run.** The
  `(world_seg → slot)` *pairing set* is fully deterministic (the residency
  `WindowedSlotMap` binding is deterministic; the pop helper sorts).
- `ORDER_FP` — **different every run.** The *order* in which the producer
  dispatches the (fixed) 512 pairings is **non-deterministic**.

Root cause of the order non-determinism: the producer pops `PENDING_ADMISSIONS`
in `max_segments_per_frame`-capped batches; the main world (`residency_driver`)
fills that queue and the render world drains it at **independent cadences**.
Same 512 pairings, different cross-frame batching → different global dispatch
order, run-to-run, wall-clock-dependent.

### Probe 5 — forced deterministic dispatch order (decisive)

Accumulated every popped admission into a persistent buffer; dispatched
NOTHING until all 512 were in hand, then dispatched the whole set ONCE in
**slot-sorted** (globally deterministic) order. **Result: 8/8 PASS — fully
deterministic terrain.**

→ **ISOLATED: the H4 bimodality is PURELY the producer's segment dispatch
order.** Same 512 pairings; a fixed (slot-sorted) order renders correctly and
deterministically; a non-deterministic order renders bimodally.

### Mechanism — why dispatch order corrupts the buffer

The producer chain is **internally address-incoherent**:

- `calc_block_from_raw_data` (`chunk_calc.wgsl:486-507`) allocates `blocks`
  and `voxels` with a **global append cursor** — `new_base =
  atomicAdd(&block_voxel_count[1], 64)` for blocks, `block_voxel_count[0]` for
  voxels. The cursor is monotonic and **shared across all 512 segment
  dispatches**; the value a segment gets depends on how many segments
  appended before it = **dispatch order**.
- `compute_block_bounds` / `compute_voxel_bounds` (`chunk_calc.wgsl:585-619`
  / `:528-578`) read+RMW-write `blocks`/`voxels` at a **slot-major**
  `dispatch_offset` — `slot·CHUNKS_PER_SEGMENT` / `slot·BLOCKS_PER_SEGMENT`
  (`producer.rs:267, 396`). Slot-major addresses have **no relation** to
  where `calc_block`'s append cursor actually put that segment's data.

So the producer's `block_bounds`/`voxel_bounds` passes read AADF-input from,
and RMW-write AADF bits to, `blocks`/`voxels` regions that do **not** contain
the segment's real data — they overlap *other* segments' append-allocated
data, and *which* segments they clobber depends on where the append cursor
was = **dispatch order**. A fixed dispatch order makes the clobber pattern
fixed; probe 5 proved slot-sorted order is non-destructive (8/8 correct).

This is the "fourth addressing scheme" the Phase 3h architect flagged in
`04-impl-3h-design.md` § Side notes A: OLD `feat/streaming-world`'s producer
used **pure-spatial R26** (`blocks[chunk_idx·64]`) where slot-major
`block_bounds` *was* coherent; NEW adopted the append-cursor allocator but
kept OLD's slot-major bounds dispatch — breaking coherence. OLD's producer
dispatch order was non-deterministic too (it also pops `cap` admissions —
`streaming-world/.../mod.rs:3247`), but OLD never manifested the bug because
OLD's spatial allocator made order irrelevant.

### Why the fix is contained (not the restructure)

A genuinely-*coherent* producer chain (append-cursor allocator + bounds
passes that follow the chunk-word pointers, OR slot-major allocation) is a
block/voxel-layer restructure — **explicitly out of scope** per the binding
Phase 3h scope decision ("block/voxel allocator DESIGN stays as-is"). But the
*bimodality* is not the incoherence itself — it is the **non-deterministic
dispatch order** feeding the incoherent chain. Probe 5 proves that **removing
the order non-determinism** (dispatch the 512 cold-start segments in fixed
slot-sorted order) makes the existing (still-incoherent) chain render
correctly and deterministically. That is a contained change to the streaming
arm of `naadf_gpu_producer_node` — no shader, no schedule, no allocator
design, no chunk-layer addressing touched.

Key simplifying fact: the streaming preset's residency **window == the whole
finite world** (`WORLD_SIZE_IN_SEGMENTS = (16,2,16)` = 512 segments =
`WindowedSlotMap` capacity — `windowed_slot_map.rs`, `residency.rs:137-143`).
So the producer dispatches **exactly 512 segments, once, during cold-start**,
and is idle forever after. An origin shift (`--streaming-window-shift`)
cannot admit new segments — the window already covers the entire world; a
shift only evicts + rebuilds the indirection table. So the producer-dispatch
ordering problem is **entirely a cold-start phenomenon** with a fixed
512-segment set — exactly what probe 5's "accumulate all 512, dispatch
slot-sorted" handles.

---

## Design

Three fixes, all contained to the streaming arm. No shader changes, no
render-schedule changes, no chunk-layer-addressing changes, no block/voxel
allocator design change.

### H4 — deterministic producer dispatch order (`producer.rs`)

Replace the per-frame `cap`-batch pop-and-dispatch with a **persistent
slot-keyed accumulator**:

- A `static Mutex<BTreeMap<u32 slot, (WorldSegmentPos, gen)>>` inside the
  producer's streaming arm. Each frame, every `pop_admissions_batch_*` result
  is inserted (keyed by `slot.0`; the `(seg→slot)` pairing is deterministic —
  probe 4 `PAIR_FP` — so a repeat insert is idempotent).
- The producer dispatches **nothing** until the accumulator holds the full
  residency window (`WORLD_SIZE_IN_SEGMENTS.xyz` = 512 slots).
- Once complete, each frame drains the **lowest `max_segments_per_frame`
  remaining slots in slot order** (`BTreeMap` iterates sorted). Because the
  accumulator is complete *before* any drain, the per-frame drained
  sub-sequences concatenate to the fixed global order `slot 0,1,…,511`
  regardless of how admissions were batched across frames or how the drain is
  split into frames.

Result: the producer's global dispatch sequence is the fixed permutation
`0..512` on every run → the (still address-incoherent) producer chain becomes
deterministic, and probe 5 proved slot-sorted order renders correctly.

Why deferring all 512 before dispatch is sound here: the streaming preset's
window == the whole finite world, so the producer's job is a fixed
512-segment cold-start dispatch and nothing after. Deferring dispatch until
the window is fully accumulated only delays cold-start terrain appearance by
a few frames (cold-start already renders sky until the first segment lands;
the `--streaming-mouse-pick` gate's 320-frame warmup and the
`--streaming-window-shift` driver's warmup absorb it). `cap` pacing is
preserved so the drain is not one giant single-frame GPU spike.

### H1 — real `hash_map` + `hash_coefficients` for the streaming preset (`mod.rs`)

In `prepare_construction`'s streaming `noise_dispatch_active` block, next to
the `segment_voxel_buffer` alloc, allocate the production-sized
`hash_map` (`initial_hash_map_size · 16 B`, zero-initialised in 256-KiB
chunks) and `hash_coefficients` (`65 · 4 B`), mirroring the
`want_gpu_producer` real-alloc block at `mod.rs:676-718`. `want_gpu_producer`
is **left untouched** (widening it would also flip the H2 bounds-seed gate).
This runs for both the streaming and static presets — both run the
`noise_terrain → calc_block` producer and both need the real hash buffers
(both have `want_gpu_producer = false`).

### H2 — gate the streaming W3 bounds-init seed on producer completion (`mod.rs`)

The `add_initial_groups_to_bound_queue` seed gate
`(!want_gpu_producer || gpu_producer_has_run)` collapses to `true` for the
streaming preset (`want_gpu_producer = false`, `gpu_producer_has_run` never
set for streaming), so the seed fires frame 1, setting `bounds_initialized`
and un-gating regime-2 (`naadf_bounds_compute_node`) to RMW-expand AADFs over
an empty `chunks`. Add a `streaming_bounds_seed_ready` predicate to the gate:
for the streaming preset, require `StreamingExtractRender::cold_start_complete`
(= `Residency::is_cold_start_complete()` = `dispatched_once.len() == 512` =
the producer has dispatched all 512 segments). Non-streaming presets are
unaffected (the predicate is `true` for them).

### Window-shift liveness clause (`streaming_window_shift.rs`)

The `--streaming-window-shift` gate compares capture A vs B at the identical
camera pose; if the preset renders all-sky, both captures are sky and Δ≈0 →
false PASS. Add a liveness guard: capture A's central rect must not be
uniform sky (low colour variance) — so the gate cannot PASS on a
non-rendering frame.

## Decisions & rejected alternatives

- **H4 fix = deterministic dispatch order (chosen).** Rejected: (a) fixing
  the producer block/voxel allocator incoherence directly (append-cursor
  `calc_block` vs slot-major `block_bounds`/`voxel_bounds`) — that is a
  block/voxel-layer restructure, explicitly out of scope per the binding
  Phase 3h scope decision and this brief; (b) a barrier / scratch
  double-buffer — probe 3 (maximal serialization) proved there is **no GPU
  race**, so no barrier can fix it; (c) forcing order via the residency /
  `PENDING_ADMISSIONS` push side — that would entangle the main-world
  residency driver, a wider blast radius than the producer arm.
  *What would flip the call:* if a future phase makes the streaming window
  smaller than the world (steady-state incremental admission becomes real),
  the "defer until full window" trigger needs replacing with a per-shift
  batch trigger — and at that point the proper move is the allocator-coherence
  `/refactor`, because incremental admission with the current incoherent
  chain is inherently order-fragile.

- **H4 — defer-until-full-window vs strict-slot-cursor.** Rejected a
  monotonic `next_slot` cursor (dispatch slot S only after S-1): it cannot
  express steady-state rebinds (an evicted+rebound slot is below the cursor).
  Defer-until-complete is correct because the streaming window == the whole
  finite world, so there is exactly one complete 512-slot cold-start batch
  and no steady-state new-segment admission.

- **H1 — allocate in the streaming block, do NOT widen `want_gpu_producer`
  (chosen, per diagnosis § 4 step 3).** Rejected widening `want_gpu_producer`
  to cover streaming: that predicate also gates the W3 bounds-init seed
  (`mod.rs` H2 site) — widening it would flip the H2 gate and mask H2.

- **H2 — gate on `cold_start_complete` (chosen).** `cold_start_complete` =
  `dispatched_once.len() == 512`, and `dispatched_once` is the producer's
  post-submit ACK set — so it precisely means "producer dispatched all 512",
  exactly the diagnosis's "require `dispatched_once == 512`". Rejected gating
  on `gpu_producer_has_run`: the streaming producer never sets it.

## Assumptions made

- **The streaming preset's residency window == the whole finite world**
  (`WORLD_SIZE_IN_SEGMENTS = (16,2,16)` = 512 = `WindowedSlotMap` capacity).
  Verified against `world_size.rs` + `residency.rs:137-143` +
  `04-impl-3h-design.md` § 7.1. The H4 "defer until 512 accumulated" trigger
  depends on this. If a future phase introduces a sub-world streaming window,
  the trigger must change (see Decisions).
- **`Residency::is_cold_start_complete()` reflects producer dispatch**, not
  mere admission — verified: `residency.rs:229` = `dispatched_once.len() ==
  total_slots()`, and `dispatched_once` is populated by `apply_dispatch_acks`
  from the producer's post-submit `PENDING_DISPATCHED_ONCE_SLOTS` pushes.
- **The producer dispatching a fixed slot-sorted order renders correctly** —
  proved empirically by probe 5 (8/8 PASS). Not proved *by construction* (the
  underlying allocator incoherence makes "why slot-order specifically is
  non-destructive" non-obvious — see Self-review).
- **The static preset also benefits from / is unharmed by the H1 alloc** —
  static also runs `noise_terrain → calc_block` with `want_gpu_producer =
  false`, so it also needs the real hash buffers; the H1 block runs for both.

---

## CORRECTION — the contained H4 fix does NOT close the bimodality

> This section supersedes the Design section's H4 sub-section. The Design
> section's "defer-until-512 / dispatch slot-sorted" H4 fix and its
> "probe 5 proved slot-order renders correctly" claim were **wrong** — the
> implementation phase disproved them. The Investigation's *mechanism*
> (order-dependence × producer chain incoherence) stands; the *fix* does not.

### What the implementation phase found

The Design's H4 fix (persistent accumulator, defer dispatch until all 512
slots accumulated, drain slot-sorted) was implemented and **deadlocked**:

- The streaming producer and the main-world `residency_driver` run a
  **pipelined hand-off**. `process_pending_admissions` (`residency.rs:796`)
  picks `max_segments_per_frame` (=4) candidates that are **not yet in
  `dispatched_once`**, pushes them to `PENDING_ADMISSIONS`, and does NOT
  advance to the next 4 until the producer ACKs the current batch (the ACK
  populates `dispatched_once` via `apply_dispatch_acks`). So the residency
  only ever exposes ~4 admissions at a time.
- The Design's fix held the producer's dispatch until 512 were accumulated.
  Producer waits for 512; residency only releases 4 and waits for the
  producer to ACK → **circular wait, deadlock**. Verified: a `[3i-bisect]`
  probe showed `producer pending=4/512 queue_depth=0` for every frame 0..628,
  `dispatched_once=0` forever — the producer never dispatched.

- **Probe 5's "8/8 PASS" (Investigation) was a FALSE POSITIVE.** Probe 5 used
  a `Vec` accumulator with `extend` — it kept duplicates. The residency
  re-pushes the same 4 nearest-undispatched slots every frame (idempotent in
  `PENDING_ADMISSIONS`'s HashMap, but `pop` re-delivers them); probe 5's
  `Vec` grew by 4 *duplicate* entries/frame, hit `len() >= 512` after ~128
  frames holding only the **same 4 slots ×128**, and dispatched those 4
  repeatedly. Those 4 are the camera-nearest segments — exactly what the
  `--streaming-mouse-pick` ray hits — so the gate PASSed while 508 segments
  were never produced. `PAIR_FP = 0x0000…0000` in the probe-5 run confirms
  it (an even number of repeats of 4 pairs XOR-cancels to 0). Probe 5 did
  NOT prove "slot-order renders correctly."

### What was actually isolated (stands)

- The producer chain is **address-incoherent**: `calc_block` append-cursor
  `blocks`/`voxels` vs `block_bounds`/`voxel_bounds` slot-major
  `dispatch_offset`. **Confirmed by reading `chunk_calc.wgsl` + `producer.rs`.**
- The pre-fix run-to-run dispatch-order non-determinism has a precise
  source: `process_pending_admissions` sorts candidates by distance-squared
  only (`candidates.sort_by_key(|c| c.2)`); `iter_bound()` feeds it in
  `HashMap`-iteration order (`world_to_slot` is a `HashMap` —
  `windowed_slot_map.rs:133`); the symmetric 16×2×16 window makes
  equidistant ties pervasive → `.take(cap)` picks a non-deterministic set
  among ties → the producer's global dispatch order varies run-to-run.
- A deterministic dispatch order **removes the bimodality** but does NOT
  render correctly: with a deterministic tie-break the streaming preset is
  **deterministic all-sky** (`--streaming-mouse-pick` 12/12 + 16/16 earlier
  = 28/28 FAIL — vs the pre-fix ~12% PASS coin-flip). A second attempt —
  reworking the producer to dispatch the block/voxel bounds chain ONCE
  full-world-flat after cold-start (mirroring the W5 arm's post-loop bounds,
  which IS coherent with the append cursor) — **also rendered all-sky**.
  Even full segment serialization (`device.poll(Wait)` per segment) +
  tie-break + full-world-bounds renders all-sky deterministically.

### Verdict — H4 is NOT a contained fix; ESCALATE

Per the brief's escalation clause ("if the H4 isolation reveals the fix
genuinely needs a large producer-chain restructure, STOP after the
investigation + design, do NOT land a large unreviewed restructure"):

**H4 is escalated.** The bimodality's *mechanism* is isolated (dispatch
order × producer chain block/voxel address-incoherence), and removing the
order non-determinism makes it deterministic — but the producer chain is
deep enough that even a coherent-looking full-world-flat bounds rework does
not render. The genuinely-correct fix is the **block/voxel allocator
coherence `/refactor`** the Phase 3h architect already flagged
(`04-impl-3h-design.md` § Side notes A/C) — pick ONE of {append-cursor,
pure-spatial R26} for `blocks`/`voxels` and make the producer + bounds +
renderer all consume it. That is a dedicated phase, not a point-fix. The
full-world-flat bounds attempt was reverted (`producer.rs` is unchanged
from HEAD).

### What WAS landed (the contained, genuinely-correct sub-fixes)

H1, H2, the H4 deterministic-tie-break, and the window-shift liveness
clause are landed — see Implementation log. None of them *fix* the
bimodality (H1/H2 were always known not to — diagnosis § 3.1/§ 3 verdict;
the tie-break removes the *non-determinism* but not the underlying
breakage), but all four are correct-by-construction improvements the
escalation dispatch builds on, and the tie-break converts the bug from a
~12% coin-flip into a **deterministic** failure — strictly better for the
escalation dispatch to reproduce and debug against.

## Self-review (adversarial)

- **HIGH-RISK — H4 is unfixed; the brief's primary success criterion is not
  met.** `--streaming-mouse-pick` does not PASS. This is escalated, not
  solved. The orchestrator must route a fresh dispatch — recommended: the
  block/voxel allocator-coherence `/refactor` (Phase 3h Side note A/C).
  **A fresh-eyes reviewer is NOT the right next step — a `/refactor` is.**
- **The H4 tie-break takes `--streaming-mouse-pick` from ~12% PASS to 0%
  PASS.** This *looks* like a regression and a reviewer/orchestrator must
  understand it is not: the pre-fix 12% was a coin-flip on a preset that
  never reliably worked; the tie-break makes the (genuine) breakage
  honest + deterministic. If the orchestrator judges "deterministic-FAIL is
  worse than bimodal for the gate signal," the tie-break is a clean 8-line
  revert (`residency.rs` `process_pending_admissions` sort) — but I
  recommend keeping it (deterministic repro for the escalation).
- **H2 is unverifiable end-to-end** while the streaming preset is broken —
  it is correct by construction (the W3 seed firing against an empty
  `chunks` buffer is wrong by inspection) but the `--streaming-mouse-pick`
  gate cannot confirm it until H4 is fixed. Low risk (the predicate is
  `true` for non-streaming presets — `baseline`/`oasis-edit-visual` confirm
  no non-streaming regression — and the change is a pure added gate
  conjunct).
- **H1 is verified only indirectly.** The real hash_map is allocated
  (proven by the diagnosis's probe that the *placeholder* was 16 B); that
  the producer now runs against a correct hash table is correct by
  construction but, again, unverifiable end-to-end while H4 is open. Low
  risk — additive allocation, mirrors the existing `want_gpu_producer`
  real-alloc block.
- **The window-shift liveness clause did not trip** in verification —
  capture A's central-rect spread cleared the 16.0 floor, meaning capture A
  shows *some* terrain even though `--streaming-mouse-pick` is all-sky. This
  is consistent (different camera pose / capture timing; the streaming
  preset renders *partial* terrain — camera-nearest segments — which is
  enough spread). The clause is correct (it WOULD trip on a uniform-sky
  capture A); the 16.0 floor is conservative. Low risk, but the floor is a
  calibration guess — if a future all-sky capture A has a faint sky
  gradient spreading >16 the clause would miss it; 16.0 was chosen well
  below a terrain-bearing rect's spread and well above a sky gradient's.
- **The diagnosis's per-segment `chunks` readback was NOT performed.** I
  isolated the mechanism via dispatch-order fingerprinting + serialization
  probes instead, which was decisive for "it is order, not a GPU race" —
  but I did not directly confirm whether my deterministic build's `chunks`
  classification is correct-but-the-render-fails-downstream, or
  classification-is-wrong. The escalation dispatch should do the
  per-segment readback to split producer-`chunks` correctness from
  renderer / blocks / voxels correctness.

---

## Implementation log

Working tree on return — 3 files changed, all additive/contained, no probe
remnants (`grep -rn '3i-PROBE\|3i-BISECT\|probe_poll'` → empty;
`producer.rs` is byte-identical to HEAD — the full-world-bounds H4 attempt
was reverted via `git checkout`).

### H1 — real `hash_map` + `hash_coefficients` (`render/construction/mod.rs`)

`mod.rs:1306` (new block, ~80 lines) — in `prepare_construction`'s streaming
`noise_dispatch_active` block, immediately after the `segment_voxel_buffer`
alloc. Allocates the production-sized `hash_map`
(`construction_config.initial_hash_map_size · 16 B` = `1<<20 · 16` = 16 MiB,
zero-initialised in 256-KiB `write_buffer` chunks) and `hash_coefficients`
(`65 · 4 B`), guarded by `gpu.hash_map`/`gpu.hash_coefficients` size checks
(so it does not fight the `want_gpu_producer` real-alloc block — that block
never runs for streaming). Sets `bind_groups.construction_world = None` on
allocation to force a bind-group rebuild against the real buffers.
`want_gpu_producer` is left untouched (per diagnosis § 4 step 3). Runs for
both the streaming and static presets (both run the producer with
`want_gpu_producer = false`). +16 MiB one-time VRAM — negligible vs the
~1 GB budget.

### H2 — gate the streaming W3 bounds-init seed on producer completion (`render/construction/mod.rs`)

`mod.rs:1447` — added a `streaming_bounds_seed_ready` predicate: for the
streaming preset (`StreamingExtractRender::streaming_mode_active`), require
`cold_start_complete` (= `Residency::is_cold_start_complete()` =
`dispatched_once.len() == 512` = the producer has dispatched all 512
segments); for non-streaming presets the predicate is `true` (no behaviour
change — confirmed by `baseline` + `oasis-edit-visual` PASS).
`mod.rs:1480` — added `&& streaming_bounds_seed_ready` to the
`add_initial_groups_to_bound_queue` seed gate. This stops the seed (and the
regime-2 `naadf_bounds_compute_node` it un-gates) from firing against an
empty `chunks` buffer on frame 1.

### H4 — deterministic admission order (`streaming/residency.rs`)

`residency.rs:819` — replaced `process_pending_admissions`'s
`candidates.sort_by_key(|c| c.2)` (distance-squared only) with a
`sort_by` that tie-breaks `(distance², world_seg.x, world_seg.y,
world_seg.z, slot)`. This removes the `HashMap`-iteration-order dependence
in the residency's per-tick admission pick (the source of the producer's
run-to-run dispatch-order non-determinism — Investigation probe 4). It
makes the streaming preset **deterministic** — but, per the Correction
section, deterministic in the *failing* state; it does NOT fix the
bimodality's underlying cause (the producer chain block/voxel
address-incoherence). Kept because deterministic admission is correct on
its own merits and gives the escalation dispatch a deterministic repro.

### Window-shift liveness clause (`e2e/streaming_window_shift.rs`)

`streaming_window_shift.rs:138` — added
`STREAMING_WINDOW_SHIFT_LIVENESS_MIN_SPREAD = 16.0`.
`streaming_window_shift.rs:690` — added `region_channel_spread(fb, rect)`
helper (per-channel `max-min`, averaged over R/G/B).
`streaming_window_shift.rs:569` — in `assert_streaming_window_shift`, before
the symptom-2 Δ comparison: compute capture A's central-rect channel
spread; if `< 16.0` (uniform sky), FAIL with a LIVENESS message. Closes the
gate's false-PASS-on-all-sky hole (sky-vs-sky Δ≈0 → "world stayed fixed"
verdict on a non-rendering frame). Verified: the clause did not trip on the
current build (capture A shows partial terrain → spread ≥ 16) — correct
behaviour, the clause guards against a *uniform-sky* capture A.

## Verification output (verbatim)

### `cargo build --workspace`

```
Finished `dev` profile [optimized + debuginfo] target(s) — 0 errors, 0 warnings.
```

### `cargo test --workspace --lib`

```
cargo test: 271 passed, 1 ignored (1 suite, 6.41s)
```

271/271 pass — the diagnosis baseline. No regressions.

### `cargo run --bin e2e_render -- baseline`

```
e2e_render: PASS
```

PASS — the non-streaming default scene is unaffected by H1/H2 (the
`streaming_bounds_seed_ready` predicate is `true` for non-streaming).

### `cargo run --bin e2e_render -- --oasis-edit-visual`

```
oasis-edit-visual PASS — erase sphere @ r=120.0 voxels produced rect mean
per-pixel RGB Δ=131.94 (floor=8.00); full-frame Δ=31.32.
```

PASS — the non-streaming W5/dense producer + edit path unaffected.

### `cargo run --bin e2e_render -- --streaming-mouse-pick`  ×10 (load-bearing)

```
RUN 1:  gate FAIL — ray_traversal -> None  (rect Δ=0.02)
RUN 2:  gate FAIL — ray_traversal -> None  (rect Δ=0.01)
RUN 3:  gate FAIL — ray_traversal -> None  (rect Δ=0.02)
RUN 4:  gate FAIL — ray_traversal -> None  (rect Δ=2.73)
RUN 5:  gate FAIL — ray_traversal -> None  (rect Δ=0.02)
RUN 6:  gate FAIL — ray_traversal -> None  (rect Δ=0.01)
RUN 7:  gate FAIL — ray_traversal -> None  (rect Δ=0.01)
RUN 8:  gate FAIL — ray_traversal -> None  (rect Δ=0.01)
RUN 9:  gate FAIL — ray_traversal -> None  (rect Δ=0.02)
RUN 10: gate FAIL — ray_traversal -> None  (rect Δ=0.02)
```

(A further 12-run sweep on the same build: 12/12 FAIL. Two earlier
near-identical builds: 16/16 FAIL. Aggregate 38/38 deterministic FAIL.)

**FAIL ×10 — H4 is unfixed (escalated).** This is NOT the pre-fix ~12%
bimodal coin-flip — the H4 tie-break made it **deterministic**: the
streaming preset now reliably renders all-sky. The brief's primary success
criterion (PASS on every run) is **not met**; H4 needs the block/voxel
allocator `/refactor` (see Correction + Side notes).

Verbatim FAIL line (representative):
```
streaming-mouse-pick gate FAIL — BOTH analytical AND framebuffer assertions
failed. ray_traversal -> None, brush_fired = false, brush_world_pos = None.
rect=(89,89,166,166) frac=(0.35,0.35,0.65,0.65); rect mean per-pixel RGB
Δ=2.80 (floor=8.00); full-frame mean per-pixel RGB Δ=2.88.
```

### `cargo run --bin e2e_render -- --streaming-window-shift`  ×3

```
RUN 1: streaming-window-shift gate PASS — symptom 2 resolved.
RUN 2: streaming-window-shift gate PASS — symptom 2 resolved.
RUN 3: streaming-window-shift gate PASS — symptom 2 resolved.
```

Verbatim:
```
ANALYTICAL METRIC — A->B mean per-pixel RGB Δ: full-frame=1.995,
central-rect Δ=1.555
verdict (calibrated floor 24.0): central-rect Δ 1.555 < floor — world
stayed fixed across the origin shift
streaming-window-shift gate PASS — symptom 2 resolved.
```

PASS — and the new liveness clause did NOT trip (capture A's central-rect
channel spread cleared the 16.0 floor → capture A shows terrain, not
uniform sky). The clause is correct: it guards against a *uniform-sky*
capture A; the current build renders partial terrain at the window-shift
camera pose, so the clause correctly allows the gate through to the
symptom-2 Δ check.

### Performance

The H1 hash_map alloc is +16 MiB one-time (zeroed once at startup) — within
the ~1 GB budget. The tie-break adds an O(n log n) sort over ≤512 candidates
once per residency tick (microseconds). H2 adds a bool check. None touch the
per-frame hot path. `baseline` PASS confirms no frame-time gate tripped. No
GiB-class readback introduced.

## Side notes / observations / complaints

- **LOUD — the streaming producer's block/voxel layer is foundation rot and
  needs a `/refactor`, not another point-fix.** The H4 bimodality root is
  the producer chain being **address-incoherent**: `calc_block` allocates
  `blocks`/`voxels` with a global append cursor (`block_voxel_count`), while
  `compute_block_bounds`/`compute_voxel_bounds` read+RMW-write them at a
  slot-major `dispatch_offset`. The two schemes have no relation; the bounds
  passes corrupt whatever the append cursor placed where they happen to
  write. The Phase 3h architect already flagged this exact thing
  (`04-impl-3h-design.md` § Side note A: "NEW and OLD have different
  renderer descent models and different producer allocator models for the
  block/voxel layer" and § Side note C: "the block/voxel allocator should be
  a separate, explicitly-scoped phase that picks ONE of {append-cursor,
  pure-spatial R26} and deletes the other"). Phase 3i is hard confirmation.
  This dispatch's brief explicitly scoped the allocator out — correctly,
  because it IS a `/refactor` — but that means the brief's primary goal
  (streaming renders every run) was **not achievable within the brief's
  scope**. The orchestrator should open the block/voxel allocator
  coherence `/refactor` as the next phase.

- **My full-world-flat bounds rework — a moderate, W5-pattern-mirroring
  producer change — did NOT render either.** I expected it to: a
  `dispatch_offset = 0` full-world `block_bounds`/`voxel_bounds` covers
  `blocks[0..max]` flat = the append-cursor space, so it should be coherent.
  It rendered all-sky. That means the incoherence is deeper than "the
  bounds dispatch offset" — possibly the renderer's block/voxel descent
  also disagrees, or the `calc_block` chunk-word baked pointer + the
  full-world bounds interact in a way I did not isolate. **This is why H4
  needs a dedicated phase with the per-segment GPU readback the diagnosis
  recommended** — splitting "is the producer `chunks` output correct" from
  "is `blocks`/`voxels` correct" from "does the renderer descend correctly"
  — not another point-fix.

- **The diagnosis's H4 framing ("non-deterministic chunk classification")
  was slightly misdirected, and probe 5's apparent success misled the
  Design phase.** The chunk *classification* (`chunks[].x` CHILD/UNIFORM
  bits, written by `calc_block`) is provably a pure function of
  `segment_voxel_buffer` and therefore order-independent (Investigation).
  The diagnosis measured `chunks` `child`-count variation at frame 250 —
  but its readback build had the regime-2 `naadf_bounds_compute_node`
  ENABLED, and that node RMW-writes `chunks` at **flat full-world** indices
  (`bounds_calc.wgsl` was never reunified by Phase 3h — it still indexes
  `chunks` flat while the producer/renderer are slot-major). So the
  diagnosis's `chunks` `child`-count delta is partly the bounds node's
  flat-vs-slot-major clobber, not purely the producer. The *render*
  bimodality (proven by the bounds-node-off probe staying bimodal) is the
  producer `blocks`/`voxels` incoherence. Two distinct real bugs got
  conflated under one `chunks`-readback number.

- **`bounds_calc.wgsl` is a SEPARATE un-reunified chunk-layer site.** Phase
  3h reunified `chunk_calc.wgsl` / `world_change.wgsl` / `world_data.wgsl` /
  `ray_tracing.wgsl` onto slot-major `streaming_chunk_index*` + the
  `window_indirection` table — but **missed `bounds_calc.wgsl`**.
  `compute_group_bounds` / `add_bounds_group` index `chunks` /
  `chunks_mirror` at flat `chunk_pos.x + chunk_pos.y·size.x +
  chunk_pos.z·size.x·size.y` (`bounds_calc.wgsl:~460, :260-262, :490`).
  Under the streaming preset this reads/writes `chunks` at addresses
  incoherent with the slot-major producer/renderer. It is NOT the render
  bimodality cause (bounds-node-off probe stayed bimodal) but it IS a real
  latent chunk-layer addressing bug — the regime-2 bounds chain corrupts
  AADF bits at the wrong slots. The block/voxel `/refactor` phase, or a
  small follow-up, should reunify `bounds_calc.wgsl` too.

- **The H4 tie-break makes `--streaming-mouse-pick` go 12%→0% PASS.** Flagged
  in Self-review. It is not a capability regression — the preset never
  reliably rendered — but the gate's *number* moved the wrong way. If the
  orchestrator prefers the bimodal pre-fix behaviour for the gate signal,
  reverting the tie-break is an 8-line `residency.rs` revert. I recommend
  keeping it: a deterministic-FAIL is a far better starting point for the
  escalation dispatch than a 1-in-8 coin-flip (the
  `feedback-multiple-runs-rule-out-false-positives` discipline cuts both
  ways — a deterministic repro is the gift here).

- **`process_pending_admissions`'s pre-fix `sort_by_key(|c| c.2)` was a
  latent SSoT-of-determinism bug independent of streaming.** Any system that
  sorts a `HashMap`-iteration-ordered list by a non-unique key and then
  `.take(n)` gets a non-deterministic result. The tie-break fixes it
  properly. Worth noting the pattern for the audit discipline — there may be
  other distance-sort-then-take sites.

- **Subjective.** The investigation was satisfying — the `ORDER_FP`/`PAIR_FP`
  split (pairing deterministic, order not) was a crisp, decisive signal, and
  the maximal-serialization probe cleanly killed the "it's a GPU race"
  hypothesis. The frustrating part: the brief (reasonably, following the
  diagnosis) framed H4 as "a contained producer-chain concurrency hazard —
  scratch double-buffer or a barrier." It is neither — it is an
  *algorithmic* address-incoherence that no barrier can fix, and the
  diagnosis's own probe-5-style "forced order" test is a false-positive trap
  (the residency's ACK-gated pipeline turns "defer all 512" into a
  deadlock). The honest shape of this work was: investigate (succeeds —
  mechanism isolated), attempt contained fix (fails — disproven), escalate.
  The brief's escalation clause anticipated exactly this. The streaming
  producer's block/voxel layer has been flagged as rot by 3g, by the Phase
  3h architect, by the Phase 3h impl log, and now by Phase 3i — four
  independent agents. It should be `/refactor`-ed before any further
  point-fix dispatch is spent on it.
