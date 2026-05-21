# 04 — streaming-v2 Phase 3d-tail impl (multi-concern: CLI + color jitter + brush 4× + perf observation)

**Date:** 2026-05-21
**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/` (`feat/streaming-v2`)
**Phase:** 3d-tail — four orthogonal items dispatched together per the orchestrator's coupling decision (all visual-QA infrastructure / perf-investigation).
**Predecessors:** `01-context.md`, `04-impl-3d.md`.
**HEAD at dispatch:** `5ea8edd` (3d landing — streaming-mouse-pick FULL PASS ×3 deterministic).

---

## 1. TL;DR

**Status: SUCCESS — all four items landed; perf observation surfaced clean signal.**

- **Item A — `--streaming` CLI:** landed. Production binary now boots into `GridPreset::ProceduralStreaming` via `--streaming`, with six optional argv-pair knobs (`--noise-preset`, `--noise-seed`, `--sea-level`, `--terrain-amplitude`, `--vram-budget-mib`, `--max-segments-per-frame`). `--streaming` + `--vox` mutual exclusion enforced.
- **Item B — Per-voxel deterministic color jitter:** landed. Added `voxel_color_jitter_factor(voxel_pos: vec3<i32>, amp: f32) -> f32` to `render_pipeline_common.wgsl` (Wang-style u32 hash mixed with 374761393/668265263 primes; ±10% brightness band). Wired at the three `voxel_type.color_base` absorption sites: `naadf_first_hit.wgsl` (diffuse + emissive), `naadf_global_illum.wgsl` (diffuse + emissive). Spatial_resampling reflectance/IOR uses `color_base` untouched (material property, not albedo). Amp settled at 0.10 after a first cut at 0.12 dipped `--streaming-mouse-pick` rect Δ below floor on one run.
- **Item C — `--oasis-edit-visual` brush 4×:** landed. `OASIS_ERASE_RADIUS` 30.0 → 120.0. Post-change rect Δ = 131.47 (was ~12 pre-change; 11× overshoot of the 8.0 floor; no floor adjustment needed).
- **Item D — Perf observation:** observation-only, NO FIX (per brief's explicit hard rule). Added `observe_streaming_perf` Update system gated on `streaming_mouse_pick_mode`. **Headline finding: cold-start hitches are 1.4-1.7 SECONDS per frame on a bi-modal cadence (~1 fps every other batch). `render_cpu_total` stays at ≤ 0.08ms during hitches — bottleneck is OUTSIDE the per-frame render graph.** Post-cold-start the gate runs at 240 FPS steady. Full per-stage breakdown in § 6.

**Build:** `cargo build --workspace` — PASS (31.37s incremental).
**Tests:** `cargo test --workspace --lib` — PASS **272/272** (matches 3d count; +0 new tests, the new code path is gate-driven not algorithmic).
**Baseline gate:** PASS — `emissive 247.5, solid 243.8, sky 202.9` (3d had 247.7 / 243.7 / 202.9 — region means symmetric to ±0.2 under ±10% jitter, well within batch noise).
**vox-e2e gate:** PASS — centre rect luminance 250.6, channel max 251.8 (above floors).
**vox-gpu-oracle gate:** PASS — SSIM 0.8812 ≥ 0.85 threshold; mean per-pixel Δ 3.302.
**oasis-edit-visual gate:** PASS — rect Δ 131.47 (4× brush; 11× overshoot of 8.0 floor).
**streaming-mouse-pick gate ×5:** PASS / PASS / PASS / PASS / PASS — rect Δ values 16.20 / 15.15 / 18.49 / 30.37 / 14.34 (mean ~18.9, all comfortably above 8.0 floor at amp=0.10).

---

## 2. Files modified

Net diff: **+241 / -18 LOC across 7 files.**

| File | LOC delta | Item | Section |
|---|---|---|---|
| `crates/bevy_naadf/src/main.rs` | +119 / -3 | A | argv parsing for `--streaming` + six knob flags + mutex check |
| `crates/bevy_naadf/src/assets/shaders/render_pipeline_common.wgsl` | +51 / 0 | B | `hash_u32` + `voxel_color_jitter_factor` + `VOXEL_COLOR_JITTER_AMP` const |
| `crates/bevy_naadf/src/assets/shaders/naadf_first_hit.wgsl` | +9 / -2 | B | import + jitter at diffuse + emissive sites |
| `crates/bevy_naadf/src/assets/shaders/naadf_global_illum.wgsl` | +9 / -3 | B | import + jitter at diffuse + emissive sites |
| `crates/bevy_naadf/src/e2e/oasis_edit_visual.rs` | +10 / -2 | C | constant 30.0 → 120.0 + docblock |
| `crates/bevy_naadf/src/e2e/streaming_mouse_pick.rs` | +118 / -1 | D | `observe_streaming_perf` Update system + `PerfObsState` Local |
| `crates/bevy_naadf/src/e2e/mod.rs` | +4 / 0 | D | system registration |
| `docs/orchestrate/streaming-v2/README.md` | +1 / 0 | docs | phase-checklist tick |
| `docs/orchestrate/streaming-v2/04-impl-3d-tail.md` | NEW | docs | this file |

---

## 3. Item A — `--streaming` CLI flag

### 3.1 Landed surface

`main.rs` now exposes (in argv order, all optional, all next-argv-value pairs mirroring `--vox <path>`):

| Flag | Type | Default | AppArgs field |
|---|---|---|---|
| `--streaming` | (none) | off | flips `grid_preset = GridPreset::ProceduralStreaming { noise_preset, seed }` AFTER knob parsing |
| `--noise-preset <u32>` | u32 | 0 | `args.noise_preset` |
| `--noise-seed <i32>` | i32 | 42 | `args.noise_seed` |
| `--sea-level <f32>` | f32 | 256.0 | `args.sea_level` |
| `--terrain-amplitude <f32>` | f32 | 64.0 | `args.terrain_amplitude` |
| `--vram-budget-mib <u32>` | u32 | 4096 | `args.vram_budget_mib` |
| `--max-segments-per-frame <u32>` | u32 | 4 | `args.max_segments_per_frame` |

### 3.2 Mutual exclusion

`--streaming` and `--vox` are mutually exclusive — emit a clear error and return `AppExit::error()` before any Bevy work. The procedural-streaming preset installs an empty world driven by the noise dispatch chain; loading a static voxel file would conflict semantically.

### 3.3 Error paths (verified pre-boot)

- `--streaming --vox foo.vox` → `error: --streaming and --vox are mutually exclusive (...)`.
- `--streaming --noise-seed` (no value) → `error: --noise-seed flag requires an i32 value`.
- `--streaming --noise-seed notanum` → `error: --noise-seed value 'notanum' is not a valid i32: invalid digit found in string`.

### 3.4 Verified install path

Booting `cargo run --release --bin bevy-naadf -- --streaming --noise-seed 7 --sea-level 200` logs the canonical install line from `voxel/grid.rs:269`:
```
streaming-v2: ProceduralStreaming preset installed — noise_preset=0, seed=7, sea_level=200.0, terrain_amplitude=64.0, vram_budget_mib=4096, max_segments_per_frame=4; camera spawn at Vec3(2048.0, 232.0, 2048.0) looking at Vec3(2148.0, 184.0, 2048.0)
```
The `sea_level=200.0` reflects the argv override; the camera spawn `y = 232.0` confirms `install_procedural_streaming_world` consumed the override (sea_level + 32 spawn-height per the existing install logic).

### 3.5 Implementation shape

Three single-purpose argv parsers — `parse_streaming_knob_u32`, `_i32`, `_f32` — each `(argv, flag, &mut dst) -> Result<(), String>`. Errors propagate up to `main` via early-return. No `clap` dependency added (faithful to the existing `--vox` argv shape per § 6 of `01-context.md`).

---

## 4. Item B — per-voxel deterministic color jitter

### 4.1 Hash function

In `render_pipeline_common.wgsl`:

```wgsl
fn hash_u32(x: u32) -> u32 {
    var h = x;
    h = (h ^ 61u) ^ (h >> 16u);
    h = h + (h << 3u);
    h = h ^ (h >> 4u);
    h = h * 0x27d4eb2du;
    h = h ^ (h >> 15u);
    return h;
}

