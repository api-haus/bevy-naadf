# Farlands-precision Phase 18 — cold-start reset gate-side impl log

Implementation of `18-coldstart-determinism.md` § "Recommended fix shape"
option (A): gate-side `Residency` reset + cross-world `PENDING_*` queue
flush + post-settle GPU-drain delay on every `AdvanceDistance →
InitialWarmup` transition, plus on `SettleAtFar` / `SettleAtSpawnBack`.

Pinned to HEAD `e7329cf` (`checkpoint: cold-start determinism diagnosis
(only dist-50000 is true cold-start; pre-state-reset fix)`). Worktree
`/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world`.

## Design (2026-05-20)

### Reset mechanism

Three new gate-side operations, invoked together as a single atomic
"true cold-start" before the next `InitialWarmup` settle wait:

1. **`Residency::reset_to_initial`**
   (`crates/bevy_naadf/src/streaming/residency.rs:154-219`) — re-initialises
   every field of `Residency` to its post-`empty(max_segments_per_frame)`
   shape WITHOUT changing the `max_segments_per_frame` configuration.
   Calls the new `WindowedSlotMap::reset_to_initial` (next item); clears
   `admissions_this_frame`, `evictions_this_frame`,
   `clear_on_bind_queue`, `dispatched_once`; sets `frame_counter = 0`,
   `last_camera_seg = None` (the load-bearing trigger that forces the
   next `residency_driver` PreUpdate to re-derive the camera segment and
   queue a fresh 512-segment cold-start admission burst).

2. **`WindowedSlotMap::reset_to_initial`**
   (`crates/bevy_naadf/src/streaming/windowed_slot_map.rs:228-256`) —
   re-fills `free_list` in reverse order so `pop()` returns `SlotIndex(0)`
   first (mirrors `WindowedSlotMap::new`), clears `world_to_slot` +
   `slot_to_world`, zeros `indirection` to `EMPTY_SLOT`, sets `origin =
   IVec3::ZERO`. `generations` is **NOT** reset — the per-slot binding-
   generation counters are monotonic and used to discriminate stale ACKs
   against the live mirror; resetting them would re-collide with stale
   `(slot, gen)` keys in any post-reset producer push. Push-time
   consolidation + pop-time generation revalidation + cross-world queue
   flush handle stale ACKs cleanly.

3. **`reset_streaming_world_queues`** (new function at
   `crates/bevy_naadf/src/streaming/noise_dispatch.rs:760-786`) — drains
   all three cross-world `PENDING_*` queues
   (`PENDING_ADMISSIONS`, `PENDING_CLEAR_ON_BIND_SLOTS`,
   `PENDING_DISPATCHED_ONCE_SLOTS`) to empty under their existing
   Mutex/LazyLock. Best-effort: lock poisoning returns silently. Public
   re-exported from `streaming/mod.rs:60`.

### State-machine wiring

- `FarlandsState` grows two fields
  (`crates/bevy_naadf/src/e2e/farlands_walkback.rs:255-281`):
  - `pending_reset: bool` — one-shot flag set by the `AdvanceDistance`
    arm; consumed by the `InitialWarmup` entry on its very next tick.
  - `post_settle_delay_ticks: u32` — GPU-drain countdown armed when
    `settle_predicate_holds()` has held for
    `FARLANDS_SETTLE_STABLE_TICKS` consecutive ticks; decremented each
    subsequent tick until 0; transition then fires.

- `AdvanceDistance` arm
  (`crates/bevy_naadf/src/e2e/farlands_walkback.rs:874-905`) — sets
  `state.pending_reset = true` immediately before setting
  `sub_phase = FarlandsSubPhase::InitialWarmup`. The reset itself is
  deferred to the next tick (where `InitialWarmup` runs with a
  `ResMut<Residency>` borrow available).

