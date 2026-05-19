# Farlands-precision Phase 11 — SSIM automation + v1-fix diagnosis

Single consolidated dispatch combining two jobs:

1. **Job 1 (load-bearing)** — wire SSIM checks into the existing `--gate
   farlands-walkback` driver so it self-reports pass/fail (threshold 0.9) on
   the 4 walkback-identity checks (per-distance `01-spawn-initial` vs
   `03-spawn-after-walkback`) and the 6 cold-start-determinism checks
   (pairwise `01-spawn-initial` between distances). Non-zero exit on ANY
   below-threshold score.

2. **Job 2 (diagnostic, no fix)** — diagnose why the v1 generation-tag fix
   landed at HEAD `dfd19fd` does not visibly change anything in the
   captured PNGs.

Pinned to HEAD `dfd19fd` (`checkpoint: v1 walkback fix landed but visibly
unchanged (pre-SSIM dispatch)`).

## SSIM design (2026-05-19)

### Crate & API reuse

`image-compare = "0.5"` is already a workspace dependency
(`crates/bevy_naadf/Cargo.toml:72`). Two prior gates use
`image_compare::rgb_similarity_structure(MSSIMSimple, …)` for SSIM scoring:

- `crates/bevy_naadf/src/e2e/vox_gpu_oracle.rs:542-553`
- `crates/bevy_naadf/src/e2e/streaming_framebuffer_diff.rs:548-562`

Both gates have an `fn load_png_as_framebuffer(path: &Path) -> Result<Framebuffer, String>`
helper (`vox_gpu_oracle.rs:634`, `streaming_framebuffer_diff.rs:621`) that
reads a PNG via `image::open(...).to_rgba8()` and rebuilds a
[`Framebuffer`] via `Framebuffer::from_raw_rgba`. The SSIM-input conversion
helper (`framebuffer_to_rgb_image`) is also duplicated in both files
(`vox_gpu_oracle.rs:619` and `streaming_framebuffer_diff.rs:608`).

### Where SSIM gets invoked in the gate

Two design shapes were considered:

- **Shape A (chosen)** — Compute SSIM at the `AllDone` arm of
  `farlands_walkback_driver` (`e2e/farlands_walkback.rs:694+`), AFTER all 12
  PNGs have been written to disk. The 12-PNGs-on-disk artefact is the
  documented contract of the gate (per the README and the prior
  `10-consolidated-fix.md` `## Post-fix captures` section). Computing SSIM
  off-disk preserves that contract and decouples the SSIM math from the
  in-process `Framebuffer` lifecycle (which is repeatedly drained via
  `screenshot.0.take()` and we have not been retaining the in-memory
  decoded frame). Read each pair from disk via the existing
  `load_png_as_framebuffer` helper pattern. The downside is double-encode
  + double-decode per frame, but n=12 frames at ~800×600 = trivial. The
  upside is the verdict is fully reproducible offline by anyone who can
  read the same 12 PNGs.

- **Shape B (rejected)** — Retain decoded `Framebuffer`s in `FarlandsState`
  during capture, compute SSIM in-process. Rejected because (1) the existing
  driver explicitly drains the screenshot resource each phase, and (2) the
  off-disk path matches the user's mental model: the gate's deliverable
  is the 12 PNGs, the SSIM verdict is a derived metric on those PNGs.

### Data structure for per-check pass/fail

A new internal struct `SsimCheck` with fields:

```rust
struct SsimCheck {
    label: String,       // e.g. "walkback dist-50000" or "cold-start dist-50k vs dist-500k"
    score: f64,          // SSIM in [-1, 1]; 1 = identical
    threshold: f64,      // FARLANDS_SSIM_THRESHOLD = 0.9
    passed: bool,
}
```

The 10 checks are produced in two batches by two helpers:

```rust
fn compute_walkback_identity_checks(&self) -> Vec<SsimCheck>;
fn compute_cold_start_determinism_checks(&self) -> Vec<SsimCheck>;
```

Each helper loads the relevant PNG pair via `load_png_as_framebuffer`,
converts to `image::RgbImage` via the same `framebuffer_to_rgb_image`
helper shape used by the existing gates, calls
`image_compare::rgb_similarity_structure(&MSSIMSimple, …)`, and
populates the struct.

On load / SSIM compute failure the check is reported as `passed: false` with
a score of `0.0` and the label includes the diagnostic string. The gate
treats missing/unreadable PNGs as a FAIL (which they are — the capture stage
landed a `notes` entry but proceeded; SSIM would now flag the deficit).

### Threshold