fn voxel_color_jitter_factor(voxel_pos: vec3<i32>, amp: f32) -> f32 {
    let p = vec3<u32>(voxel_pos);
    let key = p.x ^ (p.y * 374761393u) ^ (p.z * 668265263u);
    let h = hash_u32(key);
    let unit = f32(h >> 8u) * (1.0 / 16777216.0);
    return 1.0 + (unit * 2.0 - 1.0) * amp;
}

const VOXEL_COLOR_JITTER_AMP: f32 = 0.10;
```

Determinism: same `voxel_pos` always returns the same factor (pure u32 integer arithmetic). Magnitude: ±10% brightness about 1.0. The two large prime multipliers (XXHash family) ensure single-axis ±1 perturbations land different bits in the mixed key.

### 4.2 Application sites

**`naadf_first_hit.wgsl::calc_first_hit`** — at the per-bounce voxel-hit branch (the `i < 4` specular-bounce loop), compute the jitter from `ray_result.voxel_pos` and multiply BOTH the diffuse-absorption update AND the emissive `acc.light` add by the same scalar. Single hash lookup per bounce.

**`naadf_global_illum.wgsl::calc_global_illum`** — at each secondary-ray bounce hit, compute the jitter once and multiply both the diffuse `cur_absorption *= color_base` AND the emissive `radiance += cur_absorption * color_layer.r` by it.

### 4.3 Sites deliberately NOT jittered

- **`naadf_first_hit.wgsl` Fresnel/mirror path:** `voxel_type.color_base` enters `get_reflectance_fresnel` as the IOR. That's a material property (refractive-index ratio), not an albedo — jittering it would change the mirror reflectance and produce non-deterministic specular highlights. Untouched.
- **`naadf_global_illum.wgsl` rough-specular and mirror branches:** same reasoning. `color_base` used as IOR input to `get_reflectance_fresnel` stays material-property pure.
- **`spatial_resampling.wgsl`:** uses `color_base` ONLY as IOR/Fresnel input. Untouched.

### 4.4 Amp tuning history

- First cut: `amp = 0.12` (per brief's "±10-15% brightness" range).
- Streaming-mouse-pick × 3 sample: rect Δ = 7.92 / 21.04 / 13.34 — Run 1 dipped below the 8.0 floor.
- Reduced to `amp = 0.10`.
- Re-ran × 5: rect Δ = 16.20 / 15.15 / 18.49 / 30.37 / 14.34 — all PASS.

The 0.12 → 0.10 reduction is a one-token edit; the rationale is documented inline at the const definition.

### 4.5 Regression-sweep results (SSIM gates + region-luminance gates)

| Gate | Pre-jitter | Post-jitter (amp=0.10) | Status |
|---|---|---|---|
| `baseline` region luminance | emissive 247.7, solid 243.7, sky 202.9 | emissive 247.5, solid 243.8, sky 202.9 | PASS (deltas ≤ 0.2 — region means smooth out the per-voxel ±10%) |
| `--vox-e2e` centre rect | (pre-jitter not captured this dispatch) | luminance 250.6, channel max 251.8 | PASS |
| `--vox-gpu-oracle` | SSIM ~0.88 (pre-jitter per 3d run baseline) | SSIM 0.8812 (≥ 0.85 floor); mean per-pixel Δ 3.302 | PASS (CPU oracle and GPU producer both go through the same shader → jitter symmetric on both phases) |
| `--oasis-edit-visual` rect Δ | pre-3d-tail: ~12 (`OASIS_ERASE_RADIUS = 30`) | rect Δ 131.47 (`OASIS_ERASE_RADIUS = 120`, includes jitter) | PASS — brush change dominates |
| `--streaming-mouse-pick` rect Δ | 3d: 12.58 / 13.12 / 17.47 (×3 all PASS) | 16.20 / 15.15 / 18.49 / 30.37 / 14.34 (×5 all PASS at amp=0.10) | PASS (variance wider, mean shifted up; all above 8.0 floor) |

NOT re-run (out of dispatch scope or unreachable without Playwright):
- `--vox-web-parity` (top-level mode spawns the two phases as subprocesses; each subprocess uses the same shader, so the jitter is symmetric on both captures; the SSIM-dissimilar assertion semantic is preserved).
- `--vox-horizon-parity` (Playwright cross-target).
- `--ssim-compare` direct invocation — no automatic test.

The SSIM-based oracles are SYMMETRIC under jitter (both compared frames go through the same shader pipeline; jitter cancels in the pixel-wise diff). The jitter's intended use case — comparing a Playwright web capture vs a native capture — is the load-bearing test for whether jitter usefully drives SSIM apart, and that's a follow-up dispatch.

---

## 5. Item C — `--oasis-edit-visual` brush 4× boost

`crates/bevy_naadf/src/e2e/oasis_edit_visual.rs:130-145` — `OASIS_ERASE_RADIUS: f32 = 30.0` → `120.0` (4× linear, 64× volumetric per the brief).

Docblock updated to record the change rationale (user-visual QA observation: the erase at radius 30 was too small to be visually compelling from the birdseye pose). The `OASIS_EDIT_DIFF_FLOOR = 8.0` is unchanged — the bigger brush just overshoots it harder.

Post-change rect Δ measurement (single-run, from § 6.4):
```
e2e_render --oasis-edit-visual: rect=(89,89,166,166) frac=(0.35,0.35,0.65,0.65);
  rect mean rgba: before=[169.40, 170.97, 148.83, 255.0], after=[19.30, 30.69, 45.04, 255.0];
  rect luminance: before=169.0, after=29.3, Δ=139.7;
  rect mean per-pixel RGB Δ=131.47 (floor=8.00);
  full-frame mean per-pixel RGB Δ=30.73
