//! The windowed end-to-end render-test harness (`e2e-render-test.md`).
//!
//! A single deterministic invocation — `cargo run --bin e2e_render` — that
//! boots the **real** `DefaultPlugins` + `WinitPlugin` windowed app (the same
//! wiring as `main.rs`, via the shared [`crate::build_app`]), runs the render
//! graph for a fixed frame budget, reads the on-screen window's framebuffer
//! back, runs region/statistic assertions plus a `PipelineCache` error scan,
//! and exits 0 on success / non-zero on failure.
//!
//! It exists to catch WGSL/shader/naga-oil/pipeline/bind-group errors that
//! `cargo build`/`cargo test` miss — those compile only at runtime. It
//! **replaces the open-ended live smoke-run** as the verification step for this
//! project's impl agents (`e2e-render-test.md` §10): the run is bounded and
//! self-terminating, so the agent runs it *once* and reads the exit code — no
//! rebuild→rerun loop.
//!
//! Module layout (`e2e-render-test.md` §9):
//! - [`driver`] — the bounded-frame state-machine system + the `AppExit` write.
//! - [`readback`] — `Screenshot::primary_window()` + the capture observer.
//! - [`checks`] — the batch-agnostic `PipelineCache` scan + node-dispatch check.
//! - [`framebuffer`] — the format-aware `Framebuffer` wrapper + region helpers.
//! - [`gates`] — the per-batch region gates, the camera pose, `CURRENT_BATCH`.

pub mod checks;
pub mod driver;
pub mod farlands_walkback;
pub mod framebuffer;
pub mod gates;
pub mod noise_static_world;
pub mod oasis_edit_visual;
pub mod readback;
pub mod small_edit_repro;
pub mod small_edit_visual;
pub mod streaming_aadf_parity;
pub mod streaming_cold_start;
pub mod streaming_edit;
pub mod streaming_framebuffer_diff;
pub mod streaming_mouse_pick;
pub mod streaming_multi_edit;
pub mod streaming_taa_shift_noise;
pub mod vox_e2e;
pub mod streaming_window;
pub mod vox_gpu_construction;
pub mod vox_gpu_oracle;
pub mod wgsl_noise_oracle;

use bevy::camera::Hdr;
use bevy::core_pipeline::tonemapping::Tonemapping;
use bevy::prelude::*;
use bevy::render::{Render, RenderApp, RenderSystems};
use bevy::winit::{UpdateMode, WinitSettings};

use crate::camera::position_split::PositionSplit;
use crate::e2e::checks::{scan_pipeline_errors_render_system, PipelineScanResult};

// --- Frame-budget constants (`e2e-render-test.md` §3.3, §4.1, §5.2) --------

/// Fixed e2e window resolution — small + fixed so the readback is fast, the GI
/// dispatch is cheap, and every `pixel_count`-sized buffer is identical
/// run-to-run (`e2e-render-test.md` §4.2 / §9). 256² is large enough for stable
/// region gates.
pub const E2E_WIDTH: u32 = 256;
/// Fixed e2e window resolution height — see [`E2E_WIDTH`].
pub const E2E_HEIGHT: u32 = 256;