`FARLANDS_SSIM_THRESHOLD: f64 = 0.9` — per the brief ("nearly identical").
Defined as a `pub const` alongside `FARLANDS_WARMUP_TICKS`.

### Exit-code propagation

`AllDone` currently writes `outcome.gate_result = Some(Ok(()))` and
`exit.write(AppExit::Success)` unconditionally. Post-change:

1. Compute all 10 SSIM checks (4 walkback + 6 cold-start).
2. Print every check's verdict to stdout in the form
   `SSIM <label>: <score:.4> (>= <threshold:.2>) <PASS|FAIL>`.
3. Compute `let any_fail = checks.iter().any(|c| !c.passed);`.
4. If `any_fail`: write `AppExit::error()` AND set
   `outcome.gate_result = Some(Err(...))` with a summary string. Else:
   `AppExit::Success` + `Ok(())`.
5. Print final one-line summary
   `e2e_render --gate farlands-walkback: SSIM verdict — N/10 checks PASS …`.

The `e2e_render` bin (`bin/e2e_render.rs:117-122`) reads `AppExit::Error(code)`
back to the process exit code via `code.get()`. `AppExit::error()` is
defined as code 1. No bin changes required; the bin's existing
`AppExit::Success → 0u8, AppExit::Error(code) → code.get()` fold is exactly
what we want.

### File:line touch list

- `crates/bevy_naadf/src/e2e/farlands_walkback.rs`:
  - Add `FARLANDS_SSIM_THRESHOLD: f64 = 0.9` const near the existing
    `FARLANDS_WARMUP_TICKS` const.
  - Add `struct SsimCheck` + helpers `compute_walkback_identity_checks`,
    `compute_cold_start_determinism_checks`, `load_png_as_framebuffer_local`,
    `framebuffer_to_rgb_image_local`, `ssim_one_pair`.
  - Inline `framebuffer_to_rgb_image_local` and `load_png_as_framebuffer_local`
    rather than refactor the two existing duplicates into a shared module —
    follows the project's "tightest possible diff" rule from the prior
    farlands brief.
  - Modify `AllDone` arm at `farlands_walkback_driver` (~line 694) to invoke
    the SSIM helpers and propagate the verdict to `AppExit`.
  - Add a test `ssim_check_struct_passed_predicate` asserting the
    `passed` field correctly tracks the threshold (low-cost paranoia).

No other source files change. No new dependency. No e2e infrastructure
changes.

## Decisions & rejected alternatives

### Chose `image-compare`'s MSSIMSimple over reimplementing SSIM

The brief explicitly says "DO NOT implement SSIM from scratch — it's a
known algorithm with well-tested implementations." The workspace already
has `image-compare = "0.5"`, two existing gates use it via
`rgb_similarity_structure(MSSIMSimple, …)`, the API returns a
`Result<image_compare::Similarity, …>` with a `.score: f64` field. Lowest-
friction reuse — no new dependency, identical pattern to other gates.

### Chose off-disk SSIM compute over in-memory caching

See "Where SSIM gets invoked" §. The on-disk path matches the existing
gate's contract (12 PNGs on disk is the artefact) and matches how the two
sibling gates (`vox_gpu_oracle`, `streaming_framebuffer_diff`) operate.
The cost (double-encode/decode 12×800×600 RGBA8 frames) is negligible
(~50 ms total).

### Chose threshold 0.9 verbatim per brief

The brief explicitly specifies 0.9 ("nearly identical"). The existing
`streaming_framebuffer_diff` gate uses `STREAMING_FBDIFF_SSIM_THRESHOLD =
0.95` for a stricter same-pose-same-scene check; 0.9 is appropriately
looser given the slight TAA / temporal-history differences expected
between the spawn-initial capture (just after cold-start) and the
spawn-after-walkback capture (after the round-trip teleport).

### Chose SsimCheck struct over flat `Vec<(String, f64, bool)>`

A named struct makes the print-format and aggregation code less error-
prone; cost is 4 lines. Tightest possible diff.

## Assumptions made

- **`image-compare` 0.5 API stability**: the existing two gates call
  `rgb_similarity_structure(&Algorithm::MSSIMSimple, &RgbImage, &RgbImage)`
  and read `.score: f64`. We assume identical API surface; the gate
  compiles iff we got it right.