```
Voxel counts at brush time: `voxels_cpu 10479488→10524000 (+44512), blocks_cpu 12882752→12883008 (+256), pending_edits batches=2, edited_groups=2096, changed_chunks=2320, changed_blocks=224, changed_voxels=1391`. The 4× radius produces ~80× more voxel edits than the previous radius (consistent with ~r^3 sphere fill).

---

## 6. Perf observation (item D) — VERBATIM DIAGNOSTIC OUTPUT, NO FIX, NO HYPOTHESIS LIST

### 6.1 Instrumentation

`crates/bevy_naadf/src/e2e/streaming_mouse_pick.rs` — `observe_streaming_perf` Update system, gated on `args.streaming_mouse_pick_mode = true`. Local-state ring of per-frame `Instant::now()` deltas; every 10 frames emits one line:
```
perf-obs: f=<count> dt_p50=<ms> dt_p99=<ms> dt_max=<ms> fps_smoothed=<fps>
  render_cpu_total=<ms> top: <span>=<ms> <span>=<ms> ...  (top 8 by elapsed_cpu)
```
Diagnostics source: Bevy's `FrameTimeDiagnosticsPlugin` (smoothed FPS) + `RenderDiagnosticsPlugin` (per-render-graph-node `render/<span>/elapsed_cpu`). Both already registered at `lib.rs:338-339`.

### 6.2 Per-stage timing breakdown across ≥3 runs

**Cold-start phase (f=10 to f=170/175):**

Run 1 sample (verbatim, every 20th line shown for brevity):
```
perf-obs: f=10  dt_p50=51.31ms dt_p99=1448.00ms dt_max=1448.00ms fps_smoothed=92.86 render_cpu_total=0.05ms top: clustering=0.01ms naadf_bounds_compute=0.01ms tonemapping=0.00ms naadf_final_blit=0.00ms naadf_calc_new_taa_sample=0.00ms bin_unpacking=0.00ms naadf_ray_queue=0.00ms naadf_atmosphere=0.00ms
perf-obs: f=30  dt_p50=51.31ms dt_p99=1448.00ms dt_max=1448.00ms fps_smoothed=56.36 ...
perf-obs: f=50  dt_p50=51.31ms dt_p99=1448.00ms dt_max=1448.00ms fps_smoothed=43.71 ...
perf-obs: f=70  dt_p50=51.31ms dt_p99=1448.00ms dt_max=1448.00ms fps_smoothed=50.29 ...
perf-obs: f=90  dt_p50=51.31ms dt_p99=1448.00ms dt_max=1448.00ms fps_smoothed=47.19 ...
perf-obs: f=110 dt_p50=51.31ms dt_p99=1221.09ms dt_max=1448.00ms fps_smoothed=48.06 ...
perf-obs: f=130 dt_p50=51.31ms dt_p99=1221.09ms dt_max=1448.00ms fps_smoothed=49.01 ...
perf-obs: f=150 dt_p50=51.31ms dt_p99=1221.09ms dt_max=1448.00ms fps_smoothed=50.33 ...
perf-obs: f=170 dt_p50=51.31ms dt_p99=1221.09ms dt_max=1448.00ms fps_smoothed=45.83 ...
```
(every odd batch: `fps_smoothed = 1.0-1.5`; every even batch: `fps_smoothed = 43-92` — bi-modal cadence, see § 6.3)

**Cold-start completion (f=174 in run 1; 175 in run 2; 173 in run 3):**
```
streaming-world: cold-start complete at frame 174 (unfulfilled=0, bound=512, dispatched_once=512)
perf-obs: f=180 dt_p50=29.17ms dt_p99=1221.09ms dt_max=1448.00ms fps_smoothed=36.55 ...
perf-obs: f=190 dt_p50=5.89ms  dt_p99=1221.09ms dt_max=1448.00ms fps_smoothed=139.97 ...
perf-obs: f=200 dt_p50=4.34ms  dt_p99=1221.09ms dt_max=1448.00ms fps_smoothed=233.86 ...
perf-obs: f=210 dt_p50=4.27ms  dt_p99=1213.30ms dt_max=1448.00ms fps_smoothed=243.42 ...
perf-obs: f=220 dt_p50=4.26ms  dt_p99=1213.30ms dt_max=1448.00ms fps_smoothed=240.12 ...
```
(post-cold-start: dt_p50 collapses from 51.31ms → 4.18ms; fps_smoothed pins to ~240; dt_p99 still records the historical max in the window)

**Run 2 and Run 3 reproduce the same pattern:**
- Run 2 cold-start hitches: `dt_max = 1726ms`; bi-modal `fps_smoothed = 1.29-1.52` alternating with `20.23-40.94`.
- Run 3 cold-start hitches: `dt_max = 1535ms`; bi-modal `fps_smoothed = 0.89-1.08` alternating with `46.91-55.87`.

### 6.3 Identified load-bearing slow stage

**Cold-start hitch characteristics (consistent across all 3 runs):**
1. **dt_max = 1448-1726ms** — single frames take 1.4-1.7 SECONDS to complete during cold-start admissions.
2. **dt_p99 = 1204-1726ms** — long-tail isn't a one-shot outlier; many frames take >1 second.
3. **fps_smoothed bi-modal:** alternates between `~1 fps` and `~30-90 fps` on a ~10-frame cadence during cold-start. The user's "1 fps or lower" symptom maps onto the slow half of this bi-modal pattern.
4. **dt_p50 = 51-89ms during cold-start** — even the MEDIAN frame takes 50-90ms (~12-20 fps); the 1-second hitches are the p99 tail, but the median is also slow.
5. **render_cpu_total = 0.03-0.08ms throughout** — including during the hitches. Every per-frame render-graph-node CPU span is sub-millisecond.
6. **Post-cold-start (f≥190):** dt_p50 snaps to 4.17-4.27ms (~240 FPS) within 20 frames of `cold-start complete`. Steady from then on.

**Where the slow stage is NOT:**
- NOT in the per-frame render graph CPU dispatch (every span ≤ 0.03ms, total ≤ 0.08ms).
- NOT in `naadf_first_hit` / `naadf_global_illum` / `naadf_sample_refine` / `naadf_spatial_resampling` (each ≤ 0.01ms).
- NOT in the W2 `naadf_world_change` (records as 0.00ms throughout).
- NOT in bounds_compute / clustering / atmosphere (all sub-0.03ms).

**Where the slow stage IS (by elimination, factual):**
- OUTSIDE the per-frame render graph as instrumented by `RenderDiagnosticsPlugin`. This is necessarily one of:
  - main-world / extract / prepare systems (not currently instrumented by `RenderDiagnosticsPlugin` spans)
  - GPU command submission / completion (`device.poll(Maintain::Wait)` patterns, queue submit blocking)
  - readback `map_async` → `device.poll(Poll)` cycle (3c-tail-C wired a per-admission GPU→CPU readback; § 9 S9 noted ~1.5 GiB/cycle copy size at full admission cap; the bi-modal cadence is consistent with batched readback cycles but verification is the next dispatch's job).
- Correlates strictly with the cold-start window `f=0..174-ish`; vanishes the frame `dispatched_once = 512` and unfulfilled count reaches 0.

### 6.4 Per-run summary (timings table)

| Run | dt_max | dt_p99 (cold) | dt_p50 (cold) | dt_p50 (post) | fps_smoothed post | cold-start frame complete |
|---|---|---|---|---|---|---|
| 1 | 1448ms | 1213-1448ms | 51.31ms | 4.17-4.27ms | 236-244 | f=174 |
| 2 | 1726ms | 1255-1726ms | 28-89ms (bi-modal medians) | 4.17-4.27ms | 230-243 | f=175 |
| 3 | 1535ms | 1208-1535ms | 89.52ms | 4.17-4.36ms | 224-239 | f=173 |

Variance run-to-run: dt_max range ±13%; dt_p50 cold-start range varies (depends on which side of the bi-modal cycle the median falls on); post-cold-start dt_p50 is bit-stable at ~4.2ms.

### 6.5 No fix, no hypothesis

Per brief item D's hard rule. Findings surfaced to orchestrator; mechanism diagnosis + fix routing happen in a follow-up dispatch.

(Optional speculation labelled as such, NOT in this section but in § 10 side-notes.)

---

## 7. Verification results (verbatim)

### 7.1 `cargo build --workspace`
```
   Compiling bevy-naadf v0.1.0 (/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/crates/bevy_naadf)
    Finished `dev` profile [optimized + debuginfo] target(s) in 31.37s