/// Render frames the driver counts in the `WARMUP` phase — static at the fixed
/// pose, before the camera starts moving (`e2e-render-test.md` §3.3 / §4.1).
///
/// Comfortably above the resource-build latency (~3 frames: extract the world,
/// prepare GPU resources, first full graph execution) with margin for the
/// camera-history ring to spin up. With `synchronous_pipeline_compilation:
/// true` (`AppConfig::e2e`) every pipeline a render node queues is resolved to
/// `Ok`/`Err` the same frame it is queued — so by the time `WARMUP` ends every
/// render-graph pipeline has been **created**, which is exactly what the §3.1
/// `PipelineCache` scan needs (R3). If a future batch adds a pipeline still
/// `Queued` at the scan, the fix is bumping this const, not a redesign.
///
/// **Phase B GI accumulation requirement (2026-05-15).** NAADF's compressed-
/// ReSTIR GI is a *temporal* algorithm: `renderGlobalIllum` writes lit/unlit
/// samples into the 128-frame `sample_counts` accumulation ring, and
/// `renderSampleRefine`'s `refineBuckets` has a hard gate
/// (`renderSampleRefine.fx:411` — `if (newValidCount + newInvalidCount < 12)
/// curCompressedIndex = 0`) that zeros a bucket's compressed output until it
/// has accumulated ≥12 samples across the temporal window. With the original
/// 8-frame budget the ring barely filled — buckets never reached the 12-sample
/// threshold, `valid_samples_compressed` stayed empty, and
/// `renderSpatialResampling`'s reservoir loop found `bucket_valid_stored == 0`
/// for every bucket ⇒ NO indirect GI bounce composited into `final_color` (only
/// the negligible independent sun sample survived). The GI pipeline is a
/// faithful port — it simply needs the frame budget a temporal-accumulation
/// renderer requires. 96 frames is comfortably past the up-to-64-frame
/// `computeValidHistory` ring-capacity window, so the buckets fully populate
/// and the GI bounce converges to a stable, visible result.
pub const E2E_WARMUP_FRAMES: u32 = 96;

/// Render frames the driver counts in the `MOTION` phase — the camera sweeps a
/// deterministic open path ([`gates::e2e_orbit_camera_transform`]) from the
/// motion-start pose to the fixed readback pose, exercising the TAA
/// camera-motion reprojection (`10-impl-b.md` — TAA shadow decay-to-black
/// coverage).
///
/// 48 frames over the full ~95°-yaw + large radius/height sweep is a brisk
/// ~2°/frame camera move with a substantial per-frame translation step — every
/// frame is a real, demanding reprojection step (the regime the TAA
/// reprojection path must hold the GI bounce through), while still being slow
/// enough that the recent-frame history overlaps the current frame (so the
/// reprojection genuinely *runs* rather than every sample disoccluding off
/// screen). The path is open: frame 48 lands exactly on the fixed readback
/// pose, which the camera has never been static at.
pub const E2E_MOTION_FRAMES: u32 = 48;

/// Render frames the driver counts in the `SETTLE` phase — static at the fixed
/// readback pose, immediately after the camera stops moving.
///
/// Kept at the **bare minimum (1 frame)** on purpose. The readback pose is one
/// the camera has never been static at; a faithful TAA reprojection has carried
/// the GI bounce here through the motion and the shadowed/indirect regions are
/// still GI-lit, a broken reprojection has decayed them to black during the
/// move and they are still black. The decay must be caught *immediately* after
/// the motion — every extra static frame lets the static-camera running average
/// re-converge from same-pose `taa_samples` and washes the regression out (the
/// same masking trap a long settle / a closed orbit / an eased path has). 1
/// frame is just enough to guarantee the camera is cleanly at the `t == 1`
/// readback pose for one rendered frame before `SHOOT` captures it.
pub const E2E_SETTLE_FRAMES: u32 = 1;

/// The fixed directory every run writes its readback screenshot PNG(s) into
/// (`e2e-render-test.md` Implementation log — 2026-05-14 screenshot-to-disk
/// addition). Relative to the worktree root (`cargo run` cwd); `target/` is
/// already gitignored and persists across runs. The directory is created on
/// demand. An orchestrator/agent can `Read` the PNGs here for visual analysis.
pub const E2E_SCREENSHOT_DIR: &str = "target/e2e-screenshots";

/// The stable filename of the final asserted readback frame inside
/// [`E2E_SCREENSHOT_DIR`] — overwritten every run, so the path is fixed and
/// documented. The harness reads back exactly one frame (the final asserted
/// frame), so this single file is the whole screenshot output.
pub const E2E_SCREENSHOT_LATEST: &str = "e2e_latest.png";

/// Max extra frames the driver waits in the `DRAIN` phase for the async
/// `Screenshot` capture to deliver (`e2e-render-test.md` §5.2, R2).
///
/// `Screenshot::primary_window()` capture is async — it "may not be available
/// immediately after the frame the component is spawned on". This bound is
/// generous precisely so a slow-but-working readback is not a false failure; if
/// the capture never arrives within it, *that* is a correct failure ("no
/// framebuffer produced — the render path never delivered a frame").
pub const E2E_DRAIN_FRAMES: u32 = 8;