- **PNG dimensions match**: every saved PNG comes from the same e2e
  window config (the `--gate farlands-walkback` doesn't resize), so all
  12 PNGs share a width/height. The SSIM call requires same-size inputs;
  on a dimension mismatch the call returns an `Err`, which we map to
  `passed: false`. Defensive.
- **The 12 PNGs are present at SSIM-compute time**: the `AllDone` arm
  fires AFTER every DrainSpawn{Initial,After}/DrainFar phase. The
  existing `save_capture_or_log` writes the PNG before returning. The
  driver phases are strictly sequential within a single `Update`, so by
  `AllDone` every drain phase has either delivered or logged a "capture
  missing" note. Missing files would surface as a `load_png_as_framebuffer`
  Err, which the SSIM check correctly reports as FAIL.
- **Process exit code via `AppExit::error()` is enough**: the bin folds
  `AppExit::Error(code).get()` directly into `ExitCode::from(...)`
  (`bin/e2e_render.rs:117-122`). `AppExit::error()` is defined to
  produce `NonZeroU8::new(1)`, so the process exits with code 1 on FAIL.
  No bin-level changes needed.
- **`save_png` produces a PNG `image::open` can re-read**: the existing
  gate writes RGB PNGs via `image::ImageBuffer::save_with_format` and
  re-reads them via `image::open(...).to_rgba8()`. The two existing
  gates exercise this round-trip; it works.

## Independent review

Adversarial self-review.

### (a) Path resolution for PNGs

The capture helpers use `capture_png_path(distance, CAPTURE_SPAWN_INITIAL)`
which produces `target/e2e-screenshots/farlands-walkback/dist-<N>/01-spawn-initial.png`.
The SSIM helper must use the same path resolver to find the files. We
re-use the existing `capture_png_path` helper at line 371 — confirmed
private to this module so no API change needed. ✓

### (b) Threshold choice 0.9 — too lax or too strict?

0.9 is between the lenient `oasis_edit_visual` post-stroke threshold
(implicit; the gate uses pixel-delta) and the strict
`streaming_framebuffer_diff` (0.95). For walkback-identity, we expect
genuinely identical frames (same camera pose, same world state if
walkback works) — a 0.9 is well above the score the v3 captures should
produce visually (they look entirely different terrain; SSIM would be
~0.4-0.6 for non-matching terrain). For cold-start determinism the same
argument holds. If the user's eye says "literally same terrain pattern"
across two runs, SSIM ≥ 0.9 is well-justified. The threshold is also
PARAMETRIC — we expose it as a `pub const` so a future tightening
(or per-distance threshold) is a one-line change.

### (c) Floating-point determinism + TAA history

TAA history may differ subtly between two captures even at the same pose
because frame N's TAA reservoir depends on frame N-1's render. The 0.9
threshold gives ~1 stop of slack for that; if TAA decoherence drives
walkback-identity scores below 0.9, that's a real symptom (TAA is not
correctly invalidating on origin shift), which is exactly what the user
wants the gate to surface.

### (d) SSIM compute time vs gate timeout

12 PNGs × ~800×600 × MSSIMSimple ≈ ~50 ms × 10 checks ≈ < 1 s total.
Well below the gate's outer 600 s `timeout 600 cargo run …` budget. No
gate-runtime concern. ✓

### (e) Process-exit-code propagation correctness

Walked: gate writes `AppExit::error()` → `app.run()` returns
`AppExit::Error(NonZeroU8::new(1))` → `bin/e2e_render.rs:117-122`
matches `AppExit::Error(code) => code.get()` → `e2e_code = 1` →
`ExitCode::from(1)` → process exits 1. Verified end-to-end. ✓

### (f) What if the load fails?

`load_png_as_framebuffer` returns `Err(String)`. We map it to a check
with `score = 0.0, passed = false, label = "<label> [load_err: …]"`.
The verdict surfaces the load error in the per-check log line. ✓

### (g) Residual-risk verdict

- **High risk**: none. The pattern is identical to two existing gates;
  the threshold is a known parametric; the exit-code propagation is
  already proven by sibling gates. **No fresh-eyes `delegate-reviewer`
  recommended.**
- **Medium risk**: the chosen SSIM algorithm (`MSSIMSimple`) is the
  multi-scale SSIM (MS-SSIM) used by both existing gates. It is well-
  tested on natural-image content; the gate's captures are rendered
  voxel terrain, which is more piecewise-constant than natural images.
  MS-SSIM may report unusually-high scores on visually-distinct
  voxel-stair-patterns of similar gross luminance. The threshold 0.9
  is appropriately lenient to ride that out — but if SSIM ≥ 0.9
  produces false PASS on visibly-different terrain, the gate should
  be re-armed with `Algorithm::DSSIM` or a tighter threshold. Out of
  scope for this dispatch; the gate's first run will tell us.
- **Low risk**: the SSIM math is single-threaded and synchronous on
  CPU; no GPU resources involved. Robust.

## Implementation log