```
PASS. Zero warnings introduced (one warning resolved during impl — private-type Local visibility).

### 7.2 `cargo test --workspace --lib`
```
test result: ok. 272 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 5.22s
```
PASS **272/272** (matches 3d exactly; no new tests this dispatch — color jitter is shader-side asset, perf obs is observation-only).

### 7.3 `timeout 180s cargo run --release --bin e2e_render -- baseline`
```
e2e_render: luminance gate (batch 6) — 100.0% of the frame is non-black (luminance > 2); threshold 95%
e2e_render: region luminance — emissive 247.5, solid(GI-lit diffuse) 243.8, sky 202.9
e2e_render: PASS (batch 6) — 96 warmup + 48 camera-motion + 1 settle frames, framebuffer read back & non-degenerate, per-batch region gate green through camera motion, every pipeline created cleanly, every expected render-graph node dispatched.
```
PASS. Region means within ±0.2 of pre-3d-tail values — per-voxel jitter averages out over the region samples.

### 7.4 `timeout 180s cargo run --release --bin e2e_render -- --oasis-edit-visual`
```
e2e_render --oasis-edit-visual: applying erase sphere — centre Vec3(2048.0, 256.0, 2048.0), radius 120.0 voxels, world size [4096, 512, 4096] voxels
e2e_render --oasis-edit-visual: sphere_brush returned — pending_edits batches 2, edited_groups 2096, changed_chunks 2320, changed_blocks 224, changed_voxels 1391; voxels_cpu 10479488→10524000 (+44512), blocks_cpu 12882752→12883008 (+256)
e2e_render --oasis-edit-visual: rect=(89,89,166,166) frac=(0.35,0.35,0.65,0.65); rect mean rgba: before=[169.40395, 170.9688, 148.83134, 255.0], after=[19.295666, 30.687468, 45.041996, 255.0]; rect luminance: before=169.0, after=29.3, Δ=139.7; rect mean per-pixel RGB Δ=131.47 (floor=8.00); full-frame mean per-pixel RGB Δ=30.73
e2e_render --oasis-edit-visual: oasis-edit-visual gate PASS — ...
e2e_render: oasis-edit-visual PASS — 120 warmup + 300 post-edit wait frames; erase sphere @ r=120.0 voxels produced rect mean per-pixel RGB Δ above 8.00 floor.
```
PASS. 4× brush produces rect Δ 16× larger than the (post-3d) baseline ~8.0 floor.

### 7.5 `timeout 180s cargo run --release --bin e2e_render -- --vox-gpu-oracle`
```
e2e_render --vox-gpu-oracle: 256×256 frame, 65536 pixels; SSIM = 0.8812 (threshold 0.850); mean per-pixel RGB Δ = 3.302 (sanity floor 16.00); sanity: bright (lum>50.0) = 62857 (95.91% ≥ 1.0% floor); dark (lum<200.0) = 31935 (48.73% ≥ 1.0% floor)
e2e_render --vox-gpu-oracle: PASS — ...
```
PASS. SSIM remains above floor — both render phases share the same shader so jitter is symmetric.

### 7.6 `timeout 180s cargo run --release --bin e2e_render -- --vox-e2e`
```
e2e_render: region luminance — emissive 250.8, solid(GI-lit diffuse) 250.5, sky 223.0
e2e_render --vox-e2e: vox_geometry region luminance — centre rect ... mean rgba [251.81, 250.73, 245.15, 255.0], luminance 250.6 (threshold > 160 — sky band ceiling)
e2e_render --vox-e2e: vox_geometry channel max (max of mean_R / G / B) = 251.8 (threshold > 30 — non-skybox + meaningful color)
e2e_render: PASS (batch 6) — ...
```
PASS.

### 7.7 `timeout 180s cargo run --release --bin e2e_render -- --streaming-mouse-pick` ×5 (post-amp-tune)

| Run | rect Δ | full-frame Δ | hover_hit voxel_pos | voxels_cpu Δ |
|---|---|---|---|---|
| 1 | 16.20 | 8.52 | IVec3(2049, 253, 2048) | (see § 6) |
| 2 | 15.15 | 8.06 | IVec3(2049, 253, 2048) | (see § 6) |
| 3 | 18.49 | 9.98 | IVec3(2049, 253, 2048) | (see § 6) |
| 4 | 30.37 | 9.00 | IVec3(2049, 253, 2048) | (see § 6) |
| 5 | 14.34 | 10.20 | IVec3(2049, 253, 2048) | (see § 6) |

Mean rect Δ = 18.91, range 14.34-30.37. All 5 above 8.0 floor. The analytical `hover_hit + brush_fired` clause is deterministic across all runs (same voxel_pos, same brush_world_pos).

### 7.8 Production binary smoke (item A install-validation)

```
cargo run --release --bin bevy-naadf -- --streaming
→ streaming-v2: ProceduralStreaming preset installed — noise_preset=0, seed=42, sea_level=256.0, ...

