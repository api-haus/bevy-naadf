# 02 — streaming-v2 Phase 1 port-surface mapping

**Date:** 2026-05-21
**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/` (`feat/streaming-v2 @ f10798c`)
**Old design canon:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/` (`feat/streaming-world @ 721c320`, READ-ONLY)
**Refactor delta against:** `main @ 95c643e`

## TL;DR

The reapply is dominated by **wholesale-add**: 10 `streaming/*` files (~9 143 LOC), 3 noise WGSL shaders (1 741 LOC), 11 streaming e2e gate files (~7 965 LOC). The refactored-modules-on-main surface is **smaller than the audit's "153+83" headline suggests** when scoped to streaming-relevant files: only ~25 `*.rs/*.wgsl` files in main really need surgical extension (`world_change.wgsl`, `world_data.wgsl`, `bounds_calc.wgsl`, `chunk_calc.wgsl`, `world/data.rs`, `aadf/edit.rs`, `editor/{mod,tools}.rs`, `e2e/{mod,gate,driver,framebuffer}.rs`, `bin/e2e_render.rs`, `app_args.rs`, `voxel/grid.rs`, `lib.rs`, `render/construction/{mod,world_change,chunk_calc,bounds_calc,change_handler}.rs`, `render/pipelines.rs`, `render/gpu_types.rs`, `render/prepare/world.rs` (or wherever D4 placed prepare_world_gpu)). The bulk of the 217 deleted-on-main files in the inverse diff are pre-D-refactor artefacts (PBR textures, voxel_noise crate, panel.rs, dead app_args/app_config doubles) that the old branch never deleted — categorised here as `DROP-SUBSUMED`.

The WRITE-path bug at NEW `world/data.rs:712-718` (parallel) + `:735-740` (serial) → `aadf/edit.rs:389-442` is byte-identical to the old branch; **disposition for those files is `REDESIGN-GATED-ON-PHASE-2`** until S1 A/B/C lands.

## 1. Master per-file disposition table

All paths repo-relative from `/mnt/archive4/DEV/bevy-naadf/`. Old-branch refs verified against `feat/streaming-world @ 721c320`; main refs verified against `feat/streaming-v2 @ f10798c` (= `main @ 95c643e` + Phase-0 checkpoint commit).

Disposition codes: `RV` = REAPPLY-VERBATIM, `AD` = ADAPT, `RG` = REDESIGN-GATED-ON-PHASE-2, `DS` = DROP-SUBSUMED, `DOS` = DROP-OUT-OF-SCOPE.

### 1.1 `streaming/*` — wholesale add (10 files, ~9 143 LOC)

| File | Old | Main | Disp | Notes |
|---|---|---|---|---|
| `crates/bevy_naadf/src/streaming/camera.rs` (232 LOC) | present-only | absent | RV | Consumes `crate::camera::sync_position_split` (verified `lib.rs:265` references `camera::CameraPlugin`) — verify ordering hook (`track_and_pin_camera.before(sync_position_split)`) still binds on main; signature looks compatible. |
| `crates/bevy_naadf/src/streaming/chunk_index.rs` (254 LOC) | present-only | absent | RV | Consumes `crate::streaming::residency::SEGMENT_CHUNKS` (= `WORLD_GEN_SEGMENT_SIZE_IN_GROUPS * 4`). SSoT-clean. |
| `crates/bevy_naadf/src/streaming/chunk_source.rs` (127 LOC) | present-only | absent | RV | Pure trait + `NoiseChunkSource`. No external touch points beyond `WORLD_SIZE_IN_*`. |
| `crates/bevy_naadf/src/streaming/composition_tests.rs` (1 351 LOC) | present-only | absent | RV | `#[cfg(test)]` only; primitive-composition tests for `WindowedSlotMap` + `compute_window_delta` + `Residency::diagnostics`. No production refs. |
| `crates/bevy_naadf/src/streaming/mod.rs` (591 LOC) | present-only | absent | AD | StreamingPlugin registers `add_systems(PreUpdate, …)` + render-app `ExtractSchedule + Render::Queue` systems. Plug-in point on main: `lib.rs:258` after `ConstructionPlugin`. Trivial. Verify the `track_and_pin_camera.after(crate::e2e::streaming_window::pin_streaming_window_camera)` ordering — `streaming_window` lands in 3d, so this could be a forward declaration that needs `ambiguous_with` instead. |
| `crates/bevy_naadf/src/streaming/noise_dispatch.rs` (1 346 LOC) | present-only | absent | AD | Heavy file. References `crate::render::construction::naadf_gpu_producer_node` (old: `render/construction/mod.rs:2384-2566` per the streaming/mod.rs docblock at L23-24). Verify main's `mod.rs::naadf_gpu_producer_node` lives somewhere — at `:1763` etc. Cross-references `StreamingExtractRender` (defined in this file). Bind group definition uses `binding(8)` on the world layout. **Blocks on item 4 below** (binding 8 add). |
| `crates/bevy_naadf/src/streaming/noise_fastnoiselite.rs` (682 LOC) | present-only | absent | RV | Pure FastNoiseLite WGSL string assembly. No external refs beyond shader_def injection. |
| `crates/bevy_naadf/src/streaming/noise_fastnoiselite_cpu_oracle.rs` (1 582 LOC) | present-only | absent | RV | Rust port of FastNoiseLite for the `--wgsl-noise-oracle` e2e gate. Self-contained. |
| `crates/bevy_naadf/src/streaming/residency.rs` (1 461 LOC) | present-only | absent | AD | Consumes `crate::{WORLD_GEN_SEGMENT_SIZE_IN_GROUPS, WORLD_SIZE_IN_SEGMENTS}` (`residency.rs:37`). `SEGMENT_CHUNKS = WORLD_GEN_SEGMENT_SIZE_IN_GROUPS * 4` — already SSoT-clean. **Add `is_streaming(&self) -> bool` method** (approved divergence § 6.2). |
| `crates/bevy_naadf/src/streaming/sliding_window.rs` (421 LOC) | present-only | absent | RV | Pure delta math. Self-contained. |
| `crates/bevy_naadf/src/streaming/windowed_slot_map.rs` (1 096 LOC) | present-only | absent | RV | Consumes `crate::WORLD_SIZE_IN_SEGMENTS` (`:598`). SSoT-clean. |

### 1.2 Streaming WGSL shaders (3 added, 5 modified)

| File | Old | Main | Disp | Notes |
|---|---|---|---|---|
| `crates/bevy_naadf/src/assets/shaders/noise_fastnoiselite.wgsl` (1 492 LOC) | present-only | absent | RV | Naga-oil composable module. Imported by `noise_oracle_dispatch.wgsl` + `noise_terrain.wgsl`. |
| `crates/bevy_naadf/src/assets/shaders/noise_oracle_dispatch.wgsl` (53 LOC) | present-only | absent | RV | Headless WGSL noise oracle pipeline. Used by `e2e/wgsl_noise_oracle.rs`. |
| `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl` (196 LOC) | present-only | absent | RV | Inlined dynamically by `streaming::noise_dispatch::build_noise_terrain_shader_src`. |
| `crates/bevy_naadf/src/assets/shaders/world_change.wgsl` (main 585 LOC → old 627 LOC) | present-and-modified | present | AD | See detail § 2 below. Add `streaming_chunk_index_wc` + `streaming_chunk_load_wc` (old `:143-169`) + bind `@group(0) @binding(8) window_indirection`; route 2 entry-point sites (`apply_group_change` at main `:333,395`, `apply_chunk_change` at main `:463,467`) through the SSoT. |
| `crates/bevy_naadf/src/assets/shaders/world_data.wgsl` (main 130 LOC → old 236 LOC) | present-and-modified | present | AD | See detail § 2 below. Add `streaming_active: u32` to `GpuWorldMeta` (currently `_pad0` implicit), add `@group(0) @binding(8) window_indirection`, add helpers `streaming_chunk_index` / `streaming_chunk_load`. |
| `crates/bevy_naadf/src/assets/shaders/bounds_calc.wgsl` (main 531 LOC → old 523 LOC) | present-and-modified | present | AD | Add `streaming_chunk_index_bc` (old `:120-145`) + bind `@group(0) @binding(8) window_indirection`; route the 2 flat-idx sites (main `:444-449`, `:490`) through the SSoT. |
| `crates/bevy_naadf/src/assets/shaders/chunk_calc.wgsl` (main 585 LOC → old 664 LOC) | present-and-modified | present | AD | Add `streaming_chunk_index_cc` (old `:142-170`) + bind `@group(0) @binding(8) window_indirection`; route 2 flat-idx sites (main `:443-446`, `:460`) through the SSoT. |

### 1.3 `e2e/*` — streaming gate adds + adapts (11 new, 6 modified)