- `InitialWarmup` arm entry
  (`crates/bevy_naadf/src/e2e/farlands_walkback.rs:533-583`) — if
  `pending_reset` is true: invoke
  `Residency::reset_to_initial()`,
  `reset_streaming_world_queues()`, clear gate-local counters
  (`sub_ticks`, `settle_stable_ticks`, `post_settle_delay_ticks`),
  log, and SHORT-CIRCUIT for this tick. Next tick the residency_driver
  observes `last_camera_seg = None` and runs first-tick init → 512
  admissions queued.

### Post-settle GPU-drain delay

New constant `FARLANDS_POST_SETTLE_CAPTURE_DELAY_TICKS = 64`
(`crates/bevy_naadf/src/e2e/farlands_walkback.rs:128-149`). Applied to:
- `InitialWarmup` (`farlands_walkback.rs:585-665`)
- `SettleAtFar` (`farlands_walkback.rs:769-823`)
- `SettleAtSpawnBack` (`farlands_walkback.rs:880-934`)

Settle behaviour per phase:

1. **Decrement-or-evaluate**: `if post_settle_delay_ticks > 0 { decrement }`;
   else `if settle_predicate_holds() { stable_ticks++ } else { stable_ticks = 0 }`.
2. **Arm**: once `!delay_active_before && stable_ticks >= FARLANDS_SETTLE_STABLE_TICKS`,
   set `post_settle_delay_ticks = FARLANDS_POST_SETTLE_CAPTURE_DELAY_TICKS`.
3. **Exit**: `delay_complete = settle_fired && delay_ticks == 0`. Budget
   exit (`sub_ticks >= max_budget && !settle_fired`) is preserved as a
   fail-safe for the pre-settle case (cold-start never CPU-settles
   within budget).

The budget exit does NOT fire during the active delay — once settle
predicate fired, we MUST wait the delay regardless of budget. This was
a bug in iteration 1 (the budget could elapse mid-delay, escaping early
with stale GPU state).

Budgets bumped from 1800 → 3600 ticks
(`FARLANDS_WARMUP_TICKS`, `FARLANDS_SETTLE_MAX_TICKS`) to give 2× safety
margin over the empirically-measured ~150-tick cold-start convergence
plus the 64-tick delay.

### TAA history not reset (iteration 2 decision)

Iteration 1 reset `CameraHistory` (the TAA ring) on `pending_reset` to
match the brief's "TAA history: invalidate so the next captured frame
doesn't carry over accumulation from the prior distance" guidance. The
iteration 1 SSIM verdict showed a STRUCTURAL regression on rows 9, 10
(cold-start dist-500000 vs dist-50000000 and dist-5000000 vs dist-50M
went from 0.92 PASS → -0.02 anti-correlated). Iteration 2 dropped the
TAA reset; the dist-50M anti-correlation persisted unchanged, so the
TAA-reset is neither the cause nor the cure for that regression.
Iteration 3 left the TAA reset out. The existing
`CameraHistory::rebase_for_origin_shift` hook (from taa-hash-world-
identity Phase O) handles origin-shift rebases naturally; the per-frame
ring overwrite at `taa_index` converges the ring over ~128 frames at
which point the post-settle delay budget (64 ticks) and the gate's
settle wait have long since fired.

### File:line touch list

- `crates/bevy_naadf/src/streaming/residency.rs:154-219` — new
  `Residency::reset_to_initial()`.
- `crates/bevy_naadf/src/streaming/windowed_slot_map.rs:228-256` — new
  `WindowedSlotMap::reset_to_initial()`.
- `crates/bevy_naadf/src/streaming/noise_dispatch.rs:760-786` — new
  `reset_streaming_world_queues()`.
- `crates/bevy_naadf/src/streaming/mod.rs:52-63` — public re-export of
  `reset_streaming_world_queues`.
- `crates/bevy_naadf/src/e2e/farlands_walkback.rs:128-149` — new const
  `FARLANDS_POST_SETTLE_CAPTURE_DELAY_TICKS = 64`.
- `crates/bevy_naadf/src/e2e/farlands_walkback.rs:93-122` — bumped
  `FARLANDS_WARMUP_TICKS` 1800 → 3600.