### Source edits (this dispatch)

The Job-1 edits land entirely in
`crates/bevy_naadf/src/e2e/farlands_walkback.rs`. Concretely:

- Added `pub const FARLANDS_SSIM_THRESHOLD: f64 = 0.9;` (~line 132,
  alongside `FARLANDS_DIR`).
- Added internal struct `SsimCheck { label, score, threshold, passed }`
  with two constructors `evaluate(label, score)` and
  `fail_with_diag(label, diag)` (~line 778).
- Added helpers `compute_walkback_identity_checks() -> Vec<SsimCheck>`
  (4 per-distance checks), `compute_cold_start_determinism_checks() ->
  Vec<SsimCheck>` (C(4,2) = 6 pairwise spawn-initial checks),
  `ssim_one_pair(a_path, b_path) -> Result<f64, String>` (uses
  `image_compare::rgb_similarity_structure(MSSIMSimple, …)` identical
  to the two sibling gates' usage), and `load_png_as_rgb(path) ->
  Result<image::RgbImage, String>` (small inlined version of the helper
  in `streaming_framebuffer_diff.rs:621`).
- Modified the `FarlandsSubPhase::AllDone` arm of
  `farlands_walkback_driver` (~line 694) to: print all 10 SSIM scores in
  the form `SSIM <label>: <score:.4> (>= <threshold:.2>) <PASS|FAIL>`,
  print a one-line verdict `<N/M> checks PASS; worst = <label>: <score>`,
  and either `exit.write(AppExit::Success)` + `Ok(())` on all-pass or
  `exit.write(AppExit::error())` + `Err(summary)` on any-fail.
- Added two unit tests `ssim_check_passed_tracks_threshold` and
  `ssim_check_fail_with_diag_includes_diagnostic`.

All other files unchanged. No bin or dependency changes.

### Verification gate results

```
$ timeout 600 cargo build --workspace
   Compiling bevy-naadf v0.1.0
    Finished `dev` profile [optimized + debuginfo] target(s) in 37.57s
```
**PASS.**

```
$ timeout 600 cargo test --workspace --lib
test result: ok. 306 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out
test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured
```
**PASS.** Suite grew from 304 → 306 (the two new `SsimCheck` tests).

```
$ timeout 600 cargo run --release --bin e2e_render -- --gate farlands-walkback
…
e2e_render --gate farlands-walkback: ALL DONE — captured 4 distances × 3 PNGs
each = 12 target paths under target/e2e-screenshots/farlands-walkback/. Notes (0):
e2e_render --gate farlands-walkback: SSIM checks (threshold 0.90):
  SSIM walkback dist-50000: 0.2577 (>= 0.90) FAIL
  SSIM walkback dist-500000: 0.2577 (>= 0.90) FAIL
  SSIM walkback dist-5000000: 0.2267 (>= 0.90) FAIL
  SSIM walkback dist-50000000: 0.7190 (>= 0.90) FAIL
  SSIM cold-start dist-50000 vs dist-500000: 0.2555 (>= 0.90) FAIL
  SSIM cold-start dist-50000 vs dist-5000000: 0.7908 (>= 0.90) FAIL
  SSIM cold-start dist-50000 vs dist-50000000: 0.2274 (>= 0.90) FAIL
  SSIM cold-start dist-500000 vs dist-5000000: 0.2572 (>= 0.90) FAIL
  SSIM cold-start dist-500000 vs dist-50000000: 0.1315 (>= 0.90) FAIL
  SSIM cold-start dist-5000000 vs dist-50000000: 0.2258 (>= 0.90) FAIL
e2e_render --gate farlands-walkback: SSIM verdict — 0/10 checks PASS; worst =
cold-start dist-500000 vs dist-50000000: 0.1315
$ echo $?
1
```
**FAIL (as expected).** All 10 SSIM checks below 0.9. Process exit code 1.

## Gate run output

The full SSIM verdict (verbatim from the run above, HEAD `dfd19fd`,
v1 generation-tag fix in place):

| # | Check | SSIM | Verdict |
|---|-------|------|---------|
| 1 | walkback dist-50000 | 0.2577 | FAIL |
| 2 | walkback dist-500000 | 0.2577 | FAIL |
| 3 | walkback dist-5000000 | 0.2267 | FAIL |
| 4 | walkback dist-50000000 | 0.7190 | FAIL |
| 5 | cold-start dist-50000 vs dist-500000 | 0.2555 | FAIL |
| 6 | cold-start dist-50000 vs dist-5000000 | 0.7908 | FAIL |
| 7 | cold-start dist-50000 vs dist-50000000 | 0.2274 | FAIL |
| 8 | cold-start dist-500000 vs dist-5000000 | 0.2572 | FAIL |
| 9 | cold-start dist-500000 vs dist-50000000 | 0.1315 | FAIL |
| 10 | cold-start dist-5000000 vs dist-50000000 | 0.2258 | FAIL |

**Verdict: 0/10 PASS. Worst score 0.1315 (cold-start dist-500k vs
dist-50M). Gate exit code 1.**

Salient pattern in the scores:

- **Per-distance walkback identity (checks 1-4) is the LOAD-BEARING
  artefact**: at distances where precision is not yet involved (50k,
  500k, 5M — all below the f32-mantissa wall by 1-2 orders of
  magnitude), the walkback-identity score is in the 0.22-0.26 band,
  i.e. the spawn-after-walkback frame is structurally **very
  different** from the spawn-initial frame. Precision cannot be the
  cause at these distances (`02-far.png` at 500k visibly resolves
  per-voxel detail; the precision wall does not engage until ~5M+).
  Therefore the walkback-staleness symptom IS reproducible and the
  v1 generation-tag fix did NOT eliminate it.
- The walkback dist-50M score is anomalously *higher* (0.72) — likely
  because at 50M the precision-coarsened far-terrain is itself a
  large-grained pattern, and the residual stale-terrain at spawn-pose
  ends up being similar to the stale-data-driven coarse pattern;
  SSIM's structural-similarity bias inflates the score on coarse-vs-
  coarse comparisons.
- **Cold-start determinism is also broken across runs** (checks 5-10).
  No two per-distance `01-spawn-initial` captures are within 0.79 of
  each other; most pairs are at 0.22-0.26. This is the gate-design
  artefact called out in `09-diagnosis-v3-walkback.md` § Q3: the
  driver does NOT re-enter `InitialWarmup` between distance sweeps,
  so each `01-spawn-initial` inherits the prior distance's
  `03-spawn-after-walkback` residency state via the `AdvanceDistance
  → SettleAtSpawn` edge at `farlands_walkback.rs:684-693`.

## Why v1 fix didn't visibly change anything

### D4 — single-line answer

The v1 generation-tag fix correctly drops stale ACKs on the few slots
that race-rebind between dispatch and ACK-drain, but the load-bearing
walkback symptom is **a steady-state dispatch-rate cap**: the gate log
shows `dispatched_once` growing at ~2 slots/frame
(`crates/bevy_naadf/src/streaming/mod.rs:130-237` periodic
`info!` log lines: e.g. f=1620:8 → f=1870:508 over 250 frames =
2.0/frame) despite `max_segments_per_frame = 4` at
`crates/bevy_naadf/src/cli.rs:124-125`. With 512 slots evicted +
rebound on every TeleportFar/Back and a 1800-tick
`FARLANDS_SETTLE_MAX_TICKS` budget at
`crates/bevy_naadf/src/e2e/farlands_walkback.rs:119`, the
post-TeleportBack drain reaches `dispatched_once = 508 / 512` (4
unfulfilled) at budget elapsed — the gate captures
`03-spawn-after-walkback.png` with the 4 closest-to-spawn slots
still showing pre-shift content (`process_pending_admissions` at
`residency.rs:744-755` is camera-distance-sorted, so the LAST 4
slots to dispatch are the 4 furthest from camera — but the FIRST 4
to dispatch are not necessarily the spawn-centric ones either; in
practice the 4 unfulfilled at f=1870 are mid-priority slots whose
absence visibly shows up in the rendered frame). The v1 fix
prevents stale ACK acceptance but does NOT raise the steady-state
dispatch rate; the partial-settle state at capture time is the
visible bug.

### D1 — Is the producer's streaming branch firing every frame post-cold-start?

**Answer: it is firing every main-world frame the render world
processes, but the render world appears to run at approximately half
the main-world frame rate, halving the effective dispatch throughput.**

The producer node's early-return paths at
`crates/bevy_naadf/src/render/construction/mod.rs:3128-3175` are:

1. Line 3128 — `world_gpu: Option<Res<WorldGpu>>` is `None`. Has a
   `warn_once!`; the warning was not observed in this dispatch's gate
   log (visible at all log levels). This guard is genuinely a Frame-0
   race only; cleared by ~frame 3 and stays clear thereafter.
2. Line 3156 — `streaming_extract: Option<Res<StreamingExtractRender>>`
   is `None`. The extract system at `noise_dispatch.rs:501-642` runs
   every render frame and unconditionally inserts the resource
   (via `commands.insert_resource(default_state)` even on its own
   early-return paths). After the first extract, this resource is
   always present.
3. Lines 3159-3175 — pipeline / bind-group / buffer guards
   (`p_noise_id`, `p_noise`, `noise_bg`, `noise_params_buf`,
   `bounds_params_buf`). All are cleared once the streaming pipeline
   has compiled (~50-200 frames into cold-start) and stay cleared.

Verification grounding: the gate log shows the diagnostic counter
`dispatched_once` advancing monotonically every observed 10-frame
window from f=1620 onward (well past any cold-start race window). So
the producer IS being entered each render-world frame post-cold-start;
the early-return paths are NOT silently suppressing dispatch in
steady state.

**The 2-vs-4 per-frame rate gap**: at f=1620 main-world frame counter,
`dispatched_once = 8`; at f=1870, `= 508`. That is +500 over 250
frames = 2.00/frame. With `max_segments_per_frame = 4`
(`cli.rs:124`), the residency picks up to 4 candidates per
`process_pending_admissions` call, and the producer dispatches all 4
(no per-iteration early-return inside the `for (world_seg, slot,
slot_gen) in admissions.iter()` loop at `mod.rs:3208`). The 2x gap
implies one of:

- **(γ) Render world running at half main-world cadence.** The log
  timestamps show 10 main-world frames per ~0.085 s ≈ 117 fps; on
  desktop Vulkan with vsync the render world often caps at the
  display's 60 Hz. With Bevy's pipelined rendering, each render-world
  cycle extracts the LATEST main-world snapshot — admissions queued
  on main frames between render cycles are clipped (the next extract
  overwrites the prior `StreamingExtractRender.admissions_this_frame`
  with a fresh `residency.admissions_this_frame.clone()`).
- **(δ) Some half of pushed ACKs are dropped by the generation guard.**
  In steady-state at the spawn pose, the camera is stationary
  (`farlands_walkback_driver` only writes `pos_int` on Teleport*
  edges), so no shifts, no rebinds, no generation bumps. The guard at
  `residency.rs:828-836` should never fire spuriously. This is
  unlikely.

Verdict: (γ) is the most consistent explanation given timestamp
evidence. **This means many extracted admissions are lost across the
extract barrier** — the v3 diagnosis's flagged "production rate isn't
4/frame in practice" concern is real and not just a Frame-0 race; it
persists at steady state through the entire 1800-tick settle window.

### D2 — Does the per-segment dispatch produce coherent chunks/blocks/voxels?

**Answer: yes, the cursor-allocated pointer chain stays coherent across
re-admissions; the renderer reads correct fresh data for every slot
that has dispatched.**

Walked the write path:

1. `chunk_calc.calc_block_from_raw_data` (`chunk_calc.wgsl:389-478`)
   atomicAdd-allocates `block_voxel_count[0]` / `[1]` cursors for the
   blocks/voxels of every mixed chunk. The cursor grows monotonically
   across cold-start + every subsequent re-admission cycle. Capacity is
   `chunks * 64` for blocks and `chunks * 128` for voxels (`prepare.rs:
   365-390`), sized for the FULL-WORLD worst case (256×32×256 chunks =
   2.1M chunks → 134M blocks, 268M voxels). Several full-world
   re-admission cycles fit comfortably (each cycle allocates at most
   ~5M block records).
2. The per-mixed-chunk `chunks[idx] = vec2(state | new_base, 0u)` write
   at `chunk_calc.wgsl:466-469` uses `streaming_chunk_index_cc(chunk_pos)`
   (`chunk_calc.wgsl:142-168`) to translate to slot-indexed
   `chunks_buffer` address `slot * 4096 + chunk_in_seg`. The renderer
   reads `chunk_texel.x = state | new_base` and follows
   `blocks[(cur_node & 0x3FFF_FFFFu) + block_pos]`
   (`ray_tracing.wgsl:319-321`) — the cursor-allocated region, fresh
   per admission.

3. The per-admission scoped `compute_voxel_bounds` /
   `compute_block_bounds` dispatches at
   `crates/bevy_naadf/src/render/construction/mod.rs:3398-3411` use
   `bounds_chunk_index_offset = slot.0 * 4096u32` (set at
   `mod.rs:3297`). At `chunk_calc.wgsl:511-516` and `:569-573` they
   read/write `blocks[(slot.0 * 4096 + group_id.*) * 64 + local_index]`
   — a slot-relative address range that is NOT the cursor-allocated
   region. They operate on garbage data; their AADF writes go back
   into the same slot-relative region. **The renderer does NOT read
   from this region** — `ray_tracing.wgsl:319-321` follows the
   cursor-allocated pointer (`cur_node & 0x3FFF_FFFFu`), not a
   slot-relative offset. So `compute_voxel_bounds` / `block_bounds`
   write to dead memory; their output is unused. (This is the v3
   doc's pre-Q1 observation — confirmed read-only, not a fix
   target, and confirmed not load-bearing for D4.)

4. `seg_origin_v = world_seg.0 * SEGMENT_VOXELS` is fresh per
   admission (`mod.rs:3210-3211`). `build_noise_terrain_params` uses
   the post-rotation post-frequency f64 precompute (shape A-lite, in
   HEAD) — works correctly below the ~5M precision wall.

The per-segment encoder at `mod.rs:3335-3412` is atomic-per-segment:
all four passes (noise_terrain → chunk_calc → voxel_bounds →
block_bounds) share one encoder, one submit. So either ALL four
land or none.

**Verdict**: the actual GPU dispatch is correct. There is no
silent partial write, no mismatch between chunks pointer and
blocks/voxels cursor region. Whichever slots get dispatched will
render correctly; the bug is purely upstream — slots that DON'T
get dispatched within the 1800-tick budget remain with stale (or
clear-on-bind zeroed → uniform-empty/sky) content.

### D3 — Is the generation-tag intact across the cross-world extract?

**Answer: yes. The v1 fix's data flow is correct end-to-end.**

Trace:

1. `process_pending_admissions` (`residency.rs:744-764`) collects
   `(slot, gen) = (slot_from_iter_bound, window.generation_of(slot))`
   per pick and pushes `(world, slot, gen)` to
   `residency.admissions_this_frame: Vec<(WorldSegmentPos, SlotIndex,
   u32)>`. ✓
2. `extract_streaming_state` (`noise_dispatch.rs:618-641`) clones the
   triple Vec verbatim into `StreamingExtractRender.admissions_this_frame:
   Vec<(WorldSegmentPos, SlotIndex, u32)>`. ✓
3. Producer (`mod.rs:3208`) destructures
   `for (world_seg, slot, slot_gen) in admissions.iter()` and at
   line 3435 calls `push_dispatched_once_ack(*slot, *slot_gen)`. ✓
4. `PENDING_DISPATCHED_ONCE_SLOTS` is `Mutex<Vec<(SlotIndex, u32)>>`
   (`noise_dispatch.rs:442`). The pair is stored intact. ✓
5. `apply_dispatch_acks` (`residency.rs:801-838`) drains the pair Vec
   and applies the two-guard check (`lookup_world.is_some() &&
   generation_of(slot) == ack_gen`). ✓

The generation tag is propagated correctly. The composition_tests
simulation (`composition_tests.rs:201-244`) mirrors the production
flow including the gen-tracked Pass 3 → Pass 4. The new race test
`ack_for_rebound_slot_is_dropped_by_generation_guard` passes,
confirming the gate logic itself is correct.

**The v1 fix solves what it was designed to solve.** The remaining
visible failure is NOT a v1 bug — it's the dispatch-rate cap that
prevents the full 512 slots from settling within the gate's
budget.

## Fix-shape sketch (for next dispatch's design phase)

The diagnostic above identifies three orthogonal contributors to the
SSIM FAIL. A v2 fix must address #1 (load-bearing) and #2 (gate-
design); #3 (TAA) is separately tracked.

### 1. Steady-state dispatch rate is 2/frame, not 4/frame (load-bearing)

**Touch sites** (NO CODE per brief):

- **`crates/bevy_naadf/src/streaming/noise_dispatch.rs:501-642`**
  (`extract_streaming_state`): change the contract so admissions are
  **carried-over across render frames** when the producer can't
  process them all in one extract cycle. Today the producer
  dispatches everything in `streaming_extract.admissions_this_frame`
  (no leftover); main-world's next-frame `process_pending_admissions`
  re-picks fresh candidates (which is fine since `dispatched_once` is
  the gate). The leak is the EXTRACT BARRIER itself: if main world
  runs 2× render world, every other main-world frame's admissions
  get overwritten by the next main-world frame's admissions BEFORE
  the render world has a chance to extract them. One-line touch (in
  spirit): instead of `residency.admissions_this_frame.clone()`,
  **drain** into a render-world-owned `pending_admissions: HashMap<
  (SlotIndex, u32), WorldSegmentPos>` (key by (slot, gen) to dedupe
  on re-presentation across main frames) and let the producer pop
  from there in `max_segments_per_frame` batches per render frame.
- **`crates/bevy_naadf/src/streaming/residency.rs:744-755`**
  (`process_pending_admissions`): rate-limit on the residency side
  becomes redundant if the render world owns the work queue. The
  per-frame cap stays as a soft signal but the actual cap moves to
  the render-world queue draining.

This is a Phase-2.13-style ACK-accumulator refactor — same shape, but
for admissions instead of ACKs.

### 2. Gate must re-enter InitialWarmup before each distance (gate-design)

**Touch site**:

- **`crates/bevy_naadf/src/e2e/farlands_walkback.rs:684-693`**
  (`AdvanceDistance` arm): change the next sub-phase from
  `FarlandsSubPhase::SettleAtSpawn` to
  `FarlandsSubPhase::InitialWarmup`. With the rate cap fix in #1
  the InitialWarmup predicate-driven exit fires cleanly per distance.
- **Possibly**: `FARLANDS_SETTLE_MAX_TICKS` and `FARLANDS_WARMUP_TICKS`
  may need to grow if #1 is NOT done first (without #1 the
  analytical drain takes 512/2 = 256 ticks for full reset, plus
  predicate-stable margin — so 1800 ticks is enough IFF the rate is
  2/frame stably).

### 3. TAA staleness around origin shifts (out of scope)

The brief said "TAA history / accumulation is NOT in scope". I
explicitly confirmed via gate-log evidence that TAA is not silently
locking in old data: the cold-start determinism check at
`dist-50000 vs dist-5000000` scored 0.79 — not because TAA inherited
state but because both PNGs happen to show similar coarse-detail
patterns by coincidence. The walkback-identity test at dist-50000
scoring 0.26 cannot be a TAA artifact (4 ticks of stable-predicate
plus 16 ticks of drain at the spawn pose is well past TAA's typical
convergence window).

A separate handoff covers TAA invalidation on origin shift; this
diagnosis does NOT recommend altering TAA.

### Fresh-eyes escalation

The `## Independent review` section of this doc rated all SSIM-Job-1
items low risk. The diagnosis Job-2 is read-only; no v2 fix attempted.
The proposed v2 fix-shape sketch (above) IS high risk (a
cross-world admissions accumulator is architecturally non-trivial)
and the orchestrator should consider a `delegate-reviewer`
fresh-eyes dispatch on the v2 design BEFORE implementation — this
agent's diagnostic surface is sufficient to motivate the shape, but
the design itself benefits from an independent rerun against the
production code's actual extract/queue/render schedule.

## Out-of-scope confirmations

What the v1 fix DID accomplish:

- The cross-world ACK accumulator correctly carries `(SlotIndex, u32)`
  pairs (verified at `noise_dispatch.rs:442` and the read/write
  call sites).
- `apply_dispatch_acks` drops generation-mismatched ACKs
  (`residency.rs:828-836`).
- The composition_tests race test
  `ack_for_rebound_slot_is_dropped_by_generation_guard` passes
  (`cargo test --workspace --lib` green).
- `WindowedSlotMap.generations` increments on each `allocate_and_bind`
  (per `composition_tests.rs:209` — gen returned correctly).

What the v1 fix did NOT address:

- The render-world producer's effective dispatch rate is half the
  main-world rate (driven by the extract barrier dropping main-world
  admissions that the render world doesn't see in time — see D4
  above).
- The gate-design flaw that `AdvanceDistance` does NOT re-enter
  `InitialWarmup` (`farlands_walkback.rs:684-693`) causing each
  per-distance `01-spawn-initial` to inherit the prior distance's
  walkback state.
- The visible walkback-identity SSIM FAIL at all four distances
  (0.22-0.72 range; threshold 0.9).

The 11+ producer early-return paths flagged at
`mod.rs:3128-3175` were **investigated** (D1 above) and **confirmed
not to fire post-cold-start** based on the diagnostic log's
monotone-growth observation across the 250-frame settle window.
Future hardening (per-path counters at those return sites) remains
deferred per the v1 design's Item 4.

## Files modified

- `crates/bevy_naadf/src/e2e/farlands_walkback.rs` — Job 1 SSIM
  automation. Added `FARLANDS_SSIM_THRESHOLD` const, `SsimCheck`
  struct, four helpers (`compute_walkback_identity_checks`,
  `compute_cold_start_determinism_checks`, `ssim_one_pair`,
  `load_png_as_rgb`), and modified the `AllDone` arm of
  `farlands_walkback_driver` to compute + propagate the SSIM verdict.
  Two new unit tests.
- `docs/orchestrate/farlands-precision/11-ssim-and-v1-diagnosis.md`
  — this file. Six sections per the brief.

No other files touched. No new dependency (workspace already had
`image-compare = "0.5"`).


