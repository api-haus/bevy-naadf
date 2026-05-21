//! Command-line options, parsed once and stored as a Bevy `Resource`
//! (`03-design.md` §4.1).
//!
//! Carries the production-meaningful knobs (`grid_preset`, `taa`,
//! `taa_ring_depth`, `gi`, `construction_config`, `spawn_test_entity`) and a
//! flat set of mode/phase booleans that drive the e2e harness dispatch from
//! `bin/e2e_render.rs`. At most one e2e flag is true at a time — the enum
//! collapse is deferred to a future Step 8 (D6+D7 paired) since it crosses
//! 11 mode files.

use bevy::prelude::*;

use crate::render;
use crate::{GiSettings, GridPreset, DEFAULT_TAA_RING_DEPTH};

/// Command-line options, parsed once and stored as a resource
/// (`03-design.md` §4.1).
///
/// Track A (`docs/orchestrate/feature-completeness/02a-design-vox-loading.md`
/// — Assumption #5) dropped `Copy` because [`GridPreset::Vox`] carries a
/// `PathBuf`. Every internal use is by-ref (`Res<AppArgs>` / `&AppArgs`); the
/// only by-value site is [`crate::build_app_with_args`], where a single move
/// suffices.
#[derive(Resource, Clone)]
pub struct AppArgs {
    /// Which hard-coded test grid to build (D2).
    pub grid_preset: GridPreset,
    /// Long-term TAA on/off. Default `true` (Phase A-2 turned this on; the
    /// Phase-A baseline kept it off, but that historic default is irrelevant
    /// now — both the production binary and the e2e harness boot with TAA
    /// active).
    pub taa: bool,
    /// The TAA sample-ring depth — the long-term-memory TAA history depth
    /// (`18-taa-fidelity.md` fix #3). The single config source of truth: it
    /// feeds BOTH the Rust buffer sizing (`render/taa.rs` — `taa_samples` is
    /// `pixel_count * taa_ring_depth`) AND the WGSL `#{TAA_SAMPLE_RING_DEPTH}`
    /// shader-def injected at pipeline specialisation (`render/pipelines.rs`),
    /// so the loop bounds / `% N` indexing in `taa.wgsl` agree byte-for-byte
    /// with the buffer size. Default [`DEFAULT_TAA_RING_DEPTH`] (32); 16 / 24
    /// are the VRAM-lever alternatives. Read on the render side via the
    /// `TaaRingConfig` render-world resource (`render::taa`).
    pub taa_ring_depth: u32,
    /// The Phase-B GI pipeline settings (`09-design-b.md` §3.8).
    pub gi: GiSettings,
    /// The Phase-C GPU-construction configuration (`15-design-c.md` §1.8,
    /// §2.1 W0 row). Same plumbing pattern as `taa_ring_depth`: this main-
    /// world field is the source of truth; `render::construction::
    /// ConstructionPlugin::build` mirrors it into the render sub-app as the
    /// `ConstructionConfig` `Resource` (via `From<&AppArgs>`).
    ///
    /// W0 default: GPU construction off / CPU fallback on. W1 flips
    /// `gpu_construction_enabled` after the bit-exact CPU/GPU oracle is
    /// green; W4 may flip `entities_enabled`. The CLI flags that mutate
    /// individual fields land per-workstream — W0 only exposes the struct.
    pub construction_config: render::construction::ConstructionConfig,
    /// Phase-C wave-3 — when `true`, [`crate::build_app`] adds a `Startup`
    /// system that spawns one fixture entity into
    /// [`render::construction::MainWorldEntities`] (a 4×4×4 emissive-voxel
    /// block at the world centre). Combined with
    /// `construction_config.entities_enabled = true`, this is the load-bearing
    /// `--entities` mode of `e2e_render`: the entity is uploaded each frame
    /// + rendered via `ray_tracing.wgsl::shoot_ray`'s entity sub-traversal
    /// branch, surfacing in the framebuffer as an extra hit on top of the
    /// world geometry.
    pub spawn_test_entity: bool,
    /// When `true`, the e2e driver runs the **resize-blackness reproduction
    /// test** instead of the standard WARMUP→MOTION→SETTLE→SHOOT flow.
    ///
    /// Permanent regression coverage for the GI-bounce-on-resize fix
    /// (`docs/orchestrate/naadf-bevy-port/18-taa-fidelity.md`
    /// `## GI-bounce-on-resize fix (2026-05-16)`). Boots at 800×600,
    /// settles, screenshots, hyprctl-resizes to 1920×1080, settles,
    /// screenshots, hyprctl-resizes to 2000×1000, settles, screenshots,
    /// then compares full-frame luma ratios against
    /// `E2E_RESIZE_MIN_LUMA_RATIO = 0.7`. Without the
    /// `MAX_INDIRECT_GROUPS` cap in `sample_refine.wgsl`, wgpu's
    /// indirect-validation pass zeros the `count_invalid_data` dispatch at
    /// the larger viewports → GI bounce disappears → ratio collapses to
    /// ~0.5. See [`crate::e2e::driver`].
    pub resize_test: bool,
    /// When `true`, the e2e driver swaps the default `assert_batch_6`
    /// region gates for the `--vox-e2e` "non-skybox" assertion. The
    /// default-scene gate rectangles (`solid_block_rect`, `emissive_rect`,
    /// etc.) are tuned for the hard-coded test grid's content layout, so
    /// they don't apply when [`GridPreset::Vox`] loaded a different scene.
    ///
    /// Permanent regression coverage for the `.vox` ingestion path landed
    /// in Track A (`docs/orchestrate/feature-completeness/03a-impl-vox-loading.md`)
    /// — the brief explicitly required an automated assert that the
    /// framebuffer captures something other than skybox after loading a
    /// `.vox` file through the production `--vox` path. See
    /// [`crate::e2e::vox_e2e`].
    pub vox_e2e_mode: bool,
    /// `02f-followup` — when `true`, the e2e driver runs the
    /// **oasis-edit-visual gate**: birdseye over a loaded Oasis VOX scene,
    /// screenshot A, programmatically erase a sphere at world centre via the
    /// runtime brush path, wait 5 s for the W2 GPU dispatch + GI / TAA to
    /// converge, screenshot B, assert framebuffer pixels around the erase
    /// projection meaningfully changed. Catches the regression class
    /// `--runtime-edit-mode`'s record-counter gate misses: edits land in the
    /// W2 batch but never reach the framebuffer (the `81171f9` regression).
    /// See [`crate::e2e::oasis_edit_visual`].
    pub oasis_edit_visual_mode: bool,
    /// `03g` — when `true`, the e2e driver runs the **small-edit-visual
    /// gate**: birdseye over the default test grid, screenshot A,
    /// programmatically place a single 1×1×1 voxel via the runtime
    /// `cube_brush` path with radius=1, count non-empty voxels before vs
    /// after (must differ by exactly +1 — catches Mode 2 phantom-voxel
    /// bugs), wait for W2 / W3 / TAA convergence, screenshot B, assert
    /// framebuffer changed in the click bbox AND did NOT change in
    /// adjacent bboxes (catches Mode 1 AADF-skip cross-section bugs). See
    /// [`crate::e2e::small_edit_visual`].
    pub small_edit_visual_mode: bool,
    /// `2026-05-17` — when `true`, the e2e driver runs the
    /// **small-edit-repro gate**: load the Oasis VOX fixture, pin the camera
    /// to a user-captured pose, programmatically place a single 1×1×1 voxel
    /// at the user-captured brush position, then assert the post-edit
    /// framebuffer contains NO pitch-black (RGB == 0,0,0) pixels. Catches
    /// the user-reported "small edits render as inverted black shapes"
    /// regression that `--small-edit-visual` does not catch. See
    /// [`crate::e2e::small_edit_repro`].
    pub small_edit_repro_mode: bool,
    /// `vox-gpu-rewrite W5.3-fix Stage 1` — when `true`, the e2e driver runs
    /// the **vox-gpu-construction production-path gate**: load the Oasis VOX
    /// fixture through `install_vox_in_fixed_world`'s W5 GPU producer chain
    /// (Stage 2 consolidation 2026-05-18: the production install path is now
    /// the ONLY install path; `gpu_construction_enabled = true` is the only
    /// remaining knob), pin the camera to C#'s literal `(500, 200, 40)` voxel spawn
    /// (`WorldRender.cs:48-49`), capture frame A, dispatch a sphere brush
    /// directly in front of the camera, wait ~5 s for W2 / GI / TAA to
    /// converge, capture frame B, assert the per-pixel RGB Δ over a central
    /// rect exceeds the floor (the `--oasis-edit-visual` assertion shape).
    ///
    /// The gate routes through the same `OasisWarmup → OasisShootBefore →
    /// OasisApplyEdit → OasisWaitPostEdit → OasisShootAfter → OasisAssert`
    /// driver phases as `--oasis-edit-visual` (the brush + capture +
    /// assertion mechanics are identical), but the camera and brush
    /// position are mode-specific. The flag IS load-bearing: it deviates
    /// from Q3 (`docs/orchestrate/vox-gpu-rewrite/01-context.md`) which
    /// rejected this flag, but the user's "why the fuck does this 'e2e'
    /// test avoid the same production path?" frustration justifies the
    /// deviation — the production-path-faithful gate is more valuable than
    /// preserving Q3.
    pub vox_gpu_construction_mode: bool,
    /// `vox-gpu-rewrite W5.3-fix Stage 4` — when `true`, the e2e driver runs a
    /// **CPU oracle render phase** for the `--vox-gpu-oracle` gate: load Oasis
    /// via the legacy `install_vox_sized_to_model` path (the known-good CPU
    /// renderer used by `--oasis-edit-visual`), pin a shared in-world camera
    /// pose, warm up, capture a single screenshot to `oracle_cpu.png`, then
    /// exit. The oracle gate's compare phase reads this PNG and the matching
    /// `oracle_gpu.png` from disk and asserts per-pixel diff < small floor.
    /// See [`crate::e2e::vox_gpu_oracle`].
    pub vox_gpu_oracle_cpu_phase: bool,
    /// `vox-gpu-rewrite W5.3-fix Stage 4` — when `true`, the e2e driver runs a
    /// **GPU producer render phase** for the `--vox-gpu-oracle` gate: load
    /// Oasis via `install_vox_in_fixed_world` (the W5 GPU producer chain), pin
    /// the SAME camera pose as the CPU oracle phase (in world voxel coords;
    /// the camera position must hit the first XZ tile of Oasis so the GPU
    /// tiling collapses to the same voxel data the CPU oracle holds), warm up,
    /// capture a single screenshot to `oracle_gpu.png`, then exit. See
    /// [`crate::e2e::vox_gpu_oracle`].
    pub vox_gpu_oracle_gpu_phase: bool,
    /// web-vox-async-loading 2026-05-18 follow-up Step 8 / Q5 — when `true`,
    /// boots the e2e harness with `GridPreset::Empty` (skybox baseline) and
    /// captures a single screenshot to `vox_web_parity_skybox.png`. The
    /// `--vox-web-parity` top-level mode spawns this as a subprocess.
    pub vox_web_parity_skybox_phase: bool,
    /// web-vox-async-loading 2026-05-18 follow-up Step 8 / Q5 — when `true`,
    /// boots the e2e harness with `GridPreset::Vox { path: oasis }` (the
    /// production W5 GPU producer chain) and captures a single screenshot to
    /// `vox_web_parity_loaded.png`. The `--vox-web-parity` top-level mode
    /// spawns this as a subprocess; the compare phase SSIM-asserts the two
    /// captured PNGs are dissimilar.
    pub vox_web_parity_loaded_phase: bool,
    /// 2026-05-19 — when `true`, boots the e2e harness with
    /// `GridPreset::Vox { path: oasis.cvox }` through the production W5 GPU
    /// producer chain, pins the camera at the C#-faithful horizon pose
    /// (`InitialCameraPose::from_world_voxels(WORLD_SIZE_IN_VOXELS)`), and
    /// captures `vox_horizon_native.png` at a 1280×720 window — the
    /// resolution the Playwright cross-target SSIM gate compares against.
    /// See [`crate::e2e::vox_horizon_parity`].
    pub vox_horizon_native_phase: bool,