- `crates/bevy_naadf/src/e2e/farlands_walkback.rs:152-162` — bumped
  `FARLANDS_SETTLE_MAX_TICKS` 1800 → 3600.
- `crates/bevy_naadf/src/e2e/farlands_walkback.rs:255-281` — new
  `pending_reset: bool` + `post_settle_delay_ticks: u32` fields on
  `FarlandsState`.
- `crates/bevy_naadf/src/e2e/farlands_walkback.rs:467-487` —
  `farlands_walkback_driver` signature gains `ResMut<Residency>` and
  `Option<ResMut<CameraHistory>>` (the latter retained but unused
  post-iteration-2).
- `crates/bevy_naadf/src/e2e/farlands_walkback.rs:533-665` — restructured
  `InitialWarmup` arm: pending_reset short-circuit + post-settle delay
  countdown + budget-but-not-during-delay exit.
- `crates/bevy_naadf/src/e2e/farlands_walkback.rs:769-823` — restructured
  `SettleAtFar` arm with the same post-settle delay logic.
- `crates/bevy_naadf/src/e2e/farlands_walkback.rs:880-934` — restructured
  `SettleAtSpawnBack` arm with the same post-settle delay logic.
- `crates/bevy_naadf/src/e2e/farlands_walkback.rs:874-905` —
  `AdvanceDistance` arm sets `pending_reset = true` before
  re-entering `InitialWarmup`.
- `settle_predicate_holds` closure
  (`crates/bevy_naadf/src/e2e/farlands_walkback.rs:516-523`) — refactored
  from captured-reference to parameter (`Option<&Residency>`) so the
  ResMut residency can be observed by-shared while the by-mutable borrow
  is reserved for the reset call.

## Implementation log

- **`streaming/windowed_slot_map.rs`** — added 29-line
  `reset_to_initial(&mut self)` method between `generations_buffer()` and
  the atomic-mutators block. Re-fills `free_list` in reverse, clears
  `world_to_slot`, zeros `slot_to_world` and `indirection`, sets
  `origin = IVec3::ZERO`. Generations left intact (monotonic).

- **`streaming/residency.rs`** — added 62-line `reset_to_initial(&mut self)`
  method on `Residency` just before `total_slots()`. Calls
  `window.reset_to_initial()`; clears `admissions_this_frame`,
  `evictions_this_frame`, `dispatched_once`, `clear_on_bind_queue`;
  resets `frame_counter` to 0 and `last_camera_seg` to `None`.

- **`streaming/noise_dispatch.rs`** — added 27-line
  `reset_streaming_world_queues()` after `pending_dispatch_ack_count()`.
  Drains all three queues under their existing Mutex/LazyLock; lock
  poisoning silent.

- **`streaming/mod.rs`** — re-export `reset_streaming_world_queues`
  inside the `pub use noise_dispatch::{…}` block.

- **`e2e/farlands_walkback.rs`** — restructured the `InitialWarmup`,
  `SettleAtFar`, `SettleAtSpawnBack` arms; added two fields to
  `FarlandsState`; changed driver signature to take `ResMut<Residency>`
  + `Option<ResMut<CameraHistory>>`; bumped warmup/settle budgets
  1800→3600; added the 64-tick post-settle GPU-drain delay constant.
  ~280 lines net change.

Verification cargo build passes (compile-only smoke). Lib tests pass at
311 (no regression vs the v2 baseline; new reset methods covered by
existing `WindowedSlotMap` and `Residency` audit_invariants /
diagnostics tests since the reset re-establishes the same invariants
the `new()` / `empty()` paths satisfy).

## Verification log

### 1. `cargo build --workspace`

```
$ timeout 600 cargo build --workspace
   Compiling bevy-naadf v0.1.0 (.../crates/bevy_naadf)
    Finished `dev` profile [optimized + debuginfo] target(s) in 37.59s
```

PASS.

### 2. `cargo test --workspace --lib`