// --- Resize-test constants
// (`docs/orchestrate/naadf-bevy-port/18-taa-fidelity.md`
//  `## GI-bounce-on-resize fix (2026-05-16)`) -----------------------------
//
// Three-step resize: boot at 800×600, resize to 1920×1080, resize to 2000×1000.
// Each step waits 5 wall-clock seconds before screenshotting. The bounded
// e2e driver has no wall clock; it only counts `Update` ticks. With vsync the
// present mode defaults to FIFO, so on a 60 Hz display the harness ticks at
// ~60 fps and the conversion below gives the user's spec: 5 s × 60 fps = 300
// ticks. On other refresh rates the constants approximate the spec rather
// than match it.

/// Boot width for the resize-test window (user spec: "start the game in
/// 800×600"). At 60 fps the harness reaches the first screenshot after
/// [`E2E_RESIZE_LAUNCH_SETTLE_FRAMES`] ticks ≈ 5 s post-launch.
pub const E2E_RESIZE_BOOT_WIDTH: u32 = 800;
/// Boot height for the resize-test window — see [`E2E_RESIZE_BOOT_WIDTH`].
pub const E2E_RESIZE_BOOT_HEIGHT: u32 = 600;

/// First resize target (user spec: "resize it to 1920×1080").
pub const E2E_RESIZE_A_WIDTH: u32 = 1920;
/// First resize target height — see [`E2E_RESIZE_A_WIDTH`].
pub const E2E_RESIZE_A_HEIGHT: u32 = 1080;

/// Second resize target (user spec: "resize it to 2000×1000").
pub const E2E_RESIZE_B_WIDTH: u32 = 2000;
/// Second resize target height — see [`E2E_RESIZE_B_WIDTH`].
pub const E2E_RESIZE_B_HEIGHT: u32 = 1000;

/// Render frames between window launch and the first (initial-baseline)
/// screenshot. ≈ 5 s at 60 fps; gives the rings time to fill.
pub const E2E_RESIZE_LAUNCH_SETTLE_FRAMES: u32 = 300;

/// Render frames between each `hyprctl resizewindowpixel` and the
/// corresponding post-resize screenshot. ≈ 5 s at 60 fps. Conservative wait;
/// the user-observed recovery window for the TAA/GI ring drain is
/// fractions-of-a-second to ~1-2 s, so by 5 s the rings should be refilled
/// on a healthy build.
pub const E2E_RESIZE_WAIT_FRAMES: u32 = 300;

/// The minimum post-resize / initial luma ratio at which a single resize
/// step passes. Per the dispatch brief: a ≥ 30% full-frame luma drop fails.
/// Healthy ratio ≈ 1.0; the prior bug-reproducing run showed a 54% drop
/// (ratio ≈ 0.46), well below this threshold.
pub const E2E_RESIZE_MIN_LUMA_RATIO: f32 = 0.7;

/// Filenames for the three screenshots saved by the resize-test (alongside
/// [`E2E_SCREENSHOT_LATEST`] inside [`E2E_SCREENSHOT_DIR`]).
pub const E2E_RESIZE_INITIAL_PNG: &str = "resize_initial.png";
pub const E2E_RESIZE_A_PNG: &str = "resize_a.png";
pub const E2E_RESIZE_B_PNG: &str = "resize_b.png";

// --- App wiring -----------------------------------------------------------