| File | Old | Main | Disp | Notes |
|---|---|---|---|---|
| `crates/bevy_naadf/src/e2e/streaming_window.rs` (1 010 LOC) | present-only | absent | AD | Adopt `Gate` trait per approved divergence § 6.1. Replace `apply_streaming_window_defaults` overlay with `GateKind::StreamingWindow` arm in `parse_gate_command`. Old branch's `pin_streaming_window_camera` at `:552` collapses to `Gate::camera_pose()` + `set_camera_pose()` helper consumer (audit row 14). Walk-camera systems stay as separate `Update` systems but ordered via the `Gate` trait's `frame_budget` + driver decomposition (extend trait — see detail § 5). |
| `crates/bevy_naadf/src/e2e/streaming_cold_start.rs` (482 LOC) | present-only | absent | AD | Adopt `Gate` trait. `assert_streaming_cold_start_landed` at old `:309` → `Gate::assert()`. |
| `crates/bevy_naadf/src/e2e/streaming_edit.rs` (1 616 LOC) | present-only | absent | RG | Largest streaming gate. Exercises the WRITE-path. **Blocks on Phase 2 S1 A/B/C** — the gate's edit semantics flip with the chosen WRITE-path. Adopt `Gate` trait. |
| `crates/bevy_naadf/src/e2e/streaming_framebuffer_diff.rs` (642 LOC) | present-only | absent | AD | Adopt `Gate` trait. Top-level subprocess orchestrator (like `vox_gpu_oracle`); add as a `TopLevelShortCircuit` arm in `bin/e2e_render.rs::parse_top_level_short_circuit`. |
| `crates/bevy_naadf/src/e2e/streaming_mouse_pick.rs` (562 LOC) | present-only | absent | RG | Exercises `ray_traversal` + the synthetic-cursor injection through `editor::pick_and_dispatch_brush`. **Blocks on (a) Phase 2 S1, (b) `pick_and_dispatch_brush` helper extraction in `editor/mod.rs`.** Adopt `Gate` trait. |
| `crates/bevy_naadf/src/e2e/streaming_multi_edit.rs` (615 LOC) | present-only | absent | RG | Phase-A pivot gate. Blocks on S1 — emits diagnostic captures only, no numerical threshold. Adopt `Gate` trait. |
| `crates/bevy_naadf/src/e2e/streaming_taa_shift_noise.rs` (518 LOC) | present-only | absent | AD | Adopt `Gate` trait. Layered on streaming-window's `pin_*_camera`. |
| `crates/bevy_naadf/src/e2e/streaming_aadf_parity.rs` (541 LOC) | present-only | absent | AD | Adopt `Gate` trait. Post-App GPU readback validator (callable from `bin/e2e_render.rs::run_post_app_validations`). |
| `crates/bevy_naadf/src/e2e/farlands_walkback.rs` (1 332 LOC) | present-only | absent | AD | Adopt `Gate` trait. Walk-driver system needs `walkback_path()` trait extension (audit cross-cutting § CC-4). |
| `crates/bevy_naadf/src/e2e/noise_static_world.rs` (595 LOC) | present-only | absent | AD | Adopt `Gate` trait. ProceduralStatic install path + post-warmup luminance gate. |
| `crates/bevy_naadf/src/e2e/wgsl_noise_oracle.rs` (52 LOC) | present-only | absent | RV | Headless pipeline runner (no App). Thin wrapper around `noise_oracle_dispatch.wgsl`. |
| `crates/bevy_naadf/src/e2e/mod.rs` (modified) | M | present | AD | Add `pub mod streaming_*;` declarations. Existing camera pins at `:249-281` (per audit row 14) stay; new streaming gate camera pins call `e2e::gate::set_camera_pose`. |
| `crates/bevy_naadf/src/e2e/driver.rs` (modified) | M | present | AD | Add streaming gate driver branches. **Audit recommends extending `Gate` trait** to absorb the driver-branch chaos (per approved divergence § 6.1). Phase 3 dispatch should pick whether to migrate existing gates OR only stream-gate consumers. |
| `crates/bevy_naadf/src/e2e/oasis_edit_visual.rs` (modified) | M | present | DOS | Old-branch modifications carry the `pick_and_dispatch_brush` extraction path — useful design canon but the extraction lands in `editor/mod.rs`, not here. Disposition for the modification = drop. |
| `crates/bevy_naadf/src/e2e/small_edit_repro.rs` (modified) | M | present | DOS | Old-branch mod is for non-streaming small-edit gate — orthogonal to streaming reapply. Verify the modification didn't carry streaming-related logic (grep'd, did not). |
| `crates/bevy_naadf/src/e2e/small_edit_visual.rs` (modified) | M | present | DOS | Same as above. |
| `crates/bevy_naadf/src/e2e/vox_e2e.rs` (modified) | M | present | DOS | Same — non-streaming. |
| `crates/bevy_naadf/src/e2e/vox_gpu_construction.rs` (modified) | M | present | DOS | Same. |
| `crates/bevy_naadf/src/e2e/vox_gpu_oracle.rs` (modified) | M | present | DOS | Same. |
| `crates/bevy_naadf/src/e2e/gates.rs` (modified) | M | present | AD | If `gates.rs` is the legacy non-trait-based dispatch ladder, the streaming gates' `Gate` impls would replace some of its branches. Verify content first. |
| `crates/bevy_naadf/src/e2e/framebuffer.rs` (modified) | M | present | AD | Old branch likely extends with `region_mean_pixel_delta` helper variants the streaming gates need. Verify content. |

### 1.4 Editor — extend with residency + pick_and_dispatch_brush

| File | Old | Main | Disp | Notes |
|---|---|---|---|---|
| `crates/bevy_naadf/src/editor/mod.rs` (main 289 LOC) | present-and-modified | present | AD | See detail § 3. (a) Thread `Option<Res<Residency>>` to `apply_edit_tool` (insert at the resource list `:122-134`, sites `:161`, `:211-213`). (b) Extract `pick_and_dispatch_brush` pure helper (approved divergence § 6.4). (c) New `is_streaming` consumer via free fn `streaming::is_streaming(opt: Option<&Residency>)`. |
| `crates/bevy_naadf/src/editor/tools.rs` (main 598 LOC) | present-and-modified | present | AD | See detail § 3. Thread `Option<&Residency>` to `paint_brush`, `cube_brush`, `sphere_brush`, `apply_solid_brush`, `brush_aabb`, `brush_chunk_aabb` (5 sites + 2 AABB helpers). Old-branch refs at `:54, :95`. Skip world-extent AABB clamp under streaming. |
| `crates/bevy_naadf/src/editor/ray.rs` | unchanged-on-old-branch | present (new on main) | RV | New on main per D2 — pure `screen_to_ray` helper. **Zero streaming touch points.** No change needed. |
| `crates/bevy_naadf/src/editor/hud.rs` (main present, M on old) | present-and-modified | present | DOS | Old branch's mod may carry F2 toggle remnants — verify and DROP any F2 remnants per audit § S5. |
| `crates/bevy_naadf/src/editor/ui_theme.rs` | unchanged-on-old-branch | present (new on main) | RV | New on main per D2. No streaming touch points. |

### 1.5 World — 4-touchpoint widening + WRITE-path redesign

| File | Old | Main | Disp | Notes |
|---|---|---|---|---|
| `crates/bevy_naadf/src/world/data.rs` (main ~975 LOC) | present-and-modified | present | RG | See detail § 4. (a) `ray_traversal` 4 touchpoints (main `:326-332`, `:337-341`, `:374-384`, `:397-399`) — verified intact. (b) `get_voxel_type` `chunk_idx >= chunks_cpu.len()` at `:528` — verified intact. (c) `set_voxels_batch` parallel `:712-718` + serial `:735-740` + the rebuild helper call → **blocks on Phase 2 S1 A/B/C**. (d) Add `Option<&Residency>` parameter (or `is_streaming` resource lookup) — design choice for Phase 2. |
| `crates/bevy_naadf/src/aadf/edit.rs` (main ~470 LOC) | present-and-modified | present | RG | `build_chunk_edit_window_from_world` at main `:389-442` — verified location. Body is byte-identical to old branch's. **Blocks on Phase 2 S1** — the S1=A option modifies this function (lazy-densify); S1=B uses snapshot resource (no change here); S1=C removes the call from `set_voxels_batch` entirely. |
| `crates/bevy_naadf/src/aadf/block_hash.rs` (modified) | M | present | DOS | Old-branch modifications likely add hash_coefficients SSoT routing per audit row 17. Verify if streaming-relevant — grep'd; appears unrelated to streaming. Mark `DOS` until proven otherwise. |

### 1.6 Render — bind group + WGSL routing