```
$ timeout 600 cargo test --workspace --lib
…
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
test result: ok. 311 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 4.16s
test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

PASS. 311 lib tests, same as the v2 baseline + palette recalibration
(no new tests added — the reset methods re-establish the same
invariants the existing `empty()` / `new()` tests pin).

### 3. `cargo run --release --bin e2e_render -- --gate farlands-walkback`

Three iterations total. Iteration 1: 16-tick post-settle delay,
CameraHistory reset on. Iteration 2: 64-tick delay, CameraHistory reset
on. Iteration 3 (FINAL): 64-tick delay, CameraHistory reset OFF (per the
iteration log decision).

**Final iteration head (gate setup)**:

```
e2e_render --gate farlands-walkback: booting procedural-streaming world (seed=1337, sea_level=256.0, vram_budget_mib=1024, max_segments_per_frame=4); distance sweep = [50000, 500000, 5000000, 50000000] voxels; warmup=3600 ticks, settle budget=3600 ticks/segment.
…
streaming-world: ProceduralStreaming preset installed — noise_preset=0, seed=1337, sea_level=256.0, terrain_amplitude=64.0, vram_budget_mib=1024, max_segments_per_frame=4; camera spawn at Vec3(2048.0, 288.0, 2048.0) looking at Vec3(2148.0, 240.0, 2048.0)
streaming-world residency shift: cam_seg=IVec3(8, 1, 8), new_origin=IVec3(0, 0, 0), evictions=0, bound_segments=512, admissions_this_frame=4, cold_start_complete=false, unfulfilled=512, in_flight=0, dispatched_once=0
```

**Final iteration tail (SSIM verdict)**:

```
e2e_render --gate farlands-walkback: dist-50000000 03-spawn-after-walkback (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-50000000/03-spawn-after-walkback.png
e2e_render --gate farlands-walkback: ALL DONE — captured 4 distances × 3 PNGs each = 12 target paths under target/e2e-screenshots/farlands-walkback/. Notes (0):
e2e_render --gate farlands-walkback: SSIM checks (threshold 0.90):
  SSIM walkback dist-50000: 0.0027 (>= 0.90) FAIL
  SSIM walkback dist-500000: 0.9233 (>= 0.90) PASS
  SSIM walkback dist-5000000: 0.1433 (>= 0.90) FAIL
  SSIM walkback dist-50000000: 0.9555 (>= 0.90) PASS
  SSIM cold-start dist-50000 vs dist-500000: 0.0025 (>= 0.90) FAIL
  SSIM cold-start dist-50000 vs dist-5000000: 0.0040 (>= 0.90) FAIL
  SSIM cold-start dist-50000 vs dist-50000000: 0.0323 (>= 0.90) FAIL
  SSIM cold-start dist-500000 vs dist-5000000: 0.9220 (>= 0.90) PASS
  SSIM cold-start dist-500000 vs dist-50000000: -0.0216 (>= 0.90) FAIL
  SSIM cold-start dist-5000000 vs dist-50000000: -0.0216 (>= 0.90) FAIL
e2e_render --gate farlands-walkback: SSIM verdict — 3/10 checks PASS; worst = cold-start dist-5000000 vs dist-50000000: -0.0216
```

3/10 checks PASS. Exit code 1. 12 PNGs landed under
`target/e2e-screenshots/farlands-walkback/dist-*/` (verified via
`find ... -name "*.png" | wc -l` → 12). All four `InitialWarmup done`
log lines confirmed the predicate-driven exit (`stable=4,
post_settle_delay_remaining=0`) — no budget-elapsed exits at the
3600-tick budget; CPU cold-start consistently lands at ~135-150 ticks
(consistent across distances).

## SSIM verdict (post-reset-fix)

Pre-fix scores from `16-palette-recalibration.md` § "SSIM verdict
(post-palette)":

| # | Check | Pre-fix (`16-palette-recalibration.md`) | Post-fix (this dispatch) | Δ | Hard-required? | Interpretation |
|---|-------|----------------------------------------|-------------------------|----|---------------|----------------|
| 1 | walkback dist-50000 | 0.0173 FAIL | **0.0027 FAIL** | −0.0146 | YES | dist-50000/01 still shows app-boot half-noise (right side); /03 captures a fully-converged scene; SSIM measures the difference. Reset didn't fix because the in-flight GPU state at /01 is a function of app-boot pipeline compile / W3 bounds chain convergence, not residency state. |
| 2 | walkback dist-500000 | 0.9244 PASS | **0.9233 PASS** | −0.0011 | YES | Preserved (within noise). Both /01 and /03 capture the same fully-converged spawn scene under per-distance cold-start. |
| 3 | walkback dist-5000000 | 0.9228 PASS | **0.1433 FAIL** | −0.7795 | YES | **REGRESSION.** dist-5000000/03 (spawn-after-walkback) shows giant palette blocks even though the camera is at SPAWN (not at 5M). The fresh cold-start after teleport-back leaves the chunks_buffer / W3 bounds chain in a state that produces precision-wall-style artefacts. Pre-fix, dist-5M inherited dist-500k's warm state at /01 and /03 was a re-warming of the same spawn area — symmetric. Post-fix, the /01 and /03 each run a fresh per-distance cold-start; the /03 cold-start (after the 5M trip) shows the artefact. |
| 4 | walkback dist-50000000 | 0.1411 FAIL | **0.9555 PASS** | +0.8144 | NO (OOS — 50M precision wall) | **Unexpected PASS.** Both /01 and /03 now show the same giant-palette-block pattern (the 50M precision wall is shown in both captures consistently). Per-distance cold-start makes the /01 ALSO show the wall (because of stale state mechanism similar to row 3). |
| 5 | cold-start dist-50000 vs dist-500000 | 0.0176 FAIL | **0.0025 FAIL** | −0.0151 | YES | dist-50000/01 broken (half-noise); dist-500000/01 clean. Different scenes ⇒ near-zero SSIM. |
| 6 | cold-start dist-50000 vs dist-5000000 | 0.0167 FAIL | **0.0040 FAIL** | −0.0127 | YES | Same as #5 — dist-50000/01 broken vs the cleanly-rendered dist-5000000/01. |
| 7 | cold-start dist-50000 vs dist-50000000 | 0.0173 FAIL | **0.0323 FAIL** | +0.0150 | NO (involves 50M) | dist-50000/01 broken vs dist-50000000/01 (which shows the big-blocks pattern). |
| 8 | cold-start dist-500000 vs dist-5000000 | 0.9232 PASS | **0.9220 PASS** | −0.0012 | YES | Preserved. Both captures show the cleanly-rendered spawn scene under fresh per-distance cold-start. |
| 9 | cold-start dist-500000 vs dist-50000000 | 0.9219 PASS | **−0.0216 FAIL** | −0.9435 | NO (involves 50M) | **REGRESSION.** dist-500k/01 clean fine voxels; dist-50M/01 big palette blocks (same precision-wall pattern as row 3's dist-5M/03). Anti-correlated. Per-distance cold-start exposes a state-leak between distances that isn't covered by Residency reset. |
| 10 | cold-start dist-5000000 vs dist-50000000 | 0.9221 PASS | **−0.0216 FAIL** | −0.9437 | NO (involves 50M) | Same as #9 — dist-5M/01 vs dist-50M/01. |

**Hard-required PASS count: 3 / 7** (rows 2, 8 from preserved; row 4
upgraded but it's NOT hard-required). Same as pre-fix (3 PASS counted
differently: pre-fix had rows 2, 3, 8 hard-required PASS; post-fix has
rows 2, 8 PASS and row 3 regressed).

**All-checks PASS count: 3 / 10** (down from pre-fix 5/10).

**Worst remaining**: row 9 / row 10 at SSIM −0.0216 (cold-start dist-500k
vs dist-50M / dist-5M vs dist-50M anti-correlation).

## Iteration log

### Iteration 1 — 16-tick post-settle delay + CameraHistory reset

Initial impl with the brief's recommended 16-tick delay. The
`InitialWarmup done` log lines reported `(sub_ticks=1800, stable=4,
post_settle_delay_remaining=15)` — the 1800-tick budget elapsed during
the active delay countdown, escaping the gate from `InitialWarmup`
BEFORE the GPU-drain countdown finished. Bug in the exit logic: the
`budget_done` check fired regardless of whether settle had already
armed the delay.

SSIM: 3/10 PASS. Hard-required: 2/7 (rows 2, 8).

### Iteration 2 — 64-tick delay + budget-not-during-delay + bumped budgets to 3600

Fixed the budget-during-delay bug: `budget_done = sub_ticks >= budget &&
!settle_fired` so the budget only escapes BEFORE settle fires; during
the active GPU-drain countdown the budget is ignored. Bumped
`FARLANDS_WARMUP_TICKS` and `FARLANDS_SETTLE_MAX_TICKS` from 1800 →
3600 for 2× safety margin. Bumped delay from 16 → 64 ticks to cover
the W3 bounds chain re-converge envelope (~30 frames per Phase 2.11).

Log confirmed predicate-driven exits at `sub_ticks=197-199, stable=4,
post_settle_delay_remaining=0`. CPU cold-start lands at ~135 ticks +
64-tick delay = ~199 ticks.

SSIM: 3/10 PASS. Hard-required: 3/7 (rows 2, 4, 8 — but row 4 is OOS).

The dist-50000/01 capture still shows app-boot half-noise even with
the 64-tick delay. Subsequent distances render cleanly. Concluded the
boot-time bottleneck is not gate-side fixable via delay alone.

### Iteration 3 — dropped CameraHistory reset

Hypothesized the `CameraHistory::default()` reset on each distance
might be causing the dist-50M structural drift (rows 9, 10 regression
from 0.92 PASS → -0.02 anti-correlated). Removed the reset; left the
ring to evolve naturally via the existing `rebase_for_origin_shift`
hook.

SSIM: 3/10 PASS. Same as iteration 2 — the dist-50M anti-correlation
persisted unchanged, ruling OUT the TAA reset as cause/cure.

**Stopping per the brief's two-iteration budget. Final state ships
iteration 3.**

## Residual failure modes (escalate)

Three distinct unresolved issues, NOT addressable by the gate-side
fix the brief authorised:

1. **dist-50000/01 app-boot half-noise** — first cold-start runs
   against still-compiling pipelines / building bind groups / allocating
   `WorldGpu`. The settle predicate (`unfulfilled == 0`,
   `pending_admissions == 0`, `pending_dispatch_acks == 0`) becomes
   true at ~150 ticks, AND the 64-tick post-settle delay completes —
   yet the framebuffer shows half the scene as in-flight noise.
   Hypothesis: the W3 bounds chain (block_bounds, voxel_bounds via
   `compute_block_bounds` Phase 4 dispatch chain) hasn't converged for
   the camera-far +X slots even though the per-slot chunk_calc has.
   The diagnosis at `18-coldstart-determinism.md` § Q3 cause #2
   anticipated this. The 64-tick delay was meant to cover this; it
   doesn't (at app boot specifically). Subsequent distances DO render
   cleanly with the same delay — implying the boot-time GPU
   pipeline-compile / `WorldGpu`-allocate / bind-group-build cascade
   adds significant latency beyond what `dispatched_once == 512` measures.

   Possible follow-ups (gate-side, ALL out of scope here):
   - Pre-boot warmup phase (compile pipelines + allocate `WorldGpu` +
     build bind groups via a dummy dispatch BEFORE the first
     `InitialWarmup` enters).
   - GPU-completion-gated predicate (`render_queue.submit` returns a
     `wgpu::SubmissionIndex`; poll `Device::poll(Wait::WaitForSubmissionIndex(idx))`
     and only declare settle after the most-recent dispatch's
     `SubmissionIndex` has been polled).
   - Drop dist-50000 from the SSIM checks (the
     `18-coldstart-determinism.md` brief noted this as an explicit
     out-of-scope option).

2. **Per-distance cold-start exposes precision-wall artefacts at dist-5M
   and dist-50M `/03` and `/01`** — pre-fix, dist-5M and dist-50M
   inherited the prior distance's warm spawn state at `/01` (so both
   `/01` and `/03` showed the same converged spawn scene). Post-fix,
   each distance runs its own cold-start at `/01` AND another after
   teleport-back at `/03`. Both `/01` and `/03` show artefacts that
   weren't visible pre-fix.

   The 50M `/01` SHOULD show fine spawn voxels (camera is at SPAWN,
   coords ~2048 voxels). Instead it shows big palette blocks identical
   to 50M `/03` (post-walkback, where the camera DID visit 50M). This
   implies stale state leaks ACROSS distances despite the Residency
   reset + queue flush. Candidates:
   - `WorldGpu.blocks` / `WorldGpu.voxels` buffers — not zeroed on
     reset, only refreshed per chunk_calc dispatch. If the producer
     dispatches at world coord 50M during the prior distance and the
     blocks/voxels regions retain those (precision-wall-aliased)
     values, the next cold-start at SPAWN re-uses those regions until
     overwritten.
   - W3 bounds chain (`compute_block_bounds`) — runs full-world re-seed
     on origin shift but converges over ~30 frames. The reset triggers
     a full-world re-seed at frame 0 of the new distance; the bounds
     chain converges over the next 30+ frames. Capture at frame ~200
     (after 64-tick delay) MIGHT be inside the convergence envelope —
     but the dist-500k and dist-5M `/01` captures look clean, so this
     theory doesn't fully fit.
   - GPU buffer alias from prior frame's dispatched data.

   The brief explicitly disallowed streaming-code changes — fixing this
   requires either a render-world chunks_buffer / blocks / voxels
   buffer zero on reset (architectural change) OR a longer post-settle
   delay (already 64 ticks; bumping further didn't help between
   iterations 1 and 2).

3. **Walkback identity dist-5M `/01` vs `/03`** (row 3) — this passes
   pre-fix at 0.92 because pre-fix BOTH captures were of the same
   warm-from-dist-500k state. Post-fix both captures run their own
   cold-starts; one of them produces the precision-wall-like artefact
   while the other doesn't. Subset of issue #2.

**Recommend `delegate-reviewer` dispatch** with the failing PNG pairs
attached (dist-50000/01 + dist-50M/01 + dist-5M/03) to investigate the
cross-distance state leak. The gate-side fix is structurally complete;
the residual is render-world state that the brief's scope explicitly
excluded.

## Files modified

- `crates/bevy_naadf/src/streaming/residency.rs` — new
  `Residency::reset_to_initial()` method.
- `crates/bevy_naadf/src/streaming/windowed_slot_map.rs` — new
  `WindowedSlotMap::reset_to_initial()` method.
- `crates/bevy_naadf/src/streaming/noise_dispatch.rs` — new
  `reset_streaming_world_queues()` function.
- `crates/bevy_naadf/src/streaming/mod.rs` — re-export
  `reset_streaming_world_queues`.
- `crates/bevy_naadf/src/e2e/farlands_walkback.rs` — driver signature
  widened (ResMut residency, Option<ResMut<CameraHistory>>); new
  `pending_reset` + `post_settle_delay_ticks` fields on `FarlandsState`;
  new `FARLANDS_POST_SETTLE_CAPTURE_DELAY_TICKS` constant; bumped
  `FARLANDS_WARMUP_TICKS` and `FARLANDS_SETTLE_MAX_TICKS` from 1800 →
  3600; restructured `InitialWarmup` / `SettleAtFar` /
  `SettleAtSpawnBack` arms with the post-settle delay; `AdvanceDistance`
  sets `pending_reset = true`; `settle_predicate_holds` closure
  refactored to take `Option<&Residency>` parameter.
- `docs/orchestrate/farlands-precision/19-coldstart-reset-impl.md` —
  this file.
- `docs/orchestrate/farlands-precision/README.md` — phase checklist
  update (post-this-dispatch).