/// Wire the e2e-specific systems + resources into the app (called by
/// [`crate::build_app`] when `AppConfig::add_e2e_systems` is set).
///
/// This is the "e2e systems on" delta (`e2e-render-test.md` §2.2 point 2 & 4):
/// the `WinitSettings::game()`-style `Continuous`-in-both-modes update mode, the
/// bounded-frame driver + readback resources, and the fixed-pose camera spawn
/// (replacing the production `setup_camera`).
pub fn add_e2e_systems(app: &mut App) {
    // The cross-world `PipelineCache`-scan channel — inserted (cloned) into
    // *both* the main world and the `RenderApp` so the render-world scan system
    // writes and the main-world `ASSERT` step reads (`checks.rs` module docs).
    let pipeline_scan = PipelineScanResult::default();

    app
        // `UpdateMode::Continuous` in *both* focused and unfocused modes
        // (`e2e-render-test.md` §2.2 point 2, R8): the default `WinitSettings`
        // drops to `reactive_low_power` when the window loses focus, and a
        // `Reactive` mode only ticks on events — which would stall the bounded
        // frame loop if the e2e window never gains focus on a busy desktop.
        // `Continuous` guarantees the app ticks every frame regardless of
        // focus, so the fixed frame budget advances deterministically and the
        // run still terminates. This is `WinitSettings::game()`'s shape with
        // unfocused also `Continuous`.
        .insert_resource(WinitSettings {
            focused_mode: UpdateMode::Continuous,
            unfocused_mode: UpdateMode::Continuous,
        })
        .insert_resource(pipeline_scan.clone())
        .init_resource::<readback::E2eScreenshot>()
        .init_resource::<driver::E2eState>()
        .init_resource::<driver::E2eOutcome>()
        .init_resource::<driver::ResizeTestState>()
        .init_resource::<oasis_edit_visual::OasisEditVisualState>()
        .init_resource::<small_edit_visual::SmallEditVisualState>()
        .init_resource::<small_edit_repro::SmallEditReproState>()
        .init_resource::<vox_gpu_oracle::VoxGpuOracleState>()
        .init_resource::<farlands_walkback::FarlandsState>()
        .add_systems(Startup, setup_e2e_camera)
        // The driver owns the deterministic camera motion — it writes the
        // camera `Transform` + `PositionSplit` during the `MOTION` / `SETTLE`
        // phases. It must run *before* `sync_position_split` (and thus before
        // `update_camera_history`, which is `.after(sync_position_split)`) so
        // this frame's first-hit / TAA-reproject / camera-history all see the
        // new pose the same frame the driver sets it — no one-frame lag
        // between the camera rotation and its `PositionSplit` origin.
        //
        // `02f-followup` — `pin_oasis_camera` runs `.after(driver::e2e_driver)`
        // so the birdseye pose overrides whatever the driver wrote, but
        // still BEFORE `sync_position_split` so the rest of the frame sees
        // the pinned pose.
        .add_systems(
            Update,
            (
                driver::e2e_driver,
                oasis_edit_visual::pin_oasis_camera.after(driver::e2e_driver),
                small_edit_visual::pin_small_edit_camera.after(driver::e2e_driver),
                small_edit_repro::pin_small_edit_repro_camera.after(driver::e2e_driver),
                // vox-gpu-rewrite W5.3-fix Stage 1 — runs `.after(pin_oasis_camera)`
                // so the C# `(500, 200, 40)` pose overrides the birdseye that
                // `pin_oasis_camera` writes (the vox-gpu-construction gate
                // shares the Oasis driver flow but needs a different camera).
                vox_gpu_construction::pin_vox_gpu_construction_camera
                    .after(oasis_edit_visual::pin_oasis_camera),
                // vox-gpu-rewrite W5.3-fix Stage 4 — oracle gate's shared
                // camera pin. Runs `.after(pin_oasis_camera)` for the same
                // reason `pin_vox_gpu_construction_camera` does (overrides
                // the birdseye write the Oasis pin emits when oasis-mode
                // fast-path triggers).
                vox_gpu_oracle::pin_vox_gpu_oracle_camera
                    .after(oasis_edit_visual::pin_oasis_camera),
                // streaming-world Phase 2 — pin the camera at Pose A or
                // Pose B based on the `CAMERA_WALKED` latch. Runs `.after`
                // pin_oasis_camera for the same reason (overrides the
                // birdseye pose when oasis-mode fast-path triggers; the
                // streaming gate routes via oasis_edit_visual_mode = true).
                streaming_window::pin_streaming_window_camera
                    .after(oasis_edit_visual::pin_oasis_camera),
                // streaming-world Phase 2.10
                // (`03l-diagnosis-hitch-and-view-distance.md` punch-list
                // items 4 + 5) — per-frame walk timing telemetry + mid-walk
                // framebuffer capture. Runs `.after(pin_streaming_window_camera)`
                // so it sees the same tick state the pin system reads.
                streaming_window::record_walk_metrics_and_capture_mid_walk
                    .after(streaming_window::pin_streaming_window_camera),
                // streaming-world Phase 2.11
                // (`03n-diagnosis-aadf-building.md` punch-list item 4) —
                // post-walk request_snapshot Update system for the
                // chunks_buffer readback used by the parity gate.
                // Inactive on non-parity gates (early-returns on
                // `args.streaming_aadf_parity_mode = false`).
                streaming_aadf_parity::request_snapshot_after_walk
                    .after(streaming_window::pin_streaming_window_camera),
                // streaming-world Phase 2.13
                // (`03r-diagnosis-cold-start-gap.md` MUST-2) — request
                // the chunks_buffer snapshot once the warmup completes
                // and the driver enters the Oasis Shoot* / Apply / Wait
                // phases. Reuses the parity gate's readback infrastructure
                // (chunks_buffer + indirection table) but triggers
                // EARLIER (warmup-complete vs walk-complete) so the
                // snapshot captures cold-start state BEFORE any
                // camera-walk eviction takes the camera-row segments
                // out of the window. Inactive on non-cold-start gates
                // (early-returns on `args.streaming_cold_start_mode = false`).
                streaming_cold_start::request_snapshot_after_warmup
                    .after(streaming_window::pin_streaming_window_camera),
                // streaming-world Phase 2.4 — pin the camera at the static
                // preset's centre pose. Runs `.after(pin_oasis_camera)` for
                // the same reason (overrides the birdseye pose; the
                // noise-static gate routes via oasis_edit_visual_mode = true).
                noise_static_world::pin_noise_static_camera
                    .after(oasis_edit_visual::pin_oasis_camera),
            )
                .before(crate::camera::sync_position_split),
        )
        // streaming-world Phase 2.12 (`02e-design-phase-2-12.md` § A,
        // MUST-3) — registered as a separate `add_systems` call because
        // the prior tuple is already at Bevy 0.19's tuple-overload limit
        // (11 items; adding a 12th overflows the IntoScheduleConfigs
        // tuple impl). Same ordering constraints: runs `.after(pin_oasis_camera)`
        // (to override the birdseye when oasis-mode fast-path triggers,
        // same rationale as the streaming-window and noise-static-world
        // pin systems) and `.before(sync_position_split)` (so the rest of
        // the frame sees the pinned pose). Inactive on non-framebuffer-
        // diff gates (early-returns on the per-phase flags).
        .add_systems(
            Update,
            streaming_framebuffer_diff::pin_streaming_framebuffer_camera
                .after(oasis_edit_visual::pin_oasis_camera)
                .before(crate::camera::sync_position_split),
        )
        // taa-hash-world-identity Phase O
        // (`docs/orchestrate/taa-hash-world-identity/02-design.md` § "Design —
        // new e2e gate streaming-taa-shift-noise") — registered as a separate
        // `add_systems` call because the prior tuple is already at the 11-item
        // Bevy 0.19 tuple-overload limit. Detects the first residency origin-
        // shift tick during the walk and captures 8 framebuffers around it
        // (offsets N..N+3 transient + N+5..N+8 baseline). Inactive on
        // non-shift-noise gates (early-returns on the mode flag). Runs
        // `.after(pin_streaming_window_camera)` so the camera-walk delta has
        // landed before we read the residency origin.
        .add_systems(
            Update,
            streaming_taa_shift_noise::record_shift_transient_frames
                .after(streaming_window::pin_streaming_window_camera)
                .before(crate::camera::sync_position_split),
        )
        // streaming-edit-w2 (`docs/orchestrate/streaming-edit-w2/03-design.md`
        // § 6.2) — content-decode edit gate. Two Update systems:
        // - `request_pre_brush_snapshot` fires the pre-brush GPU readback
        //   when the driver enters OasisDrainBefore (post-warmup, pre-edit
        //   steady state).
        // - `apply_brush_and_request_post_snapshot` invokes the production
        //   `sphere_brush` at OasisApplyEdit (mirroring how
        //   `oasis_edit_visual::apply_erase_brush` is called from the
        //   driver) and fires the post-brush GPU readback at
        //   OasisDrainAfter.
        // Both run `.after(streaming_window::pin_streaming_window_camera)`
        // so the same camera-walk tick state is observed (mirrors
        // `streaming_aadf_parity::request_snapshot_after_walk`'s
        // ordering). Registered as a separate `add_systems` call because
        // the main Update tuple is at Bevy 0.19's 11-item limit. Inactive
        // on non-streaming-edit gates (early-returns on the mode flag).
        .add_systems(
            Update,
            (
                streaming_edit::request_pre_brush_snapshot
                    .after(streaming_window::pin_streaming_window_camera),
                streaming_edit::apply_brush_and_request_post_snapshot
                    .after(streaming_window::pin_streaming_window_camera),
                // streaming-edit-w2 round 4 — walkback + birdseye
                // pre-warm driver. Runs `.after(streaming_window::
                // pin_streaming_window_camera)` so its writes to
                // `CameraAbsolutePosition` land AFTER the pin's
                // Transform write (and are then folded by
                // `track_and_pin_camera` which runs `.after(pin_streaming_
                // window_camera)`). Stages A-I within the system itself
                // drive the +50k/-50k walkback + birdseye pose cycle
                // that precedes the pre-brush capture (see docstring on
                // the system). Inactive on non-streaming-edit gates.
                streaming_edit::streaming_edit_pre_warm_driver
                    .after(streaming_window::pin_streaming_window_camera),
            )
                .before(crate::camera::sync_position_split),
        )
        // streaming-edit-w2 round 4 — birdseye rotation pin. Sets the
        // camera's `Transform.rotation` to look DOWN at the brush coord
        // once the walkback driver reaches Stage H (birdseye pose).
        // Translation is owned by `track_and_pin_camera` (re-pinned from
        // `CameraAbsolutePosition` which the walkback driver writes at
        // Stage H); we only touch rotation here so the spawn-pose
        // rotation doesn't persist into the post-Stage-H captures.
        // Mirrors `farlands_walkback::pin_farlands_camera`'s rotation-only
        // pin pattern (`.after(track_and_pin_camera)`). Inactive on
        // non-streaming-edit gates AND inactive until
        // `PRE_WARM_BIRDSEYE_POSED == true`.
        .add_systems(
            Update,
            streaming_edit::pin_streaming_edit_birdseye
                .after(crate::streaming::track_and_pin_camera)
                .before(crate::camera::sync_position_split),
        )
        // streaming-edit-mousepaint orchestration Phase 1
        // (`docs/orchestrate/streaming-edit-mousepaint/`) — synthetic-cursor
        // mouse-pick gate. Reuses the streaming-edit walkback + birdseye
        // pre-warm (inherited via `apply_streaming_mouse_pick_defaults`'s
        // call to `apply_streaming_edit_defaults`), but at OasisApplyEdit
        // drives the mouse-pick through the extracted
        // `editor::pick_and_dispatch_brush` helper INSTEAD OF
        // `streaming-edit`'s direct `cube_brush` call. Inactive on
        // non-streaming-mouse-pick gates (early-returns on the mode flag).
        // Runs `.after(streaming_window::pin_streaming_window_camera)` so
        // the same camera-walk tick state is observed (mirror of
        // `streaming_edit::apply_brush_and_request_post_snapshot`'s
        // ordering).
        .add_systems(
            Update,
            streaming_mouse_pick::apply_mouse_pick_and_capture_result
                .after(streaming_window::pin_streaming_window_camera)
                .before(crate::camera::sync_position_split),
        )
        // streaming-edit-mousepaint orchestration **pivot phase**
        // (`docs/orchestrate/streaming-edit-mousepaint/03-gate-hardening.md`) —
        // hardened multi-edit gate. Inherits the streaming-edit walkback +
        // birdseye pre-warm (via `apply_streaming_multi_edit_defaults` calling
        // through to `apply_streaming_edit_defaults`), but at OasisApplyEdit
        // fires a SEQUENCE of brushes (erase-cube → 3× sphere → 3× cube)
        // through direct `editor::tools::{cube_brush,sphere_brush}` calls
        // INSTEAD OF `streaming-edit`'s single direct `cube_brush` call.
        // Inactive on non-streaming-multi-edit gates (early-returns on the
        // mode flag). Same ordering shape as the streaming-mouse-pick gate
        // above (mirrors `streaming_edit::apply_brush_and_request_post_
        // snapshot`'s `.after(streaming_window::pin_streaming_window_camera)`
        // → `.before(sync_position_split)` chain).
        .add_systems(
            Update,
            streaming_multi_edit::apply_multi_edit_and_capture
                .after(streaming_window::pin_streaming_window_camera)
                .before(crate::camera::sync_position_split),
        )
        // farlands-precision Phase 08 — farlands-walkback gate. Capture-only
        // gate that performs a per-distance teleport / settle / capture
        // sweep along +X. The pin + driver systems are registered in a
        // separate `add_systems` call because the prior tuples are at
        // Bevy 0.19's tuple-overload limit (11 items).
        //
        // Ordering:
        // - `pin_farlands_camera` writes only `Transform.rotation` (the
        //   look direction). It runs `.after(crate::streaming::track_and_pin_camera)`
        //   so the latter has already settled `Transform.translation` to
        //   the current `CameraAbsolutePosition`'s window-local frame for
        //   this tick. Both systems are `.before(sync_position_split)` so
        //   `PositionSplit` is derived from the final pose.
        // - `farlands_walkback_driver` mutates `CameraAbsolutePosition`
        //   directly to teleport the camera. It runs after the pin so
        //   the rotation is already correct when the driver reads / writes
        //   state, and before sync_position_split so the abs_pos write is
        //   visible to next-tick PreUpdate's residency_driver.
        //
        // Inactive on non-farlands-walkback gates (early-returns on the
        // mode flag).
        .add_systems(
            Update,
            (
                farlands_walkback::pin_farlands_camera
                    .after(crate::streaming::track_and_pin_camera)
                    .before(crate::camera::sync_position_split),
                farlands_walkback::farlands_walkback_driver
                    .after(farlands_walkback::pin_farlands_camera)
                    .before(crate::camera::sync_position_split),
            ),
        );

    // The render-world half of the pipeline scan: the scan system runs every
    // render frame in the `Render` schedule (after all the prepare/queue
    // systems have had their chance to queue pipelines) and writes the result
    // through the shared channel. `RenderApp` is present because `RenderPlugin`
    // (part of `DefaultPlugins`) builds it.
    if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
        render_app
            .insert_resource(pipeline_scan)
            .add_systems(
                Render,
                scan_pipeline_errors_render_system.after(RenderSystems::Render),
            )
            // streaming-world Phase 2.11 — chunks_buffer readback for the
            // parity gate. Runs in the `Render` schedule (after RenderSystems::Render
            // so the frame's GPU work has been submitted) and gates internally
            // on `SNAPSHOT_REQUESTED`. Inactive on non-parity gates
            // (early-returns when the latch is unset).
            .add_systems(
                Render,
                streaming_aadf_parity::render_world_chunks_readback
                    .after(RenderSystems::Render),
            )
            // streaming-edit-w2 — blocks/voxels/chunks/indirection
            // render-world readback. Runs in the Render schedule (after
            // RenderSystems::Render so the frame's GPU work has been
            // submitted) and gates internally on
            // `PRE_SNAPSHOT_REQUESTED` / `POST_SNAPSHOT_REQUESTED`.
            // Inactive on non-streaming-edit gates (early-returns when
            // both latches are unset).
            .add_systems(
                Render,
                streaming_edit::render_world_blocks_voxels_readback
                    .after(RenderSystems::Render),
            );
    }
}