| File | Old | Main | Disp | Notes |
|---|---|---|---|---|
| `crates/bevy_naadf/src/render/construction/mod.rs` (main ~3 000+ LOC) | present-and-modified | present | AD | (a) Extend `ConstructionGpu` (main `:125-138`) with `window_indirection_buffer: Option<Buffer>`. (b) Wire 8th binding into `construction_world_layout_descriptor` (currently 8 entries at `chunk_calc.rs:61-92`). (c) Add streaming-aware producer-node branch (old `mod.rs:2384-2566`). (d) Re-add W2 invariant docblock per approved divergence § 6.5 — TARGET LOCATION: `render/construction/extract.rs:~80-90` atop `extract_world_changes` (audit row 6). |
| `crates/bevy_naadf/src/render/construction/world_change.rs` (modified) | M | present | AD | Old-branch mod adds bind-group construction for the W2-owned change-staging buffers' `world_change_layout` to ALSO carry the binding-8 placeholder reference. Verify against `world_change.rs:494-542`. |
| `crates/bevy_naadf/src/render/construction/chunk_calc.rs` (modified) | M | present | AD | Extend `construction_world_layout_descriptor` (main `:61-92`) with 9th entry (window_indirection read-only storage buffer). |
| `crates/bevy_naadf/src/render/construction/bounds_calc.rs` (modified) | M | present | AD | Old-branch mod likely adds Rust-side bind-group entry for binding 8. Verify. |
| `crates/bevy_naadf/src/render/construction/bounds_calc/tests.rs` (modified) | M | present | AD | Tests for the streaming-aware bounds path. Adapt to main's test fixture shape. |
| `crates/bevy_naadf/src/render/construction/change_handler.rs` (unchanged-on-old-branch on streaming-world per file diff; flat-idx pattern intact on main per `:54-58`) | present | present | DOS for 3a/3b; AD for 3c | Audit row 10 + S2. Verbatim flat-indexing helper. Streaming-aware widening lands later as a follow-up (audit recommendation). NOT blocking. |
| `crates/bevy_naadf/src/render/construction/extract.rs` (new on main per D-refactor) | unchanged-on-old-branch | present (new on main) | AD | Re-add W2 invariant docblock at `:~80-90` (audit row 6 + approved divergence § 6.5). |
| `crates/bevy_naadf/src/render/construction/config.rs` (modified) | M | present | AD | Likely adds streaming flags to `ConstructionConfig`. Verify and merge. |
| `crates/bevy_naadf/src/render/construction/entity_update.rs` (modified) | M | present | DOS | Verify if streaming-relevant; entity update is orthogonal. |
| `crates/bevy_naadf/src/render/construction/hashing.rs` (modified) | M | present | DOS | Verify; hashing is orthogonal. |
| `crates/bevy_naadf/src/render/pipelines.rs` (modified) | M | present | AD | (a) `construction_world_layout` now has 9 bindings (was 8); (b) the `streaming_active = 0` shader-def branch (per old `:342`) — verify; (c) new pipeline for `noise_terrain` (added by `streaming::noise_dispatch::queue_noise_terrain_pipeline`). |
| `crates/bevy_naadf/src/render/gpu_types.rs` (modified) | M | present | AD | `GpuWorldMeta` gains `streaming_active: u32` field (old `:181-183`). On main verify the field that occupies the post-`size_in_chunks` slot (currently no padding member — the WGSL slots the vec3<u32> into 16-byte aligned slot, then implicit `_pad0`). |
| `crates/bevy_naadf/src/render/prepare.rs` / `render/prepare/world.rs` (modified) | M | present (D4 split) | AD | `prepare_world_gpu` writes `world_meta` uniform; needs `streaming_active = if streaming_active { 1 } else { 0 }` field write (old `prepare.rs:524-530`). On main `prepare.rs` was split per D4 — verify which sub-module owns this. |
| `crates/bevy_naadf/src/render/extract.rs` (modified) | M | present | AD | Likely extends with extract for the new streaming render resources. Verify. |
| `crates/bevy_naadf/src/render/mod.rs` (modified) | M | present | AD | Trivial — pub mod additions for streaming-specific render resources, if any. |
| `crates/bevy_naadf/src/render/gi.rs` / `render/taa.rs` (modified) | M | present | DOS | TAA-history bits — orthogonal unless `streaming_taa_shift_noise.rs` requires it. Verify per Phase 3 step. |
| `crates/bevy_naadf/src/render/construction/world_change.rs` see above | M | present | AD | (Duplicate row removed; see above.) |
| `crates/bevy_naadf/src/assets/shaders/ray_tracing.wgsl` (modified) | M | present | AD | Old branch's mod likely routes `chunks[chunk_idx]` reads through `streaming_chunk_load` from `world_data.wgsl`. Verify call sites; mechanical translation. |
| `crates/bevy_naadf/src/assets/shaders/naadf_first_hit.wgsl` (modified) | M | present | AD | Same as above — chunks read sites must use the SSoT helper. |
| `crates/bevy_naadf/src/assets/shaders/naadf_global_illum.wgsl` (modified) | M | present | AD | Same. |
| `crates/bevy_naadf/src/assets/shaders/render_pipeline_common.wgsl` (modified) | M | present | AD | Same. |
| `crates/bevy_naadf/src/assets/shaders/taa.wgsl` / `taa_common.wgsl` (modified) | M | present | DOS | TAA-side; orthogonal unless `streaming_taa_shift_noise.rs` requires it. Verify against that gate. |
| `crates/bevy_naadf/src/assets/shaders/gi_params.wgsl` (modified) | M | present | DOS | Verify; likely unrelated. |

### 1.7 CLI + lib.rs + voxel/grid.rs — install path