    // --- streaming-v2 Phase 3b — streaming preset CLI knobs + gate flags ---
    /// streaming-v2 Phase 3b — when `true`, dispatches the
    /// [`crate::e2e::streaming_window`] gate (first consumer of the
    /// dormant `e2e::gate::Gate` trait per approved divergence § 6.1).
    /// Boots the App with `GridPreset::ProceduralStreaming` (unless the user
    /// overrides `--grid-preset`), runs the standard driver, asserts the
    /// streaming residency cold-started + the framebuffer carries non-trivial
    /// terrain luminance.
    pub streaming_window_mode: bool,
    /// streaming-v2 Phase 3c — when `true`, dispatches the
    /// [`crate::e2e::streaming_mouse_pick`] gate (second consumer of the
    /// `Gate` trait). Synthetic-cursor click through
    /// `editor::pick_and_dispatch_brush` at the framebuffer centre; asserts
    /// the analytical `hover_hit + brush_fired` clause AND the framebuffer
    /// pixel-delta floor. Routes through the
    /// `OasisWarmup → OasisShootBefore → OasisApplyEdit → OasisWaitPostEdit
    /// → OasisShootAfter → OasisAssert` driver phases (which the gate
    /// piggybacks on by setting `oasis_edit_visual_mode = true` in its
    /// defaults overlay), with the OasisApplyEdit phase dispatching the
    /// mouse-pick instead of the oasis erase brush.
    pub streaming_mouse_pick_mode: bool,
    /// streaming-v2 Phase 3h-gate — when `true`, dispatches the
    /// [`crate::e2e::streaming_window_shift`] gate. Boots
    /// `GridPreset::ProceduralStreaming`, captures frame A at the boot
    /// residency origin, forces a `+1` segment X window-origin shift via
    /// `WindowedSlotMap::set_origin` WITHOUT moving the camera in world
    /// space, then captures frame B at the IDENTICAL absolute camera pose.
    /// Any A→B pixel delta is attributable to the origin shift (zero camera
    /// parallax) — the gate captures symptom 2 ("every reposition the world
    /// moves forward"). Routes through a dedicated driver fast-path
    /// (`StreamingWindowShift*` phases).
    pub streaming_window_shift_mode: bool,
    /// streaming-v2 Phase 3b — `GridPreset::ProceduralStreaming` noise preset
    /// id (currently only `0 = SimpleTerrain` is wired in chunk_source).
    pub noise_preset: u32,
    /// streaming-v2 Phase 3b — noise seed for the streaming preset's
    /// chunk_source (`crate::streaming::chunk_source::NoiseChunkSource::
    /// from_seed`).
    pub noise_seed: i32,
    /// streaming-v2 Phase 3b — sea-level cutoff for the streaming preset's
    /// terrain noise; voxels below `sea_level` are biased solid, above are
    /// biased empty. Mirrors C# `WorldGenerator`'s threshold semantics.
    pub sea_level: f32,
    /// streaming-v2 Phase 3b — terrain amplitude (vertical scale) for the
    /// streaming preset's noise.
    pub terrain_amplitude: f32,
    /// streaming-v2 Phase 3b — VRAM budget in MiB. The streaming install
    /// path's `assert_vram_budget_sufficient` pre-flight panics with a clear
    /// message if the chosen budget is below the streaming slab total
    /// (chunks + blocks + voxels + indirection at full residency).
    pub vram_budget_mib: u32,
    /// streaming-v2 Phase 3b — max segments admitted per frame by the
    /// residency driver. Default 4 → cold-start drains 512 slots in ~128
    /// frames.
    pub max_segments_per_frame: u32,
}