/// Spawn the e2e camera at the motion-path *start* pose
/// (`e2e-render-test.md` §4.2).
///
/// The same component set as the production `camera::setup_camera`, **minus
/// `FreeCamera`**: `FreeCameraPlugin` is omitted from the e2e config, so no
/// *input* moves the camera. The camera is **not** static, though — the
/// bounded-frame [`driver::e2e_driver`] drives a deterministic camera move
/// during its `MOTION` phase (writing the `Transform` + `PositionSplit` itself,
/// as a pure function of the phase progress), so the run exercises the TAA
/// camera-motion reprojection.
///
/// The camera is spawned at [`gates::e2e_motion_start_transform`] (the `t == 0`
/// endpoint). The `WARMUP` phase renders here; the `MOTION` phase sweeps on an
/// **open** path to [`gates::e2e_camera_transform`] (the `t == 1` readback
/// pose); `SETTLE` + the readback happen there. The readback pose is therefore
/// one the camera has *never been static at* — every GI/TAA history sample in
/// the readback frame had to come through the camera-motion reprojection (see
/// [`gates::e2e_orbit_camera_transform`]'s open-path rationale). All the
/// camera-pose-coupled gate rectangles are derived from
/// [`gates::e2e_camera_transform`] — the readback pose, so they stay valid.
/// `sync_position_split` (still added) is a pure function of the `Transform`,
/// so the `PositionSplit` is deterministic whichever phase the driver is in.
fn setup_e2e_camera(mut commands: Commands) {
    let start = gates::e2e_motion_start_transform();
    commands.spawn((
        Camera3d::default(),
        Camera {
            clear_color: ClearColorConfig::Custom(Color::BLACK),
            ..default()
        },
        // `Hdr` + the `Tonemapping` component below — matches
        // `camera::setup_camera`. The NAADF blit writes raw linear HDR into the
        // `Rgba16Float` view target; Bevy's `tonemapping` node does the
        // tonemap. The e2e screenshot reads the post-tonemapping window
        // surface, so the e2e gates see the Bevy-tonemapped image
        // (`18-taa-fidelity.md` fix #2 — the e2e gates were recalibrated for
        // it).
        Hdr,
        // Bevy's built-in tonemapper — `TonyMcMapface` (Bevy's default).
        Tonemapping::default(),
        start,
        // NAADF's int+frac camera-relative position (D1). Seeded from the
        // spawn `Transform`; `sync_position_split` keeps it in step each frame
        // (it never changes here — the pose is fixed).
        PositionSplit::from_world(start.translation),
        // The NAADF render path is compute + a fullscreen blit, not MSAA-
        // rasterised — keep MSAA off (matches `camera::setup_camera`).
        Msaa::Off,
    ));
}