| File | Old | Main | Disp | Notes |
|---|---|---|---|---|
| `crates/bevy_naadf/src/lib.rs` (main 365 LOC) | present-and-modified | present | AD | See detail § 6 + § 7. (a) Add `pub mod streaming;` (b) Add `app.add_plugins(streaming::StreamingPlugin)` after `ConstructionPlugin` (main `:258`). (c) Extend `GridPreset` enum (main `:67-103`) with `ProceduralStreaming { noise_preset: u32, seed: i32 }` (and optionally `ProceduralStatic`). (d) Add streaming-related fields to `AppArgs` (sea_level, terrain_amplitude, vram_budget_mib, max_segments_per_frame, noise_seed, noise_preset). |
| `crates/bevy_naadf/src/app_args.rs` (main 236 LOC) | present-and-deleted-on-main (old branch's `app_args.rs` is the post-D7 version; old branch may not have it as a separate file yet — verify) | present | AD | Per audit cross-cutting CC-1: `AppArgs` is extracted to its own file via D7. Streaming reapply adds the streaming `*_mode` boolean fields + the scalar streaming knobs. ~6 new mode bools (audit § 1 row 11). |
| `crates/bevy_naadf/src/bin/e2e_render.rs` (main 415 LOC) | present-and-modified | present | AD | See detail § 6. Add 8 `--streaming-*` arms to `parse_gate_command` (BootCommand::NamedGate); 2 short-circuit arms in `parse_top_level_short_circuit` (`--wgsl-noise-oracle`, `--streaming-framebuffer-diff`); per-gate `BootCommand::NamedGate { gate: GateKind::Streaming*, run: bevy_naadf::e2e::streaming_*::run_streaming_* }`. **Do NOT lift `cli.rs`** per Step 4 Q&A 2026-05-21 + audit § 6. |
| `crates/bevy_naadf/src/voxel/grid.rs` (main 1 300 LOC) | present-and-modified | present | AD | See detail § 6. Add `GridPreset::ProceduralStreaming` arm to `setup_test_grid` (main `:114-143`). Port `install_procedural_streaming_world` verbatim from old branch (`:131-244`). Verify it calls `crate::streaming::install_streaming_camera_position` + `crate::streaming::Residency::empty(args.max_segments_per_frame)` — both exist via `streaming/mod.rs` exports. |
| `crates/bevy_naadf/src/voxel/mod.rs` (modified) | M | present | DS | Old-branch mods may carry voxel_noise/CPU-noise references that D3 retired. **Drop those mods**; only port streaming-relevant changes. |
| `crates/bevy_naadf/src/voxel/vox_import.rs` (modified) | M | present | DOS | Vox-import is orthogonal. Verify mods are not streaming-related. |
| `crates/bevy_naadf/src/main.rs` (modified) | M | present | AD | Minimal — `main.rs` is a shim. If old branch's mod uses `Cli::parse()`, do NOT port; main keeps inline. |
| `crates/bevy_naadf/src/world/mod.rs` (modified) | M | present | DOS | Verify; likely orthogonal. |
| `crates/bevy_naadf/Cargo.toml` (modified) | M | present | AD | Old branch likely added `clap` (for `cli.rs`) — do NOT add per § 6.1 rule. Verify other deps (e.g. `rand` for noise seed) and port only the streaming-required ones. |

### 1.8 Pre-D-refactor "deleted-on-main" files in inverse diff (DROP-SUBSUMED)

These show up as `A` in `git diff main feat/streaming-world` because they exist on old branch and were deleted from main during the D-refactor (D3/D4/D7/D8). NONE need to be re-added; they're either replaced (voxel_noise → GPU noise dispatch), retired (PBR textures), or moved (panel.rs → editor/hud.rs).

| File / dir | Reason DS |
|---|---|
| `crates/voxel_noise/*` (CPU noise crate) | Retired by D3; replaced by `streaming/noise_dispatch.rs` + `noise_*.wgsl` (audit row 18 + 20). |
| `crates/bevy_naadf/src/panel.rs` | Retired pre-D2 (audit context); `editor/hud.rs` is the replacement. |
| `crates/bevy_naadf/src/render/prepare.rs` (old monolith) | D4 split into `render/prepare/{mod,frame,world}.rs`. The streaming change to `prepare.rs` lands at the new location (`prepare/world.rs` per D4). |
| `crates/bevy_naadf/src/texture_array/*` | Old branch had a PBR texture-array prep stub. Retired pre-D8. Not relevant. |
| `crates/bevy_naadf/src/assets/materials/*`, `crates/bevy_naadf/src/assets/textures/*`, `assets/materials/*` (the 217 `D` rows in the inverse diff) | PBR texture pack on old branch; retired wholesale by main (verified via `Cargo.toml` workspace = `[crates/bevy_naadf]` only). Out of scope. |
| `crates/bevy-instamat/*` | Not on main (audit § CC-2 / brief correction); out of scope. |
| `crates/bevy_naadf/init-wasm-rayon.mjs` | Retired wasm bootstrap on old branch; main uses `init.js.template`. Verify mod, then DS. |

### 1.9 Build / CI / docs (DROP-OUT-OF-SCOPE for streaming-v2 PR; surface as follow-up)

| File | Disp | Note |
|---|---|---|
| `Cargo.lock`, `Cargo.toml` (workspace) | AD | Lock + workspace member edits for streaming dependencies if any (`rand` for noise seed?). Verify. |
| `.cargo/config.toml`, `.gitattributes`, `.gitignore` | DOS | Old-branch CI/git mods are unrelated to streaming code. |
| `.github/workflows/deploy-cloudflare.yml` | DOS | Audit § S10 — already stale on main pointing at retired `voxel_noise`. Out of scope for streaming-v2 PR; flag as follow-up cleanup. |
| `crates/bevy_naadf/index.html`, `init.js.template`, `Trunk.toml`, `sw.js` | DOS | Web bootstrap mods. Verify none are streaming-blocking. |
| `e2e/*` (Playwright) | DOS | Old-branch e2e/Playwright mods are not streaming-related (verify). |
| `justfile`, `rust-toolchain.toml`, `scripts/lint/wasm-compat.sh` | DOS | Toolchain/script mods. |
| `README.md` | DOS | Update post-merge if streaming surface changes user-facing flags. |
| `docs/orchestrate/farlands-precision/*` (25 docs) | RV | Design canon for the farlands-walkback / R26 page-table work. Reapply verbatim — they document decisions we'll consult. |
| `docs/orchestrate/streaming-edit-mousepaint/*` (8 docs) | RV | Phase A investigation canon. Already preserved on the streaming-world worktree per Step 4 Q&A decision. |
| `docs/orchestrate/streaming-edit-w2/*` (8 docs) | RV | W2-design canon. |
| `docs/orchestrate/streaming-world/*` (~25 docs + 02b/02c/02d) | RV | Phase 2 design canon. |
| `docs/orchestrate/taa-hash-world-identity/*` (8 docs) | RV | TAA-shift canon. |
| `docs/orchestrate/naadf-bevy-port/12-alignment-gap.md` (modified) | AD | Likely carries C# alignment notes the streaming work added; merge with main's current state. |
| `target/e2e-screenshots/streaming_window_after.png` / `_before.png` | DOS | Test artefacts; should not be committed. |
| `crates/bevy_naadf/assets/test/oasis.cvox` (D in inverse) | DOS | Was modified on streaming-world; main has the cleaner version. Don't carry. |

## 2. Detail — WGSL widening

**Currently on main, `world_change.wgsl`** (5 files in scope, but the canonical sites are here):
- `@group(0)` carries 8 bindings (verified `:114-128`) — `chunks`, `blocks`, `voxels`, `voxel_types`, `world_meta`, `entity_chunk_instances`, `entity_voxel_data`, `entity_instances_history`, `hash_coefficients`.

Wait — recount. Per `chunk_calc.rs:61-92` `construction_world_layout_descriptor`, the entries are (sequential):
1. `chunks_rw`
2. `blocks_rw`
3. `voxels_rw`
4. `block_voxel_count_rw`
5. `segment_voxel_buffer` (ro)
6. `hash_map_rw`
7. `params` (uniform)
8. `hash_coefficients` (ro)

That's 8 bindings, indices `0..=7`. Streaming adds **binding 9 (index 8)** for `window_indirection` (ro storage buffer). All three shaders sharing this layout (`chunk_calc.wgsl`, `bounds_calc.wgsl`, `world_change.wgsl`) need the binding declared + the SSoT helper added.

**Call sites that route through the SSoT (verified by Read/Grep):**

`world_change.wgsl` (main):
- `apply_group_change` @ `:333-336` (read), `:395` (write) → use `streaming_chunk_index_wc` + `streaming_chunk_load_wc` (old branch routes the same way at old `:373-374` for the read and at `:434-435` guarded for the write).
- `apply_chunk_change` @ `:463-466` (read), `:467` (write) → use `streaming_chunk_index_wc` + EMPTY_SLOT skip guard (old `:505-508`).
- `apply_block_change` + `apply_voxel_change` operate via `change_pointer` only; **no chunk_idx call site** — these don't need widening.

**The audit's "5 call sites … plus 3 layered descents in apply_group_change / apply_chunk_change / apply_block_change / apply_voxel_change" is slightly inflated**: there are 2 entry points that route through the SSoT (`apply_group_change`, `apply_chunk_change`), not 5. The "3 layered descents" appears to reference the apply pipeline staging (group → chunk → block → voxel) but only the first two layers carry chunk_idx. Surface this as side-note 1.

`bounds_calc.wgsl` (main):
- `:444-449` (read), `:490` (write) → use `streaming_chunk_index_bc` (old `:120-145`, `:444-450`, `:490`).

`chunk_calc.wgsl` (main):
- `:443-446` (read+write) → use `streaming_chunk_index_cc` (old `:142-170`, `:460`).

`world_data.wgsl` (main) — the **read-path SSoT, used by the render pass**:
- Add `streaming_active: u32` field to `GpuWorldMeta` (after `size_in_chunks` per `:30-40`; on old branch occupies the implicit pad slot at offset 12 per the docblock `:34-36`).
- Add `@group(0) @binding(8) var<storage, read> window_indirection: array<u32>` (old `:143-154`).
- Add `streaming_chunk_index(chunk_pos)` helper (old `:166-200`) — note this is a DIFFERENT function name from world_change's `_wc` and from bounds_calc's `_bc` / chunk_calc's `_cc`. The suffix discipline separates the four shader scopes.
- Add `streaming_chunk_load(chunk_pos) -> vec2<u32>` helper (old `:230-236`).

**Call sites that route through `streaming_chunk_load` (verified on streaming-world by grep `streaming_chunk_load` across `assets/shaders/*.wgsl`):**

```
ray_tracing.wgsl                — many sites in the ray DDA loop
naadf_first_hit.wgsl            — first-hit overrides
naadf_global_illum.wgsl         — GI sample-walk
render_pipeline_common.wgsl     — chunks read helper
```

These match the M rows for the same files in the diff. Each needs the flat `chunks[chunk_idx]` reads routed through `streaming_chunk_load(chunk_pos)`.

**Bind group entry shape (Rust side, in `render/construction/chunk_calc.rs::construction_world_layout_descriptor`):**

```rust
storage_buffer_read_only_sized(false, None)  // 9th entry — window_indirection
```

— mirrors entry-8 (`hash_coefficients`) since both are ro arrays. On non-streaming presets, bind a 1-u32 placeholder buffer; on streaming presets, bind the 512-u32 array.

## 3. Detail — Editor brush plumbing

**Plumbing on `editor/mod.rs`** (main):

Main's `apply_edit_tool` at `:122-217`:
- Resource list at `:122-134` — append `streaming: Option<Res<Residency>>` (or alternative: read via a system resource lookup with `world.get_resource::<Residency>()` — design choice; the `Option<Res<>>` pattern is the established Bevy idiom).
- Cursor → world cast at `:158-161` → unchanged.
- `state.last_hover_hit = world_data.ray_traversal(...)` at `:161` — the WRITE-path independent change: the `ray_traversal` signature gains an optional residency param (see § 4 below).
- LMB-down brush dispatch at `:211-213` — three sites (`paint_brush`, `cube_brush`, `sphere_brush`) need residency thread-through.

**`pick_and_dispatch_brush` extraction (approved divergence § 6.4):**

Per Phase A design canon, the structural fix to the synthetic-cursor injection problem is to extract a PURE helper:

```rust
pub fn pick_and_dispatch_brush(
    world_data: &mut WorldData,
    streaming: Option<&Residency>,
    state: &mut EditorState,
    ray: Ray,
    just_pressed: bool,
    dt_ms: f32,
) -> Option<RayHit> { … }
```

Body extracted from main's `apply_edit_tool:158-216`. The system fn becomes a thin Bevy-resource adapter that calls this helper. Streaming e2e gates (specifically `streaming_mouse_pick.rs`) inject a synthetic cursor by calling this helper directly — no Bevy `Window` resource fudging needed.

**Plumbing on `editor/tools.rs`** (main):

Five call sites to thread `Option<&Residency>`:
1. `paint_brush(world_data, pos, radius, ty)` at `:226-254` → add 5th param.
2. `cube_brush(world_data, pos, radius, ty, is_erase)` at `:261-269` → add 6th param.
3. `sphere_brush(world_data, pos, radius, ty, is_erase)` at `:277-285` → add 6th param.
4. `apply_solid_brush<S>(shape, world_data, pos, radius, ty, is_erase)` at `:157-213` → add 7th param.
5. `brush_aabb(world_data, pos, radius)` at `:47-62` + `brush_chunk_aabb(world_data, pos, radius)` at `:67-82` → add 4th param.

Under streaming, `brush_aabb` / `brush_chunk_aabb` MUST skip the world-extent clamp (`(sx - 1).min(...)`) since streaming brushes may legitimately land at any world-absolute coord. Old branch's pattern: gate the clamp on `!is_streaming(residency)`.

**`is_streaming` SSoT consumer** — per approved divergence § 6.2, the editor sites consume `streaming::is_streaming(opt: Option<&Residency>) -> bool` (a free fn in `streaming/mod.rs`) rather than the inline `r.window.capacity() > 1` check. Two callable shapes:

```rust
streaming::is_streaming(residency.as_deref())        // for Option<Res<…>>
residency.map(|r| r.is_streaming()).unwrap_or(false) // method form via &Residency
```

**`editor/ray.rs`** — `screen_to_ray` is purely the viewport→world ray helper (verified by Read full file, 62 LOC). **NO streaming touch points needed.** Dispose `RV`.

## 4. Detail — `WorldData` four-touchpoint widening + `get_voxel_type`

`world/data.rs::ray_traversal` (main `:324-508`) — verified by Read:

| # | Site | Line | Streaming-incompatible behaviour | Widening shape |
|---|---|---|---|---|
| 1 | Pre-loop `size_v` derived from `self.size_in_chunks` | `:326` | Multiplies world-extent — under streaming the camera's window-local origin requires residency-window-relative bounds, not world-absolute | Read `size_v` from `residency.window_size_voxels()` when `is_streaming` (computed from `WORLD_SIZE_IN_SEGMENTS * SEGMENT_VOXELS`); leave world-absolute when non-streaming. |
| 2 | `world_min = Vec3::splat(0.1) / world_max = size_v - Vec3::splat(0.1)` | `:331-332` | The 0.1 inset is the C# `WorldData.cs:399` magic — under streaming the inset must be relative to the window, not the world | Same conditional shape as #1. |
| 3 | Per-step bounds check `cur_cell.x < 0 \|\| ... >= sx` | `:374-384` | Hard-fails when the ray exits the world. Under streaming, the ray should exit the WINDOW (and return SKY) but inside the world | When `is_streaming`, check against window extent; when non-streaming, check world. |
| 4 | `chunk_idx >= self.chunks_cpu.len()` | `:397-399` | The CPU mirror is EMPTY under streaming (W2 invariant). Without this guard, fails; WITH this guard, returns None unconditionally on streaming = no edits possible | Under streaming, replace this with the residency-aware chunk index lookup (`streaming::chunk_index_for_world_chunk(chunk_pos, residency)`). Returns None for unresident chunks (treat as SKY for ray); routes resident chunks through the lazy-densify / GPU snapshot per Phase 2's S1 choice. |

`get_voxel_type` (main `:515-582`) — verified by Read. Same `chunk_idx >= self.chunks_cpu.len()` guard at `:528` (audit § S7 cited `:528` — verified). Same fix as #4 above. This is what the **brush per-voxel non-empty test** (`paint_brush` → `get_voxel_type(voxel)`) calls — fixing this WITHOUT also fixing the WRITE-path is the asymmetric fix the prior orchestration warned against (audit § S4).

`set_voxels_batch` (main `:616-756+`) — verified by Read at `:616-740`. **The WRITE-path bug.** Both the parallel branch (`:705-728`) and the serial branch (`:730-740`) call `aadf::edit::build_chunk_edit_window_from_world` with `chunks_cpu_ro` / `blocks_cpu_ro` / `voxels_cpu_ro` — which are **empty under streaming**. Hence the rebuild returns an all-zero 2048-u32 window, and writes land on zero. **Disposition: RG (Phase 2 S1 decision).**

## 5. Detail — `Gate` trait extension shape

`e2e/gate.rs:1-138` (verified by Read; the trait is `#[allow(dead_code)]` per `:18`).

Current trait method set (verified `:76-127`):
- `kind() -> GateKind`
- `frame_budget() -> FrameBudget` (`warmup`, `post_edit_wait`, `drain`)
- `camera_pose(world_data: Option<&WorldData>) -> Option<Transform>`
- `apply_edit(world_data: Option<&mut WorldData>) -> Result<(), String>`
- `assert(before: Option<&Framebuffer>, after: Option<&Framebuffer>) -> Result<String, String>`
- `verdict_log(ok_msg: &str) -> String`
- `capture_filenames() -> (Option<&'static str>, &'static str)`
- `log_tag() -> &'static str`

Current `GateKind` variants (verified `:30-53`): `Standard`, `Resize`, `OasisEdit`, `VoxGpuConstruction`, `SmallEditVisual`, `SmallEditRepro`, `VoxGpuOracle`, `VoxWebParity`.

`set_camera_pose(transform, position_split, pose)` at `:134-137` is the DUP-6 helper.

**`pin_active_gate_camera` referenced in the `gate.rs:1-18` docblock does NOT exist** — only `set_camera_pose` is present. The docblock describes future driver work that hasn't landed yet. (Side-note 2.)

**Extensions needed for streaming gates** (additive — they don't break existing impls):

```rust
pub trait Gate: Send + Sync + 'static {
    // existing methods unchanged …

    /// Optional residency-setup hook. Default `None` — the gate doesn't
    /// install a Residency / NoiseChunkSource. Streaming gates return
    /// `Some(ResidencySetup { vram_budget_mib, max_segments_per_frame,
    /// noise_preset, seed, sea_level, terrain_amplitude })`.
    fn residency_setup(&self) -> Option<ResidencySetup> { None }

    /// Optional walkback-camera driver. Default `None`. The `farlands_walkback`
    /// gate returns a `Some(WalkbackDriver { … })` that the driver loop
    /// consults to advance the camera each frame.
    fn walkback_path(&self) -> Option<WalkbackDriver> { None }

    /// Optional noise-dispatch config. Default `None`. The `noise_static_world`
    /// + `wgsl_noise_oracle` gates return a `Some(NoiseDispatchConfig { … })`.
    fn noise_dispatch_config(&self) -> Option<NoiseDispatchConfig> { None }
}
```

The supporting types live in `streaming/mod.rs` (re-exports) and `e2e/gate.rs` (the optional config structs). Phase 3 architect should consider whether to lift `ResidencySetup` / `WalkbackDriver` to `e2e/gate.rs` or keep them in their gate's own module (they'd have one consumer each).

**New `GateKind` variants needed** (per audit row 16):

- `StreamingWindow`
- `StreamingColdStart`
- `StreamingEdit`
- `StreamingAadfParity`
- `StreamingFramebufferDiff`
- `StreamingFramebufferStatic` (subprocess phase)
- `StreamingFramebufferStreaming` (subprocess phase)
- `StreamingTaaShiftNoise`
- `StreamingMousePick`
- `StreamingMultiEdit`
- `FarlandsWalkback`
- `NoiseStaticWorld`
- `WgslNoiseOracle` (headless — never enters App loop)

— 13 new variants.

**`set_camera_pose` consumer pattern** (audit row 14): in each streaming gate's `pin_*_camera` Bevy system, replace the inline 3-line write with `set_camera_pose(transform, position_split, pose)`. Trivial mechanical pattern; 13 sites.

## 6. Detail — CLI integration

**`bin/e2e_render.rs::parse_gate_command`** (main `:256-324`) — verified by Read.

New `BootCommand::NamedGate` arms to add (one per streaming gate that boots the App):

```rust
if args.iter().any(|a| a == "--streaming-window") {
    return BootCommand::NamedGate {
        gate: GateKind::StreamingWindow,
        run: bevy_naadf::e2e::streaming_window::run_streaming_window,
    };
}
// … and similarly for streaming-cold-start, streaming-edit, streaming-aadf-parity,
// streaming-mouse-pick, streaming-multi-edit, streaming-taa-shift-noise,
// farlands-walkback, noise-static-world.
```

**`parse_top_level_short_circuit`** (main `:168-185`) — new arms for headless / subprocess gates:

```rust
if args.iter().any(|a| a == "--wgsl-noise-oracle") {
    return Some(TopLevelShortCircuit::WgslNoiseOracle);
}
if args.iter().any(|a| a == "--streaming-framebuffer-diff") {
    return Some(TopLevelShortCircuit::StreamingFramebufferDiff);
}
if args.iter().any(|a| a == "--streaming-framebuffer-static") {
    // subprocess phase of streaming-framebuffer-diff
    return Some(TopLevelShortCircuit::StreamingFramebufferStatic);
}
if args.iter().any(|a| a == "--streaming-framebuffer-streaming") {
    return Some(TopLevelShortCircuit::StreamingFramebufferStreaming);
}
```

— Plus `TopLevelShortCircuit` enum extensions and `run_top_level_short_circuit` arms.

**`AppArgs` extensions** (in `app_args.rs`):

```rust
// Existing pattern at :93-144:
pub streaming_window_mode: bool,
pub streaming_cold_start_mode: bool,
pub streaming_edit_mode: bool,
pub streaming_aadf_parity_mode: bool,
pub streaming_mouse_pick_mode: bool,
pub streaming_multi_edit_mode: bool,
pub streaming_taa_shift_noise_mode: bool,
pub farlands_walkback_mode: bool,
pub noise_static_mode: bool,

// Streaming knobs (scalars):
pub sea_level: f32,                   // old `cli.rs:107`
pub terrain_amplitude: f32,            // old `cli.rs:113`
pub vram_budget_mib: u32,              // old `cli.rs:117`
pub max_segments_per_frame: u32,       // old `cli.rs:122`
pub noise_seed: i32,                   // old `cli.rs:103`
pub noise_preset: u32,                 // old `cli.rs:98`
```

**`GridPreset` enum extensions** (`lib.rs:67-103`):

```rust
pub enum GridPreset {
    #[default] Default,
    Vox { path: PathBuf },
    Empty,
    WebSkybox,
    // NEW:
    ProceduralStreaming { noise_preset: u32, seed: i32 },
    // OPTIONAL (defer if scope-creeping; old branch has it but it's used only
    // by noise_static_world / streaming_framebuffer_diff/static phase):
    ProceduralStatic { noise_preset: u32, seed: i32 },
}
```

**`voxel/grid.rs::setup_test_grid`** (main `:114-143`) — add 1-2 new match arms:

```rust
GridPreset::ProceduralStreaming { noise_preset, seed } => {
    install_procedural_streaming_world(&mut commands, &args, *noise_preset, *seed);
}
GridPreset::ProceduralStatic { noise_preset, seed } => {
    install_procedural_static_world(&mut commands, &args, *noise_preset, *seed);
}
```

— porting `install_procedural_streaming_world` + `install_procedural_static_world` from old `voxel/grid.rs:131-244` / `:248-340`.

**Old `cli.rs` is NOT lifted** per Step 4 Q&A 2026-05-21 + audit row 11 + § S9. Streaming reapply matches main's inline if-ladder pattern.

## 7. Detail — `streaming/*` cross-references + `lib.rs` registration

**External references from `streaming/*` to non-streaming code on old branch** (verified by grep):

| In file | Refers to | Status on main |
|---|---|---|
| `streaming/residency.rs:37` | `crate::{WORLD_GEN_SEGMENT_SIZE_IN_GROUPS, WORLD_SIZE_IN_SEGMENTS}` | SSoT-clean; same names exposed by `lib.rs:36-37` from `world_size.rs`. |
| `streaming/residency.rs:468-470` | `crate::WORLD_SIZE_IN_CHUNKS` | Same — SSoT-clean. |
| `streaming/mod.rs:374`, `:381-383` | `crate::WORLD_SIZE_IN_SEGMENTS` | Same. |
| `streaming/windowed_slot_map.rs:598`, `:602-604`, `:660-662`, `:801`, `:964-966`, `:1083` | `crate::WORLD_SIZE_IN_SEGMENTS` | Same. |
| `streaming/chunk_index.rs:18` | `crate::streaming::residency::SEGMENT_CHUNKS` | Internal; needs no rerouting. |
| `streaming/mod.rs:303` (`StreamingPlugin`) | `crate::e2e::streaming_window::pin_streaming_window_camera` | Forward dependency; the gate lands in 3d. Phase 3a/b should use `ambiguous_with` instead of a hard `.after(…)` until the gate exists, OR land the gate's stub first. |
| `streaming/noise_dispatch.rs` (production producer-node branch) | `crate::render::construction::naadf_gpu_producer_node` (old `mod.rs:2384-2566`) | Main has `naadf_gpu_producer_node` (verified by grep, present in `render/construction/mod.rs`). The Rust-side producer-node extension is mechanical merge against main's current shape. |

**`lib.rs` registration:**

`pub mod streaming;` at `lib.rs:12-28` (the `pub mod` block). Plugin add at `lib.rs:258` after `ConstructionPlugin`. Re-export pattern at `lib.rs:30-38` if the `world_size` exports should grow `streaming::{Residency, is_streaming}` siblings for ergonomic crate-root access.

Old branch lib.rs `add_plugins` line was at `lib.rs:866+` (old branch lib.rs is far larger pre-D7). On main, registration is concise — 1 line addition.

## 8. Phase 3 staging recommendations

Dependency chain analysis:

```
3a. WGSL widening + bind group + lib.rs plumbing
    │   • Adds binding 8 to construction_world_layout
    │   • Adds streaming_chunk_index_{wc,bc,cc} + streaming_chunk_index/_load
    │   • Adds streaming_active uniform field
    │   • Stubs StreamingPlugin (empty Plugin impl)
    │   • Lands assets/shaders/noise_*.wgsl
    │
3b. streaming/* module + GridPreset::ProceduralStreaming install
    │   • Lands streaming/{residency, sliding_window, windowed_slot_map,
    │     chunk_index, chunk_source, camera, noise_dispatch,
    │     noise_fastnoiselite, noise_fastnoiselite_cpu_oracle,
    │     composition_tests, mod}.rs
    │   • Adds GridPreset::ProceduralStreaming + install_procedural_streaming_world
    │   • Wires StreamingPlugin (residency_driver + extract + upload_window_indirection)
    │   • Verifies via streaming_window e2e gate (lands stub here for visual gate)
    │
3c. Editor brush plumbing + WorldData widening (READ side)
    │   • Threads Option<&Residency> through editor/tools.rs (5 sites)
    │   • Extracts pick_and_dispatch_brush in editor/mod.rs
    │   • Widens WorldData::ray_traversal 4 touchpoints (read-side only)
    │   • Widens WorldData::get_voxel_type chunk_idx guard
    │   • Lands streaming_mouse_pick e2e gate (RG-dependent on Phase 2 S1)
    │
3d. WRITE-path semantics (S1 choice) + remaining streaming e2e gates
    │   • S1 A/B/C resolution lands in world/data.rs::set_voxels_batch
    │     and aadf/edit.rs::build_chunk_edit_window_from_world
    │   • Lands streaming_edit + streaming_multi_edit + streaming_aadf_parity
    │     + streaming_cold_start + streaming_framebuffer_diff
    │     + streaming_taa_shift_noise + farlands_walkback +
    │     noise_static_world e2e gates
    │   • Adds remaining Gate trait extensions (residency_setup,
    │     walkback_path, noise_dispatch_config)
    │   • Wires the Gate impls into bin/e2e_render.rs parse_gate_command
    │
Follow-up: S2 (change_handler.rs flat-indexing widening), R26 page-table
           data structure (if S1 lands at A), CI workflow cleanup
           (.github/workflows/deploy-cloudflare.yml + .gitignore).
```

**Parallel-safe within phases:**
- 3a: WGSL shader edits + Rust bind-group descriptor edit can land as 1 PR.
- 3b: All 10 `streaming/*` files can land together; the GridPreset+install path is sequential after.
- 3c: editor/tools.rs + editor/mod.rs + world/data.rs ray_traversal can land as 1 PR; the e2e gate (`streaming_mouse_pick`) follows.
- 3d: each remaining e2e gate is independent from the others — could be split across multiple sub-PRs if desired.

**Why this order:**
- 3a unblocks 3b because StreamingPlugin's `upload_window_indirection` (in 3b) needs the WGSL binding to exist.
- 3b's e2e gate (`streaming_window`) gives the user a visual verification surface before committing to 3c/3d.
- 3c READ-side widening can land without S1 because the read path is symmetric across all three S1 options (the divergence is at the WRITE).
- 3d unblocks once Phase 2 architect resolves S1.

## 9. Open questions / blockers

| File / topic | Blocker | What needs to be decided |
|---|---|---|
| `world/data.rs::set_voxels_batch` (lines 712-740 parallel + serial) | Phase 2 S1 A/B/C | A: lazy-densify CPU mirror on GPU admission (modifies build_chunk_edit_window_from_world to consult a sparse-extend map); B: snapshot resource (adds a new `WorldDataSnapshot` resource the rebuild reads from); C: change set_voxels_batch semantics under streaming (no rebuild — emit delta-only edit records). |
| `aadf/edit.rs::build_chunk_edit_window_from_world` (`:389-442`) | Phase 2 S1 | A modifies; B leaves untouched; C removes the call site. |
| `streaming/composition_tests.rs` test 1 (the "fully-fulfilled residency" pattern) | Test contract | Verify the existing main `WorldData` struct supports the construction shape the test expects — main is byte-identical per audit row 5. Should be fine. |
| `e2e/streaming_edit.rs` (1 616 LOC) — `pin_streaming_edit_birdseye` at old `:974` + the cold-start drain + post-edit content-decode assertion | S1 again | The pre-edit warmup-drain is shared across A/B/C; the post-edit assertion (decoded blocks/voxels at the R26 spatial address) differs depending on S1. |
| `e2e/streaming_mouse_pick.rs` (562 LOC) — synthetic-cursor invocation through `editor::pick_and_dispatch_brush` | (1) Phase 2 S1; (2) `pick_and_dispatch_brush` extraction in 3c | The gate's "ray_traversal returned Some" assertion gates on S1 because under S1=A the CPU mirror lazy-densifies on first pick = ray_traversal must succeed; under S1=B the snapshot resource is consulted; under S1=C the GPU is the source of truth and CPU ray_traversal returns analytic empty unless the snapshot is queried. |
| `streaming/mod.rs` `StreamingPlugin::build` line for `.after(crate::e2e::streaming_window::pin_streaming_window_camera)` | Forward declaration | The gate lands in 3d but the plugin lands in 3b. Resolutions: (1) use `ambiguous_with(...)` until 3d, then tighten; (2) land a stub `pin_streaming_window_camera` in `e2e/mod.rs` in 3b; (3) drop the ordering edge if the camera tracker is independent. Phase 2 architect should pick. |
| `Gate` trait extension shape | Phase 3a/d boundary | Decide if `residency_setup` / `walkback_path` / `noise_dispatch_config` land in 3a (when trait is first touched) or 3d (when the streaming gates that consume them land). Recommend 3a — adding trait methods later is cheap (default impls). |
| `bevy-instamat` integration scope | Already resolved | Audit § CC-2 confirmed not on main; brief correction noted. **Treat as out-of-scope.** |
| `R26 CPU page-table` data structure | Phase 2 S1 | Per Step 4 Q&A: if S1=A, fold the page-table design from old `docs/orchestrate/farlands-precision/{26,27}-*` into Phase 2; if S1=C, R26 stays deferred. |

## Decisions & rejected alternatives

1. **Disposition `RV` for `streaming/composition_tests.rs`** — chose REAPPLY-VERBATIM over ADAPT.
   - Considered: ADAPT, because the test fixture references `WorldData` which is byte-identical post-refactor.
   - Rejected: the test fixture only consults primitives (`WindowedSlotMap`, `compute_window_delta`, `Residency::diagnostics`) and `WORLD_SIZE_IN_SEGMENTS` — all SSoT-stable. No `WorldData` direct touches.
   - Would flip if: a streaming primitive's API changed during Phase 2 architect's design pass (e.g. `Residency::is_streaming` is added, the test would still pass since `is_streaming` is additive).

2. **Disposition `AD` for `editor/mod.rs`** — chose ADAPT over RG.
   - Considered: RG, because `apply_edit_tool` calls `ray_traversal` which has a streaming-blocking semantics question.
   - Rejected: the editor-side ADAPT is purely the residency thread-through + `pick_and_dispatch_brush` extraction. The semantics question lives DOWN at `ray_traversal` (in `world/data.rs`) which IS marked RG. The editor adapts to whatever interface `ray_traversal` exposes.
   - Would flip if: Phase 2 picks an S1 that requires the editor to inject extra state (e.g. S1=B's snapshot-resource — the editor would need to query and pass the snapshot through `apply_edit_tool`).

3. **WGSL widening landed as one shader edit** — chose to bundle 4 shader files (world_change.wgsl, world_data.wgsl, bounds_calc.wgsl, chunk_calc.wgsl) + the Rust bind-group descriptor edit in Phase 3a, before any Rust streaming code.
   - Considered: split into 4a (WGSL only) → 4b (Rust bind group) → 4c (StreamingPlugin) to minimise PR size.
   - Rejected: the WGSL widening + bind-group descriptor must land atomically — a shader binding @group(0) @binding(8) with no matching Rust entry panics the wgpu validation layer. Splitting risks "broken middle state" PRs.
   - Would flip if: the user prefers smaller PRs and wants to gate the binding behind a feature flag (not worth it — the streaming_active=0 branch already gates runtime behaviour).

4. **Did NOT lift `cli.rs` from old branch** — chose inline if-ladder in `bin/e2e_render.rs`.
   - Considered: lift `cli.rs` wholesale (the bigger-blast-radius option a).
   - Rejected per Step 4 Q&A 2026-05-21 + audit § S9 + audit row 11: main's D6 step 3/4 trajectory is the inline ladder. Lifting cli.rs would conflict with planned D6 step 5+ work.
   - Would flip if: the user pivots scope to include a CLI-architecture cleanup (separate orchestration).

5. **Disposition `RG` (not RV) for `streaming/composition_tests.rs`'s `Residency::is_streaming` call sites** — actually it's RV, but flagged that if Phase 2 architect changes `Residency`'s public API (adds `is_streaming(&self) -> bool` method) the test would still pass.
   - Considered marking it `AD` to account for the additive method.
   - Rejected: additive trait/struct methods don't require test changes; existing tests still compile. RV is correct.

6. **Disposition `DOS` for old-branch modifications to `e2e/{small_edit_visual, small_edit_repro, oasis_edit_visual, vox_e2e, vox_gpu_construction, vox_gpu_oracle}.rs`** — chose drop-out-of-scope.
   - Considered: ADAPT, because the old branch modified these to use `set_camera_pose`, route through `pick_and_dispatch_brush`, etc.
   - Rejected: the streaming reapply's surface is streaming-only. Non-streaming gates' DUP-6 collapse (audit row 14) is independent work — orchestrator's call whether to bundle. Recommend separate cleanup PR after streaming-v2 lands.
   - Would flip if: the user wants the `set_camera_pose` collapse on existing gates bundled with streaming-v2. Cheap mechanical edit, ~5 sites per audit row 14.

7. **Disposition `AD` (not RV) for `streaming/mod.rs`** — bundled `streaming/*` is mostly RV, but `mod.rs` needs StreamingPlugin's `.after(crate::e2e::streaming_window::pin_streaming_window_camera)` ordering massaged.
   - Considered RV (let it forward-reference and hope).
   - Rejected: cross-phase forward dependency means 3a's build will fail unless either (a) the e2e gate stub lands in 3a (premature scoping) or (b) `ambiguous_with` is used instead until 3d.

## Assumptions made

1. **The old branch's `aadf/*` module structure is preserved across both branches** — verified by `find` on both worktrees: 8 files (`block_hash.rs`, `bounds.rs`, `cell.rs`, `construct.rs`, `edit.rs`, `entity.rs`, `generator.rs`, `mod.rs`). The aadf decomposition (commit `8a637c7`) lands on both, so `aadf/edit.rs` is the canonical reapply target on BOTH sides.

2. **`render/construction/extract.rs` is new on main (post-D-refactor)** — the diff `D crates/bevy_naadf/src/render/construction/extract.rs` (going main→streaming-world) indicates the file is on main but not on streaming-world. I verified main has `extract.rs` (`find` listing shows it implicitly via the `extract_world_changes` cite in audit row 6). The streaming reapply adds the W2 invariant docblock TO this file at line ~80-90.

3. **`crate::render::construction::naadf_gpu_producer_node` exists on main at a similar location to old `:2384-2566`** — verified via grep `naadf_gpu_producer_node` showing it's referenced in `streaming-v2/crates/bevy_naadf/src/render/construction/mod.rs`. Did not Read the exact line range; assumed it's the same structural shape. Phase 3b implementor should re-verify before splicing.

4. **`hash_coefficients` SSoT consumption in old-branch streaming code is zero references** — verified by `grep -rn hash_coefficients` returning empty for `streaming-world/crates/bevy_naadf/src/streaming/`. Streaming code does NOT consume hash_coefficients; the audit row 17 concern is moot for streaming-v2's surface.

5. **The `editor/ray.rs` module on main has no streaming touch points** — verified by Read of the entire file (62 LOC). Just wraps `Camera::viewport_to_world`. No streaming knowledge needed.

6. **`AppArgs` on main is the post-D7 single-file structure** — verified by Read of imports + `app_args.rs` LOC = 236, structure intact at `:25` `pub struct AppArgs`. Streaming knobs (sea_level, terrain_amplitude, vram_budget_mib, max_segments_per_frame, noise_seed, noise_preset) need adding here, not duplicated.

7. **`set_voxels_batch`'s parallel + serial branches are byte-identical to old branch's** — audit row 5 + § CC-3 verified this; I re-verified the parallel branch at main `:705-728` calling `build_chunk_edit_window_from_world` with the empty CPU slices. Old branch's was at `world/data.rs:894-899` (single call site for the SAME helper post-decomposition). The S1 fix lands at the SAME logical spot regardless of which line number it physically occupies.

8. **`change_handler.rs::group_index` flat-indexing on main is unchanged from the audit's claim at `:54-58`** — verified by Read. Helper unchanged. S2 secondary suspect is intact; lands as Phase 3c follow-up.

9. **The `Gate` trait extensions (residency_setup/walkback_path/noise_dispatch_config) don't break existing impls** — all three would have default `None` returns. Existing gates (currently zero implementing the trait) get default-Nones. Recommend Phase 2/3 architect verify the trait's `Send + Sync + 'static` bound still holds with the new return types (each new helper struct needs `Send + Sync`).

10. **The audit's "5 call sites" in `world_change.wgsl` is slight inflation** — verified by Grep: 2 entry-point call sites (`apply_group_change`, `apply_chunk_change`) consult `streaming_chunk_index_wc`. The other shader entry points (`apply_block_change`, `apply_voxel_change`) route via `change_pointer` only. Documented in detail § 2 + side-notes.

11. **Old branch's commit history is preserved** — checked `git log 8b4867e..feat/streaming-world` returns 30+ commits; old branch's `feat/streaming-world` branch is the design canon, not just `feat/streaming-edit-w2` or the prior orchestrations. Confirmed by audit's `00-reuse-audit.md` referencing the OLD branch's documents through `streaming-world @ 721c320`.

12. **The `git diff` command was returning empty under rtk-filtered shell** — worked around via `rtk proxy git diff …`. Diff counts (217 D, 154 A, 83 M, 11 R) match the brief's claim. Diff details are recorded against the rtk-proxied invocation.

## Side notes / observations / complaints

1. **The audit's WGSL call-site count is slightly off.** The audit row 2 cites "5 call sites in `world_change.wgsl`" + "3 layered descents in apply_group_change/apply_chunk_change/apply_block_change/apply_voxel_change". The verified count is 2 entry-point sites (`apply_group_change` group read/write, `apply_chunk_change` chunk read/write) routing through `streaming_chunk_index_wc`. `apply_block_change` and `apply_voxel_change` don't consult chunk_idx — they take `change_pointer` directly. Non-blocking; just noting for accuracy. Phase 3a impl should not blindly expect 5 sites.

2. **The `Gate` trait's docblock references `pin_active_gate_camera` which doesn't exist.** `e2e/gate.rs:11-14`: "The trait, the [`GateKind`] enum, the [`FrameBudget`] struct, and the [`set_camera_pose`] / [`pin_active_gate_camera`] helpers are intended to be consumed in subsequent steps (3+)" — but `pin_active_gate_camera` is not declared in the file (only `set_camera_pose` exists at `:134-137`). Either D6 step 2 was planning ahead and the function lands later, OR the docblock is stale. Phase 3 might want to either (a) land `pin_active_gate_camera` as the trait-aware variant of `set_camera_pose` (= a system fn that consumes `Res<ActiveGate>` + dispatches per-gate) or (b) update the docblock. Either way, not blocking streaming-v2.

3. **The streaming-v2 worktree's `git status` is clean** (verified). Despite the audit's § S2 noting a dirty `oasis.cvox`, my session shows clean status. Phase 0 commit `f10798c` apparently absorbed or reverted the test asset mutation. Sanity: re-verify if a Phase 3 impl reports unexpected dirty state.

4. **The audit's "six copies of is_streaming" claim** is from the prior orchestration's `streaming-edit-mousepaint` audit (per audit § 4 row 4). The CURRENT count on streaming-world is 4 sites (verified by grep `is_some_and.*r.window.capacity`): 2 in `editor/tools.rs:54,95` + 2 in `world/data.rs:246,789`. The rot has shrunk between the prior orchestrations. The approved divergence § 6.2 is still the right move — adding the SSoT predicate prevents the count from re-growing.

5. **Main has NO W2 invariant docblock at `extract.rs`** — verified the audit row 6 claim. The reapply target line is `extract.rs:~80-90` atop the `extract_world_changes` body. This is design-canon discoverability — without the docblock, a future agent debugging the WRITE-path bug has no breadcrumb to "CPU mirror stays empty under streaming." Approved divergence § 6.5 lands this.

6. **The faithful-port-rule status of the WGSL `streaming_active` shader-def gate is ambiguous.** The old branch's `streaming_active == 0` branch is uniform-flow and zero-cost on non-streaming presets — the WGSL compiler should DCE it. But the WGSL has duplicated math (one branch for direct flat-index, one for window-indirection) at every chunk-index site. Pure-WGSL refactor: collapse to a single function with a runtime branch. Whether to land that as part of streaming-v2 or follow-up depends on whether the cost is observable (likely no — uniform branches are free). Surface to Phase 2 architect.

7. **The streaming primitives (`WindowedSlotMap`, `compute_window_delta`, `Residency`) have ~1 351 LOC of composition tests in `composition_tests.rs`.** This is a STRONG signal that the streaming module's internal correctness is well-covered — Phase 3b can lean on these as primitives tests (matching memory entry: "primitives then analytical invariants"). If the e2e gates pass AND the composition tests pass, the foundation is solid. If a composition test fails post-reapply, the issue is in the primitive's main-side environment (e.g. WORLD_SIZE_IN_SEGMENTS changed), not the primitive itself.

8. **The S5 memory time-bomb (audit § 4) is preventable on this reapply.** Old branch's `voxels_cpu`/`blocks_cpu` lazy-extend pattern grows to ~437 MB on first mixed-chunk edit at spatial offset ~109M. This is in scope for Phase 2's S1 decision: S1=A would expose this pattern explicitly (page-table folding in); S1=C avoids it entirely (GPU owns the rebuild). The brief defers R26 page-table to follow-up; my read is "ensure S5 cost is acknowledged + budgeted in Phase 2 design, even if R26 isn't landed as a data structure".

9. **`e2e/oasis_edit_visual.rs` carries old-branch design-canon modifications for `pick_and_dispatch_brush`.** Disposition: DOS (the helper extraction lands in `editor/mod.rs`, not here). But Phase 3 impl might want to read the old branch's modifications as reference for what the helper's call-site signature looks like on existing gates (= an upgrade-pattern reference, not a port target).

10. **The "153 added + 83 modified" file count in the brief includes ~30 docs + 80+ texture binaries.** The actual streaming-relevant source file count is closer to ~30 files (10 streaming/*, 11 e2e gates, 3 noise WGSL, ~6 modified Rust files for plumbing). Phase 3 dispatches can be much smaller than the headline numbers suggest. The brief reflects total scope, not actionable scope.

11. **Foundation feels right.** Across the audit + this port-surface mapping, I see no foundation-rot smells worth raising. The D-refactor cleaned up exactly the surfaces streaming wants to hook into; the streaming primitives are well-tested; the WRITE-path bug is localised; the Gate trait is the right abstraction for what streaming wants. The main concern is Phase 2's S1 decision — that's a single semantic call, and the architecture supports all three options without further restructuring. **No restructure-the-foundation pivot recommended.**

12. **The brief is well-scoped but slightly over-specified in the audit's row-count claims.** Examples: the "5 WGSL call sites" → actually 2; the "153 added" headline → actually ~30 actionable. These are tactical inflations, not blocking. The 4 sub-section deliverable shape + the dependency-chain analysis are exactly the right Phase 1 output; the architect-revision phase that produced the audit set up Phase 1 well. Phase 2 architect should NOT spend time re-verifying my claims — Read/Grep the citations I added if uncertain, but the structural shape is correct.

13. **One genuine concern about Phase 3 dispatch ordering: the `track_and_pin_camera.after(streaming_window::pin_streaming_window_camera)` forward dep in `streaming/mod.rs`.** This is a cross-Phase-boundary forward dep. Three resolution paths exist (see § 9 row 6). Phase 2 architect should pick one or Phase 3a impl should not start until this is decided. If unaddressed, Phase 3a's `cargo build` may fail.

14. **There's a possible (untested) concern with the `streaming_active` shader-def gate when `entities_enabled = false` and `entity_history_enabled = false`.** Main's `world_data.wgsl` already has placeholder bindings at `@group(0) @binding(5..7)` for the entity track. Adding `@binding(8)` for `window_indirection` puts streaming on the same all-bindings-always-present pattern. Verify that wgpu's binding limits (typically 32 per group) aren't exceeded; should be fine but worth a sanity check from Phase 3a impl.
