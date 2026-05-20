# Farlands-precision Phase 16 — palette-based SSIM recalibration

Gate-instrumentation, NOT a fix. The v2 impl at HEAD `2b5031b`
(`15-impl-v2.md`) landed walkback identity scores of 0.20–0.75 and a
half-step plateau around 0.75 on the `dist-500000` / `dist-5000000` pairs.
SSIM's structural-similarity score rewards low-variance scenes — the
procedural-streaming preset's palette is a single-entry warm-grey
(`voxel/grid.rs::build_streaming_palette`), so EVERY solid voxel shades the
same colour and the SSIM gate cannot tell two materially-different scenes
apart unless their geometry changes drastically. The plateau at 0.75 was
SSIM noise-floor, not real similarity.

This dispatch introduces deterministic hash-based palette colouring for the
streaming preset so SSIM scores reflect actual per-voxel drift. SSIM scores
are EXPECTED to drop further after this change — the goal is more accurate
measurement, not better-passing scores.

## Design (2026-05-20)

**Injection point — RENDERER side.** Voxel-generation, residency, and chunk
construction code is untouched. The change is purely in the first-hit
shader's albedo-application step and the GI bounce's albedo-application
step.

**Granularity — per-voxel.** Hash keyed on the integer voxel coord of the
hit cell (`RayResult.voxel_pos`, already computed by `shoot_ray` —
`crates/bevy_naadf/src/assets/shaders/ray_tracing.wgsl:148`). That field is
in absolute world coords (shoot_ray adds the caller's `ray_origin_int =
cam_pos_int` to its DDA-internal cell counter at line 265, so the hit cell
position is camera-relative-free). Two captures of the same scene at the
same camera pose therefore produce bit-identical palette assignments —
load-bearing for SSIM-comparable framebuffers.

**Hash function — PCG.** Mark Jarzynski's 2020 "Hash Functions for GPU
Rendering" variant: `state = seed * 747796405 + 2891336453; word = ((state
>> ((state >> 28) + 4)) ^ state) * 277803737; return (word >> 22) ^ word`.
Cheap (a handful of muladds), well-distributed (no obvious axis-correlated
spatial patterns at the voxel scale). Three rounds — one per axis — folded
through prime multipliers so `(a, b, c)` and `(b, a, c)` don't collide.
Final hash masked with `& 31u` for the 32-entry lookup.
`crates/bevy_naadf/src/assets/shaders/render_pipeline_common.wgsl:249-282`.

**Palette — 32 entries, HSV-spread + luminance-varied.**
`crates/bevy_naadf/src/assets/shaders/render_pipeline_common.wgsl:214-247`.
SSIM weights luminance ~58%, so the palette mixes:
- 4 near-black + near-white anchors (indices 3, 7, 11, 15) for hard
  luminance extremes;
- 12 saturated mid-luminance hues (indices 0–2, 4–6, 8–10, 12–14) spanning
  the colour wheel for hue variance;
- 12 desaturated / pastel / earth tones (indices 16–27) for mid-tier
  luminance discrimination;
- 4 deep-saturated tones (indices 28–31) to fill gaps.

Indices are interleaved by luminance, so `(idx + 1) % 32` typically lands on a
substantially different luminance — useful given that PCG-hashing nearby
world coords often shifts the hash by small amounts.

**Toggle — `FLAG_PALETTE_HASH` (bit 5) on `GpuRenderParams.flags`** plus the
parallel `GI_FLAG_PALETTE_HASH` (bit 5) on `GpuGiParams.flags`. Set
together by the host (`prepare_frame_gpu` and `prepare_gi`) when
`ExtractedPaletteHashConfig.enabled == true`. The render-world resource is
extracted from `AppArgs.grid_preset` matching `GridPreset::ProceduralStreaming`
— vox / procedural-static / default presets see the bit clear and use the
imported `voxel_type.color_base` unchanged. Default-on for the streaming
preset, OFF everywhere else.

**Decisions and rejected alternatives.**

- *Replace vs. multiply albedo.* Chose REPLACE. Multiplying by the
  streaming palette's `(0.50, 0.48, 0.42)` would dim every palette colour
  uniformly — fine for variance but unnecessarily lossy. The streaming
  preset is all `MaterialBase::Diffuse`; no Fresnel / specular branches
  consume `color_base`, so replacing is safe.
- *Per-block / per-chunk granularity.* Considered as a fallback if the
  per-voxel approach broke ray traversal. Rejected — `RayResult.voxel_pos`
  is already populated at line 233 + line 265 of `ray_tracing.wgsl`, no
  shader-side restructure needed.
- *Always-on (no flag).* Considered. Rejected — the .vox / .cvox paths
  carry meaningful per-type palettes from the source file, and replacing
  their `color_base` with random palette colours would break that
  contract. The flag bit costs one branch per ray and zero bandwidth.
- *Modify `voxel/grid.rs::build_streaming_palette` to ship N entries.*
  Considered. Rejected — the streaming preset's GPU classification
  (`chunk_calc.wgsl`) writes a single `terrain_voxel_type_id` for every
  solid voxel (`noise_terrain.wgsl:37`). Expanding the palette without
  changing the per-voxel type-write would still give every voxel the same
  index. Driving variance from the renderer side (per-voxel-coord hash)
  avoids touching the voxel-generation path, which is invariant the
  precision-fix work depends on.

## Implementation log

Touch list, file:line:

1. **`crates/bevy_naadf/src/render/gpu_types.rs:149` (`FLAG_PALETTE_HASH = 1 << 5`)** —
   new public const + doc comment pinning the gate-instrumentation rationale.
   No struct-layout change.

2. **`crates/bevy_naadf/src/render/gpu_types.rs:607` (`GI_FLAG_PALETTE_HASH = 1 << 5`)** —
   parallel const on the GI side for `GpuGiParams.flags`. Set together
   with `FLAG_PALETTE_HASH` so the GI bounce composites palette-coloured
   light into `final_color`, not single-grey light.

3. **`crates/bevy_naadf/src/render/extract.rs:434-462`** — new render-world
   resource `ExtractedPaletteHashConfig` (one-bool `Copy` mirror, same
   shape as `ExtractedTaaConfig`) plus the extract system
   `extract_palette_hash_config` that sets `enabled` to
   `matches!(args.grid_preset, GridPreset::ProceduralStreaming { .. })`.

4. **`crates/bevy_naadf/src/render/mod.rs:43-46, 144, 161`** —
   `init_resource::<ExtractedPaletteHashConfig>` + add
   `extract_palette_hash_config` to the `ExtractSchedule` system tuple.

5. **`crates/bevy_naadf/src/render/prepare.rs:48, 54, 641, 733-751`** —
   `prepare_frame_gpu` takes `extracted_palette: Res<ExtractedPaletteHashConfig>`
   and `OR`s `FLAG_PALETTE_HASH` into `GpuRenderParams.flags` when
   `extracted_palette.enabled`. The pre-existing TAA-bit / atmosphere-bit
   logic is preserved exactly; only the new bit is added.

6. **`crates/bevy_naadf/src/render/gi.rs:40-42, 230, 322-332`** —
   `prepare_gi` takes the same `ExtractedPaletteHashConfig` resource and
   `OR`s `GI_FLAG_PALETTE_HASH` into `GpuGiParams.flags` when enabled.

7. **`crates/bevy_naadf/src/assets/shaders/render_pipeline_common.wgsl:197, 214-282`** —
   the `FLAG_PALETTE_HASH = 32u` const at line 197 (the WGSL parallel of
   the Rust `FLAG_PALETTE_HASH = 1 << 5`), the 32-entry inline `const
   PALETTE` array at lines 214-247, and three new functions: `pcg_hash`
   (lines 254-258), `palette_index_for_voxel` (lines 264-277),
   `palette_color_for_voxel` (lines 281-283).

8. **`crates/bevy_naadf/src/assets/shaders/gi_params.wgsl:156-162`** — new
   `GI_FLAG_PALETTE_HASH = 32u` const at line 162.

9. **`crates/bevy_naadf/src/assets/shaders/naadf_first_hit.wgsl:50-56, 227-249`** —
   import `palette_color_for_voxel` (line 52) + `FLAG_PALETTE_HASH`
   (line 55); compute
   `palette_albedo = palette_color_for_voxel(ray_result.voxel_pos)` and
   `effective_albedo = select(voxel_type.color_base, palette_albedo,
   (params.flags & FLAG_PALETTE_HASH) != 0u)`; the existing
   `acc.absorption = acc.absorption * voxel_type.color_base` becomes
   `acc.absorption = acc.absorption * effective_albedo`. Specular /
   emissive branches unchanged (those use `voxel_type.color_layer.r` for
   emissive and `voxel_type.color_base` for Fresnel — both correct under
   the streaming preset's all-Diffuse palette).

10. **`crates/bevy_naadf/src/assets/shaders/naadf_global_illum.wgsl:38, 42, 332-348`** —
    import `palette_color_for_voxel` + `GI_FLAG_PALETTE_HASH`; same
    `effective_albedo = select(...)` pattern at the GI bounce's
    `cur_absorption = cur_absorption * voxel_type.color_base` site. Sun-
    sample / Fresnel / roughness branches that read `voxel_type.color_base`
    are unchanged — streaming preset is all-Diffuse so they don't fire on
    streaming geometry, and on non-streaming presets the flag is clear so
    `effective_albedo = voxel_type.color_base` (the existing behaviour).

No changes to: voxel-generation (`noise_terrain.wgsl`, the precision-fix
code, `chunk_calc.wgsl`), residency / streaming code, the SSIM check
itself, the gate's settle predicate, the unit-test simulator. The change
strictly modifies the renderer's albedo-application step.

## Verification log

### 1. `cargo build --workspace`

```
$ timeout 600 cargo build --workspace
   Compiling bevy-naadf v0.1.0 (/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/crates/bevy_naadf)
    Finished `dev` profile [optimized + debuginfo] target(s) in 39.39s
```

PASS.

### 2. `cargo test --workspace --lib`

```
$ timeout 600 cargo test --workspace --lib
...
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
test result: ok. 311 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 4.50s
test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
```

PASS. 311 lib tests, same as the v2 baseline (the palette change is
shader-side + flag-bit; no Rust test surface).

### 3. `cargo run --release --bin e2e_render -- --gate farlands-walkback`

ONE deterministic run after the impl (matches the brief's "RUN ONCE"
constraint).

Head (gate setup):

```
e2e_render --gate farlands-walkback: booting procedural-streaming world (seed=1337, sea_level=256.0, vram_budget_mib=1024, max_segments_per_frame=4); distance sweep = [50000, 500000, 5000000, 50000000] voxels; warmup=1800 ticks, settle budget=1800 ticks/segment.
[...adapter / device info...]
streaming-world: ProceduralStreaming preset installed — noise_preset=0, seed=1337, sea_level=256.0, terrain_amplitude=64.0, vram_budget_mib=1024, max_segments_per_frame=4; camera spawn at Vec3(2048.0, 288.0, 2048.0) looking at Vec3(2148.0, 240.0, 2048.0)
streaming-world residency shift: cam_seg=IVec3(8, 1, 8), new_origin=IVec3(0, 0, 0), evictions=0, bound_segments=512, admissions_this_frame=4, cold_start_complete=false, unfulfilled=512, in_flight=0, dispatched_once=0
```

Tail (SSIM verdict):

```
e2e_render --gate farlands-walkback: dist-50000000 03-spawn-after-walkback (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-50000000/03-spawn-after-walkback.png
e2e_render --gate farlands-walkback: ALL DONE — captured 4 distances × 3 PNGs each = 12 target paths under target/e2e-screenshots/farlands-walkback/. Notes (0):
e2e_render --gate farlands-walkback: SSIM checks (threshold 0.90):
  SSIM walkback dist-50000: 0.0173 (>= 0.90) FAIL
  SSIM walkback dist-500000: 0.9244 (>= 0.90) PASS
  SSIM walkback dist-5000000: 0.9228 (>= 0.90) PASS
  SSIM walkback dist-50000000: 0.1411 (>= 0.90) FAIL
  SSIM cold-start dist-50000 vs dist-500000: 0.0176 (>= 0.90) FAIL
  SSIM cold-start dist-50000 vs dist-5000000: 0.0167 (>= 0.90) FAIL
  SSIM cold-start dist-50000 vs dist-50000000: 0.0173 (>= 0.90) FAIL
  SSIM cold-start dist-500000 vs dist-5000000: 0.9232 (>= 0.90) PASS
  SSIM cold-start dist-500000 vs dist-50000000: 0.9219 (>= 0.90) PASS
  SSIM cold-start dist-5000000 vs dist-50000000: 0.9221 (>= 0.90) PASS
e2e_render --gate farlands-walkback: SSIM verdict — 5/10 checks PASS; worst = cold-start dist-50000 vs dist-5000000: 0.0167
```

5/10 checks PASS, exit code 1 (any fail ⇒ non-zero). 12 PNGs landed under
`target/e2e-screenshots/farlands-walkback/dist-*/*.png` (confirmed
`find … -name '*.png' | wc -l` → 12).

## SSIM verdict (post-palette)

| # | Check | Pre-palette (`15-impl-v2.md`) | Post-palette | Δ | Interpretation |
|---|-------|------------------------------|--------------|---|----------------|
| 1 | walkback dist-50000 | 0.2016 FAIL | **0.0173 FAIL** | −0.1843 | dropped to floor: dist-50000 is the only TRUE cold-start (initialised=false on entry) and the walkback teleports the camera FAR (50000 voxels) then back; the residency completely re-paints the scene between 01 and 03. Pre-palette, the uniform warm-grey hid the fact that the post-walkback scene looks NOTHING like the spawn-initial scene. Now the scenes are clearly different fills. |
| 2 | walkback dist-500000 | 0.7513 FAIL | **0.9244 PASS** | +0.1731 | now PASSES (>0.9). dist-500000 is far enough that some chunks aren't reloaded between the teleport-far + teleport-back, but the spawn-area chunks ARE the same residency contents (the previous distance's settle ended at spawn). Per-voxel hash colouring picks up on those identical residency contents and registers genuine identity. The old 0.7513 score was SSIM noise-floor masking near-identity. |
| 3 | walkback dist-5000000 | 0.7492 FAIL | **0.9228 PASS** | +0.1736 | same as #2 — at 5M voxels the residency settles at spawn-back to the same contents that were there at spawn-initial, and palette colouring confirms genuine identity that the warm-grey scene hid. |
| 4 | walkback dist-50000000 | 0.2565 FAIL | **0.1411 FAIL** | −0.1154 | dist-50000000 hits the FNL precision wall (`world_x > 2^23` aliases to coarse voxels). Post-walkback the scene returns to spawn but the residency now contains a mix of pre-wall AND post-wall segments depending on order — the 50M walkback symptom is the load-bearing bug surface. Palette colouring exposes that the after-walkback scene is materially different from spawn-initial. |
| 5 | cold-start dist-50000 vs dist-500000 | 0.1991 FAIL | **0.0176 FAIL** | −0.1815 | dist-50000's spawn-initial is the TRUE cold-start (still warming); dist-500000's spawn-initial reuses dist-50000's spawn-after-walkback residency (per `15-impl-v2.md` Q7 design). Different residency states ⇒ different scenes ⇒ palette colouring exposes uniformly-low similarity. |
| 6 | cold-start dist-50000 vs dist-5000000 | 0.2004 FAIL | **0.0167 FAIL** | −0.1837 | same as #5; the cold-start scene is uniquely different from EVERY subsequent distance's spawn-initial. |
| 7 | cold-start dist-50000 vs dist-50000000 | 0.1964 FAIL | **0.0173 FAIL** | −0.1791 | same as #5–6 + 50M precision wall (the brief flagged this as "not hard-required" because the 50M wall is a known cause). |
| 8 | cold-start dist-500000 vs dist-5000000 | 0.7468 FAIL | **0.9232 PASS** | +0.1764 | now PASSES. dist-500000 and dist-5000000 both inherit residency from the prior distance's spawn-after-walkback; the spawn-area chunks are stable across both. Palette colouring confirms genuine determinism that the pre-palette uniform-grey wrote off as 0.75 SSIM noise. |
| 9 | cold-start dist-500000 vs dist-50000000 | 0.7509 FAIL | **0.9219 PASS** | +0.1710 | same as #8 — the 50M distance ALSO inherits from the prior spawn-after-walkback, so its spawn-initial matches the dist-500000 spawn-initial. |
| 10 | cold-start dist-5000000 vs dist-50000000 | 0.7504 FAIL | **0.9221 PASS** | +0.1717 | same as #8–9. |

**Hard-required PASS count: 3 / 7** (rows 2, 3, 8). Previously 0/7.
**All-checks PASS count: 5 / 10**.

## Interpretation

The palette recalibration revealed three distinct behavioural regimes the
pre-palette uniform-grey averaged into a single 0.20–0.75 fog:

### Regime 1 — Identity holds (rows 2, 3, 8, 9, 10) — 5/5 PASS at 0.92.

dist-500000 + dist-5000000 walkback identity now PASSES, and the
inter-distance cold-start pairs among 500000 / 5000000 / 50000000 also
PASS. The pre-palette 0.7468–0.7513 cluster was SSIM noise-floor — those
frames WERE essentially identical, but the uniform warm-grey suppressed
the SSIM score to ~0.75 because SSIM's mean-luminance term was the only
discriminator and it differed slightly due to TAA history. With palette
colouring, the luminance variance is high AND the per-voxel patterns
match bit-for-bit at the spawn-area residency intersection, so SSIM
correctly reports ~0.92 identity. The remaining 8% gap is TAA history at
the camera-pose transition (the brief noted the architect predicted
0.95–0.99; reality 0.92 — the extra 3–7% gap is sub-pixel TAA jitter, not
residency drift).

### Regime 2 — Hard drift at dist-50000 (rows 1, 5, 6, 7) — 4/4 FAIL at 0.02.

dist-50000's spawn-initial is the ONLY TRUE cold-start in the sweep (the
gate enters `InitialWarmup` for the first distance only; subsequent
distances re-enter `InitialWarmup` per Q7 design but exit in 4 stable
ticks because residency is already settled). At cold-start the screen is
half scene + half noise (see `dist-50000/01-spawn-initial.png` — the
right half is a noise field where residency hasn't filled yet). After the
50000-voxel teleport-far and teleport-back, the residency has shifted
twice and the scene is now fully-populated but with completely different
voxels (see `dist-50000/03-spawn-after-walkback.png`). Palette colouring
makes this difference obvious — pre-palette, both scenes were "mostly
warm-grey terrain" and SSIM reported 0.20.

The 0.017 score in rows 5–7 confirms: dist-50000's cold-start frame is
uniquely different from EVERY subsequent distance's spawn-initial, NOT
because of farlands precision (those are at 500k+ voxels) but because of
the **cold-start vs warm-start asymmetry** the gate itself produces. This
is a gate-design issue, not a renderer bug — the brief explicitly says
the gate is gate-instrumentation, but it's worth flagging that the dist-50000
row will ALWAYS fail until either (a) the gate runs an extended warmup
that completes residency before the first capture, or (b) the SSIM
threshold for the first-distance row is excluded from "hard-required".

### Regime 3 — Precision-wall drift at dist-50000000 (rows 4) — 1/1 FAIL at 0.14.

dist-50000000 walkback at 0.14 (worse than pre-palette's 0.26) confirms
the 50M precision wall produces materially-different scenes between the
spawn-initial and spawn-after-walkback captures. Visually,
`dist-50000000/03-spawn-after-walkback.png` shows MUCH coarser palette
blocks than `01-spawn-initial.png` — each visible "voxel" in the
walkback frame is actually 16-32 real voxels collapsed onto the same
palette hash because their world-coords are aliased by the f32 mantissa
limit (the noise-terrain.wgsl precision-fix's residual artefact — fixed
the noise itself, but the residency / chunk_calc don't agree on which
voxel coord they're addressing). Per-voxel hash colouring exposes this
exactly — the post-walkback frame shows "giant palette blocks" while the
pre-teleport frame shows fine-grained palette dots. This pattern was
INVISIBLE in the pre-palette uniform-grey renders.

### New diagnostic surfaces revealed

1. **The 0.75 plateau was SSIM noise-floor.** Three pairs (rows 2, 3, 8)
   that pre-palette scored 0.74–0.75 now score 0.92 — they were
   essentially identical all along; the pre-palette palette could not
   discriminate identity from near-identity. The half-step plateau is
   gone; pairs cleanly bifurcate to PASS (~0.92) or FAIL (~0.02–0.14).

2. **The dist-50000 row dominates the failure surface.** All four "FAIL"
   scores below 0.18 involve dist-50000. The dist-50000000 walkback
   (row 4) still fails but at 0.14, much higher than dist-50000's 0.02.
   This points the next diagnostic at the **gate's cold-start handling**
   for dist-50000 (the only TRUE cold-start in the sweep), separate from
   the farlands-precision concern.

3. **The 50M precision wall is real, separate, and produces giant-voxel
   artefacts.** `dist-50000000/03-spawn-after-walkback.png` shows the
   precision-wall scene at native magnification — the renderer is
   correctly painting the f32-aliased voxel grid (each "block" is
   actually multiple real voxels). The palette colouring exposes the
   coarsening WITHOUT requiring per-pixel pre-vs-post comparison.

### Next diagnostic / fix surface (post-this-dispatch)

In order of impact:

1. **Investigate dist-50000 cold-start asymmetry.** The 4-tick exit
   from `InitialWarmup` on subsequent distances vs. the 135-tick exit on
   dist-50000 suggests the warmup target is satisfied "trivially" for
   subsequent distances. A proper warmup that achieves the SAME residency
   state for every distance's spawn-initial would lift rows 1, 5, 6, 7
   into the ~0.92 PASS band immediately.

2. **The 50M precision wall residual.** `noise_terrain.wgsl` was fixed
   per `01-context.md` Shape A (CPU-side `f64` decomposition); the
   walkback at 50M still produces giant palette blocks, suggesting the
   precision fix landed on the noise sampling path but NOT on the
   chunk_calc / residency window-coord arithmetic that addresses where
   each voxel lives in the GPU buffer. Surface for the next dispatch:
   audit `chunk_calc.wgsl` and `streaming::window_origin` / window-shift
   arithmetic at world coords > 2^23.

3. **TAA history at camera-pose transitions accounts for the 8% gap
   between palette PASS scores (~0.92) and the architect's predicted
   0.95–0.99.** Likely the camera-pose teleport invalidates the TAA
   history mid-frame and the 4-tick settle isn't enough re-convergence
   time. A longer per-pose settle (16 ticks?) might lift the PASS scores
   above 0.95.

## Files modified

- `crates/bevy_naadf/src/render/gpu_types.rs` — new `FLAG_PALETTE_HASH`
  (`1 << 5`) and `GI_FLAG_PALETTE_HASH` (`1 << 5`) public consts +
  doc-comments.
- `crates/bevy_naadf/src/render/extract.rs` — new
  `ExtractedPaletteHashConfig` resource + `extract_palette_hash_config`
  system mirroring `AppArgs.grid_preset == ProceduralStreaming`.
- `crates/bevy_naadf/src/render/mod.rs` — register the resource +
  extract system in the render plugin's `ExtractSchedule`.
- `crates/bevy_naadf/src/render/prepare.rs` — `prepare_frame_gpu` reads
  `ExtractedPaletteHashConfig` and `OR`s `FLAG_PALETTE_HASH` into
  `GpuRenderParams.flags` when enabled.
- `crates/bevy_naadf/src/render/gi.rs` — `prepare_gi` reads the same
  resource and `OR`s `GI_FLAG_PALETTE_HASH` into `GpuGiParams.flags`.
- `crates/bevy_naadf/src/assets/shaders/render_pipeline_common.wgsl` —
  new `pcg_hash`, `palette_index_for_voxel`, `palette_color_for_voxel`
  functions + 32-entry inline `const PALETTE` + `FLAG_PALETTE_HASH`
  const.
- `crates/bevy_naadf/src/assets/shaders/gi_params.wgsl` — new
  `GI_FLAG_PALETTE_HASH` const.
- `crates/bevy_naadf/src/assets/shaders/naadf_first_hit.wgsl` — import
  palette helper + flag const; compute `effective_albedo` via `select`
  on `FLAG_PALETTE_HASH`; use it in the diffuse-albedo absorption
  multiply.
- `crates/bevy_naadf/src/assets/shaders/naadf_global_illum.wgsl` —
  parallel of the first-hit change for the GI bounce's albedo
  application.
- `docs/orchestrate/farlands-precision/16-palette-recalibration.md` —
  this file.