// --- The entry point ------------------------------------------------------

/// Boot the bounded windowed e2e render test and return its `AppExit`
/// (`e2e-render-test.md` §2.4 / §9).
///
/// 1. `build_app(AppConfig::e2e())` — the real windowed app, four deliberate
///    e2e deltas.
/// 2. `app.run()` — the winit runner drives the loop. The bounded-frame driver
///    ([`driver::e2e_driver`]) counts the frame budget, shoots + drains the
///    screenshot, then at the `ASSERT` step runs **all three checks**: the
///    degenerate-frame floor + per-batch region gate, the node-dispatch check
///    (`DiagnosticsStore` is main-world), and the `PipelineCache` error scan
///    (read from the shared cross-world channel the render-world scan system
///    fills). It folds every failure into a single `AppExit::Success` /
///    `AppExit::error()`. The winit runner sees `should_exit()` and returns
///    that `AppExit`.
///
/// **Why not "post-`app.run()`":** `App::run()` `mem::replace`s the `App` with
/// an empty one and the winit runner consumes it — there is no `App` to inspect
/// afterwards. So every check runs *inside* the app (`e2e-render-test.md` §6.5's
/// alternative; see `checks.rs` module docs). The `AppExit` the runner returns
/// is therefore already the complete verdict.
///
/// The `PipelineCache` scan is the load-bearing check — it surfaces *all*
/// shader/pipeline/bind-group errors in a single run (it inspects every
/// pipeline after the frame budget), unlike the old live smoke-run that aborted
/// on the first bad shader.
pub fn run_e2e_render() -> AppExit {
    let app = crate::build_app(crate::AppConfig::e2e());
    run_with_app(app)
}

/// Phase-C wave-3 — run an already-built [`App`] through the windowed e2e
/// runner. Lets callers customise `AppArgs` before booting (the
/// `--entities` mode in `e2e_render` does this to flip
/// `entities_enabled = true` + `spawn_test_entity = true`).
pub fn run_with_app(mut app: bevy::prelude::App) -> AppExit {
    app.run()
}