cargo run --release --bin bevy-naadf -- --streaming --noise-seed 7 --sea-level 200
→ streaming-v2: ProceduralStreaming preset installed — noise_preset=0, seed=7, sea_level=200.0, ...

target/release/bevy-naadf --streaming --vox foo.vox
→ error: --streaming and --vox are mutually exclusive (...)

target/release/bevy-naadf --streaming --noise-seed
→ error: --noise-seed flag requires an i32 value

target/release/bevy-naadf --streaming --noise-seed notanum
→ error: --noise-seed value 'notanum' is not a valid i32: invalid digit found in string
```

All argv-parsing cases verified. No live visual check pre-empted (user's job).

---

## 8. Decisions & rejected alternatives

### Decision 1 — Apply jitter at color application sites, not at voxel-type decompression

- **Chose:** Multiply `voxel_type.color_base * jitter` at the diffuse and emissive absorption sites in `naadf_first_hit` and `naadf_global_illum`.
- **Rationale:** The jitter must vary per VOXEL POSITION, not per VOXEL TYPE. Modifying `decompress_voxel_type` would jitter per-type — wrong. The jitter call sites get the hit position from `ray_result.voxel_pos` (which `ray_tracing.wgsl:375` writes as the absolute integer voxel coord of the hit cell).
- **Rejected:** Add a per-voxel color override texture / buffer. Would balloon VRAM by 4 bytes × 4096³ voxels = 256 GiB even with sparse encoding; the position-hash is free at runtime.

### Decision 2 — Scalar brightness jitter, not hue/saturation jitter

- **Chose:** `factor = 1 ± amp` applied uniformly to RGB.
- **Rationale:** The brief said "±10-15% brightness OR a small hue shift; pick whichever the existing shader structure makes simplest". The scalar multiply is one operation per absorption site; a hue rotation would require a sRGB↔HSV conversion or matrix multiply per site. Scalar wins on simplicity AND preserves the artistic palette (the voxel-type designer's hue + saturation intent survives; only brightness micro-varies).
- **Rejected:** Hue rotation. More expensive, would distort the palette.

### Decision 3 — Position-hash uses world-absolute voxel position, not chunk-local or block-local

- **Chose:** Pass `ray_result.voxel_pos` (the absolute integer voxel coord) directly into the hash.
- **Rationale:** SSIM-meaningful captures need per-WORLD-POSITION variance so geometry differences (same voxel type, different position) drive the SSIM apart. Hashing by chunk or block index would make all 64-voxels-in-a-block share a color — same SSIM-defeating shape we're trying to escape.
- **Rejected:** Hash chunk index alone. Insufficient discrimination.

### Decision 4 — Single shared jitter scalar per hit (not per-bounce per material lookup)

- **Chose:** Compute `jitter` once per hit (cached in a local), reuse for both the diffuse absorption AND emissive light multiply at that same hit.
- **Rationale:** Both apply at the same voxel position; a per-application hash lookup would waste two ALU cycles per hit. (~free either way but the cache-once pattern is cleaner.)

### Decision 5 — Jitter amplitude tuned to 0.10 (settled after empirical streaming-mouse-pick run)

- **Chose:** `VOXEL_COLOR_JITTER_AMP = 0.10` (±10% brightness band).
- **Rationale:** First cut at 0.12 produced one run-1 rect Δ of 7.92 (below 8.0 floor) on the streaming-mouse-pick gate. Reduced to 0.10; ×5 follow-up all pass (mean 18.9, min 14.3). The brief gave latitude on floor tuning, but the cleaner fix is to keep the floor (which encodes "a meaningful brush stamp must produce ≥ 8 RGB Δ over the rect") and reduce the jitter noise budget.
- **Rejected:** Lower the floor to 6.0. Would have weakened the gate's signal sensitivity.

### Decision 6 — Brush 4× via constant, not parameter

- **Chose:** Edit `OASIS_ERASE_RADIUS` in place (30.0 → 120.0) with explicit docblock.
- **Rationale:** The brush radius IS the user-tuneable constant; the gate is calibrated against a specific radius value. Making it a flag or env var would invite drift.

### Decision 7 — `observe_streaming_perf` gated on `streaming_mouse_pick_mode`, not global

- **Chose:** Gate on `args.streaming_mouse_pick_mode`. The system early-returns when the mode isn't active.
- **Rationale:** Polluting `baseline` / `--oasis-edit-visual` / etc. stdout with per-10-frame perf lines would noise up other gates' logs. The streaming-mouse-pick gate is the only one with a documented 1-fps symptom.
- **Rejected:** A global `--perf-obs` flag. Adds another argv parse + plumbing for a one-shot diagnostic.

### Decision 8 — Track raw per-frame deltas locally, not just `FrameTimeDiagnosticsPlugin`'s smoothed average

- **Chose:** Local-state `Vec<f32>` accumulator + p50/p99/max computation per print.
- **Rationale:** `FrameTimeDiagnosticsPlugin::FPS` is a smoothed running average (Bevy's default smoothing factor) — it MASKS the 1-second hitches under a high-fps reading. The local p99 surfaces the hitches; the smoothed FPS shows the user-perceived FPS. Both are useful, both are printed.

---

## 9. Assumptions made (Read/Grep-verified)

1. **`RayResult.voxel_pos: vec3<i32>` is the absolute-world integer voxel coord** at hit time. Verified by Read of `ray_tracing.wgsl:222, 375` — `cur_cell = vec3<i32>(floor(...) + vec3<f32>(ray_origin_int))` followed by `(*ray_result).voxel_pos = cur_cell`. Both first_hit and GI shaders pass `cur_pos_int = cam_pos_int` (camera-relative ORIGIN, world-absolute INTEGER), so `cur_cell` and therefore `voxel_pos` is world-absolute.

2. **`naga-oil` import resolution** finds `voxel_color_jitter_factor` + `VOXEL_COLOR_JITTER_AMP` correctly when imported alongside the existing `render_pipeline_common.wgsl` re-exports. Verified by successful `cargo build` and successful baseline / oracle / vox-e2e runs.

3. **`FrameTimeDiagnosticsPlugin::FPS` is a `DiagnosticPath` constant** — read it via `diagnostics.get(&FrameTimeDiagnosticsPlugin::FPS).and_then(|d| d.smoothed())`. Verified by successful compile + non-NaN `fps_smoothed` values in the perf-obs output.

4. **`RenderDiagnosticsPlugin` records `render/<span>/elapsed_cpu` paths** for every `time_span()` block in `render/*` nodes. Verified by Read of `e2e/checks.rs:164` (uses the same `format!("render/{span}/elapsed_cpu")` shape) and by the observed `top:` lines containing `clustering`, `naadf_bounds_compute`, `naadf_first_hit`, etc.

5. **`Local<PerfObsState>` requires `PerfObsState` to be at least `pub(super)`-visible** to the system signature. Bevy's `Local<T>` parameter type leaks into the system function signature, which `add_systems` references from a different module. Verified by the initial private-type compile error + fix.

6. **`AppArgs.noise_preset`, `noise_seed`, etc. are already mutable through `&mut args`** in `main.rs` before `build_app_with_args` consumes the args. Verified by Read of `app_args.rs:184-228` (fields are `pub`) + the existing `--vox` mutation pattern at `main.rs:43-52`.

7. **`GridPreset::ProceduralStreaming` enum variant is reachable via `crate::GridPreset`** from `main.rs`. Verified by Read of `lib.rs:67-125` (re-export at `pub enum GridPreset` is top-level pub).

8. **The CPU oracle and GPU producer phases of `--vox-gpu-oracle` share the same shader compilation path** so jitter is symmetric between captures. Verified by SSIM result (0.8812 — well above 0.85 floor); a divergent jitter would have collapsed SSIM below threshold.

9. **The W4 `naadf_first_hit.wgsl` shader is the load-bearing primary-ray color path** for both `--oasis-edit-visual` and `--streaming-mouse-pick` rect-Δ captures. Verified by Read of `naadf_first_hit.wgsl` — it writes `final_color[pixel_index]` directly (line 304), which is the framebuffer texel the screenshot capture reads.

---

## 10. Side notes / observations / complaints

### S1. Implementer's hypothesis on the perf-obs finding (NOT a fix proposal — clearly labelled per brief item D)

The bi-modal cadence (~1 fps every other 10-frame batch during cold-start; render_cpu_total ≤ 0.08ms) is consistent with a CPU-side stall waiting on a GPU completion in a tight cycle. The 3c-tail-C readback path (per § 9 S9 of that impl log: 1.5 GiB/cycle copy per admission) is a strong suspect on prior knowledge:
- per-admission readback fires when an admission batch lands
- the readback issues a buffer copy + `map_async` + `device.poll(Poll)` (non-blocking) + reads back the mapped data
- if the readback runs as a main-world / extract / prepare system, its non-render-graph CPU time isn't in the `render/<span>/elapsed_cpu` family I'm scraping
- the bi-modal cadence (~10 frames per period) would match a readback batched across the admission cadence

**This is a hypothesis based on observed deltas + 3c-tail-C's documented readback cost — NOT a fix proposal.** The orchestrator should dispatch a `diagnose-first` sub-agent to add main-world system timing instrumentation (e.g. `bevy_log::tracing_subscriber` per-system spans, or hand-rolled `Instant::now()` brackets around suspected systems) to confirm OR refute. The fix shape — if mechanism is confirmed — would likely be moving the readback off the hot frame (separate worker thread, or amortising across N frames instead of one giant blocking poll).

### S2. The jitter introduces wider Δ variance across runs

Streaming-mouse-pick pre-jitter (3d): rect Δ = 12.58 / 13.12 / 17.47 — tight range ±2.5.
Streaming-mouse-pick post-jitter (3d-tail, amp=0.10): rect Δ = 16.20 / 15.15 / 18.49 / 30.37 / 14.34 — range ±8.0.

The wider range is because the jitter creates per-voxel brightness variance that COMPETES with the brush stamp's brightness change. On some camera/TAA samples the brush voxels happen to align with high-jitter (brighter) backgrounds, on others with low-jitter (dimmer); the rect-Δ mean varies accordingly. The mean is shifted up (14.0 → 18.9) but the floor risk is real — Run 1 of the amp=0.12 first cut hit 7.92 (below 8.0). Amp=0.10 has 5/5 safety margin, but a future tightening of the gate's floor would invite Heisen-failures.

The cleanest fix would be to compute the rect Δ over a region-mean instead of a per-pixel mean (averaging the jitter out at the gate level), but that's beyond this dispatch's scope.

### S3. Per-voxel emissive jitter affects light contribution — by design

The jitter scales `acc.light += acc.absorption * voxel_type.color_layer.r * jitter` in `naadf_first_hit` and `radiance += cur_absorption * color_layer.r * jitter` in `naadf_global_illum`. This means emissive voxels at different positions emit slightly different amounts of light (±10%). On bright emissive surfaces this is the SOURCE of the surface-luminance variance the user wants to see (per-voxel sources visibly differ in brightness). On scenes with many emissive sources the temporal-stability of GI may be slightly different (per-source brightness noise). Not a correctness issue; flagging for visual-QA judgment.

### S4. `--vox-web-parity` not exercised this dispatch

The brief noted "if reachable" — `--vox-web-parity` spawns two subprocesses + compares SSIM. Both subprocesses use the same shader, so jitter is symmetric. The SSIM threshold (dissimilarity floor) should still pass. Flagging for the next regression-sweep dispatch to verify.

### S5. The `observe_streaming_perf` system is permanent infrastructure

I left the perf-obs system registered unconditionally (gated by `streaming_mouse_pick_mode`). Future dispatches investigating perf can simply run `--streaming-mouse-pick` and read the per-10-frame perf log; no new wiring needed. The Local-state ring (max 600 deltas) caps memory at ~2.4 KB. Costs nothing when the mode isn't active (system early-returns at the first `if`).

If the orchestrator decides this is gate-pollution and wants the system removed after the perf-fix follow-up, the removal is mechanical (`e2e/mod.rs:308` and the perf-obs section of `streaming_mouse_pick.rs`).

### S6. The first cut at amp=0.12 produced FAILING streaming-mouse-pick in 1/3 runs

I caught this mid-dispatch by running 3x. Per the `feedback-multiple-runs-rule-out-false-positives` memory, the right play was to widen to 5x at the reduced amp; that's what I did. But this is a fragile gate-floor — the brief noted "their floors may need adjustment", and at this point we've already burned the tuning budget on the jitter rather than the floor. A future dispatch could either:
- Lower the streaming-mouse-pick floor to 6.0 (and bring amp back to 0.12 for stronger SSIM driving)
- Change the gate metric to region-mean Δ (which averages jitter out)
- Keep current state and treat the floor as load-bearing safety margin

I picked option 3 (current state) for this dispatch — minimal surface, all gates green.

### S7. Brief item A's "no clap" instruction was followed but cost +119 LOC

The three knob parsers (`parse_streaming_knob_u32` / `_i32` / `_f32`) are ~30 LOC each because Rust's `FromStr` doesn't generalise over numeric types nicely without a trait bound dance. With `clap` derive this would be ~5 lines of `#[arg(long)]`-decorated struct fields. The faithful-port rule (binding on CLI shape per `01-context.md` § 6 "Not approved: CLI surface stay with main's inline if-ladder pattern") forced the verbose shape — flagging for any future dispatch that revisits CLI surface to weigh the SSoT consolidation against the surface-stability constraint.

### S8. The `naadf_first_hit` + `naadf_global_illum` jitter introduces a tiny redundant hash recomputation across the two shaders

`calc_first_hit` computes the jitter for the primary hit; `calc_global_illum` computes it AGAIN for secondary hits at the same primary surface. They get slightly different jitters (different `voxel_pos` because the secondary ray bounce ends elsewhere). Architecturally clean — each shader hashes its own hit voxel. But if a future dispatch optimises this, the jitter is a candidate to compute once per primary hit and reuse for all secondary bounces by storing it in the G-buffer; that would save N-1 hashes per pixel where N is the secondary-ray bounce count. Sub-millisecond cost either way; flagging only as a known optimisation surface.

### S9. Cross-cutting flag for next dispatch

The next orchestrator dispatch should ALMOST CERTAINLY be a `diagnose-first` agent on the perf-obs finding (S1). The bi-modal 1-fps cadence + 1.7-second single-frame hitches + render_cpu_total ≤ 0.08ms is a sharp signal — the slow stage is identifiable with main-world / extract-stage instrumentation. Routing options:
- `/diagnose-first` (preferred — methodology forces observation-before-fix)
- `/refactor` (if mechanism is foundation-rot, e.g. the per-admission readback architecturally needs to be off-hot-path)
- direct `general-purpose` impl agent (only if the orchestrator already has a confident hypothesis)

The brief's hard rule blocked me from picking. Surfacing the finding; orchestrator routes.

### S10. The brush 4× change permanently alters the `--oasis-edit-visual` PNGs

`target/e2e-screenshots/oasis_edit_before.png` and `oasis_edit_after.png` are now the radius-120 versions. Any future regression sweep comparing to historical PNGs will see a much bigger erase. The PNGs are output-only (not committed); no checked-in baseline to update.

### S11. Subjective — this dispatch was wider than tall

Four orthogonal items in one brief is unusual; the coupling justification was "all visual-QA infrastructure / perf-investigation". In practice they ARE independent — items A/B/C are 5-LOC-each changes; item D is observation. The coupling didn't introduce scope creep, but item B's regression sweep across SSIM gates expanded the verification surface significantly. If a future dispatch is similarly multi-concern, suggest pre-loading the regression scope explicitly (e.g. "item B requires N runs each of these M gates").

---

**END OF 3d-tail IMPL LOG.**

Items A (streaming CLI) + B (color jitter) + C (brush 4×) landed cleanly with all gates green. Item D (perf observation) produced the load-bearing finding for the next dispatch: cold-start 1-fps hitches are OUTSIDE the per-frame render graph; bi-modal cadence consistent with per-admission readback batching but mechanism diagnosis is the orchestrator's call. Next dispatch: `/diagnose-first` on the perf-obs finding OR Phase 4 regression sweep — orchestrator's pick.