impl Default for AppArgs {
    fn default() -> Self {
        Self {
            grid_preset: GridPreset::default(),
            taa: true,
            taa_ring_depth: DEFAULT_TAA_RING_DEPTH,
            gi: GiSettings::default(),
            construction_config: render::construction::ConstructionConfig::default(),
            spawn_test_entity: false,
            resize_test: false,
            vox_e2e_mode: false,
            oasis_edit_visual_mode: false,
            small_edit_visual_mode: false,
            small_edit_repro_mode: false,
            vox_gpu_construction_mode: false,
            vox_gpu_oracle_cpu_phase: false,
            vox_gpu_oracle_gpu_phase: false,
            vox_web_parity_skybox_phase: false,
            vox_web_parity_loaded_phase: false,
            vox_horizon_native_phase: false,
            // streaming-v2 Phase 3b — non-streaming defaults.
            streaming_window_mode: false,
            streaming_mouse_pick_mode: false,
            streaming_window_shift_mode: false,
            noise_preset: 0,
            noise_seed: 42,
            sea_level: 256.0,
            terrain_amplitude: 64.0,
            // 4 GiB — sized comfortably above the streaming slab total for
            // the canonical `(16, 2, 16)` residency window. The pre-flight
            // panics if this drops below the actual slab requirement.
            vram_budget_mib: 4096,
            max_segments_per_frame: 4,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `AppArgs::default().taa_ring_depth` MUST be the documented default
    /// (`18-taa-fidelity.md` fix #3): a mismatch between the const + the
    /// default would mean the WGSL shader-def and the Rust buffer sizing
    /// disagree by default, which is silent TAA ring corruption.
    #[test]
    fn default_taa_ring_depth_is_32() {
        assert_eq!(DEFAULT_TAA_RING_DEPTH, 32);
        assert_eq!(AppArgs::default().taa_ring_depth, DEFAULT_TAA_RING_DEPTH);
    }

    /// The ring depth must stay in the supported VRAM-lever range — 16 / 24 /
    /// 32 are the three values the design records (`01-context.md` §2c /
    /// `design-exploration-qa.md` §6 + the `18-taa-fidelity.md` fix #3
    /// supersession). Pin the default at 32 so future edits do not silently
    /// roll back to the old 16-deep value.
    #[test]
    fn default_taa_ring_depth_is_a_supported_lever_value() {
        let depth = AppArgs::default().taa_ring_depth;
        assert!(
            matches!(depth, 16 | 24 | 32),
            "taa_ring_depth = {depth} is not one of the supported 16/24/32 lever values"
        );
    }
}
