//! streaming-v2 Phase 3c — `--streaming-mouse-pick` e2e gate (Gate-trait
//! consumer; approved divergence § 6.1).
//!
//! Content-decode + framebuffer-delta mouse-pick gate. Drives a synthetic-
//! cursor click through the production runtime path
//! [`crate::editor::pick_and_dispatch_brush`] and asserts both an analytical
//! ray_traversal invariant AND a framebuffer pixel-delta floor.
//!
//! ## Why this gate exists
//!
//! The READ-path under streaming routes `ray_traversal` / `get_voxel_type`
//! through the CPU mirror (`chunks_cpu` / `blocks_cpu` / `voxels_cpu`),
//! with chunk-index resolution via the `streaming_chunk_index` page-table
//! (port-as-is from OLD `feat/streaming-world`). `pick_and_dispatch_brush`
//! is extracted as a pure helper so e2e gates can drive a synthetic cursor
//! without booting the editor's HUD machinery.
//!
//! The gate's analytical assertion (`hover_hit.is_some() && brush_fired`)
//! passes when the mouse-pick ray descends through populated terrain. The
//! user QA report ("mouse-hover doesn't register on streaming") and the
//! audit § S7 root cause analysis converge on the streaming READ-path being
//! the validation surface.
//!
//! ## Pre/post framebuffer captures
//!
//! Saved unconditionally to
//! `target/e2e-screenshots/streaming-mouse-pick/streaming_mouse_pick_before.png`
//! and `..._after.png`. The user-verification hard gate visually compares
//! these — PRE-FIX they look identical (the brush no-op'd); POST-FIX the
//! "after" image shows a visible cube stamp on the spawn-area terrain.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use bevy::diagnostic::{DiagnosticsStore, FrameTimeDiagnosticsPlugin};
use bevy::prelude::*;

use crate::camera::position_split::PositionSplit;
use crate::e2e::framebuffer::{Framebuffer, Rect};
use crate::e2e::gate::{FrameBudget, Gate, GateKind};
use crate::world::data::WorldData;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// PNG output directory under the workspace.
pub const STREAMING_MOUSE_PICK_SCREENSHOT_DIR: &str =
    "target/e2e-screenshots/streaming-mouse-pick";

/// Filename for the pre-click framebuffer capture.
pub const STREAMING_MOUSE_PICK_BEFORE_PNG: &str = "streaming_mouse_pick_before.png";

/// Filename for the post-click framebuffer capture.
pub const STREAMING_MOUSE_PICK_AFTER_PNG: &str = "streaming_mouse_pick_after.png";

/// Central diff rect (mirror of `oasis_edit_visual::OASIS_DIFF_RECT_FRACS`).
/// 30%×30% region centred on the framebuffer; the radius-8 Chebyshev cube
/// brush at the framebuffer centre projects within this rect from the
/// birdseye pose.
pub const STREAMING_MOUSE_PICK_DIFF_RECT_FRACS: (f32, f32, f32, f32) =
    (0.35, 0.35, 0.65, 0.65);

/// Mean per-pixel RGB delta floor for the post-click framebuffer
/// assertion. Calibrated against `oasis_edit_visual::OASIS_EDIT_DIFF_FLOOR
/// = 8.0` — same shape (mean delta over central rect), same noise floor
/// (~0-3 from TAA / GI jitter on unedited terrain).
pub const STREAMING_MOUSE_PICK_DIFF_FLOOR: f32 = 8.0;

/// Brush radius (Chebyshev half-extent) for the cube brush.
pub const STREAMING_MOUSE_PICK_BRUSH_RADIUS: f32 = 8.0;

/// Brush voxel type — first non-empty palette index.
pub const STREAMING_MOUSE_PICK_BRUSH_TYPE: u16 = 1;

/// Warmup frames before the synthetic pick fires (streaming-v2 Phase 3h-impl,
/// design § 6.3 gate-timing correction).
///
/// The streaming preset's GPU-producer cold-start admits the 512-slot window
/// at `max_segments_per_frame = 4`, finishing at f≈132. The shared
/// `oasis_edit_visual::OASIS_WARMUP_FRAMES = 120` fired the pick *during*
/// cold-start, so the before/after captures straddled terrain convergence
/// and the rect-Δ was bimodal (the pick hit fresh terrain on some runs and
/// missed unconverged terrain on others). 320 frames clears cold-start
/// (f≈132) with a wide GI/TAA-convergence margin so the pick fires against
/// settled terrain deterministically. This is a measurement-window
/// correction — it does NOT touch the [`STREAMING_MOUSE_PICK_DIFF_FLOOR`].
pub const STREAMING_MOUSE_PICK_WARMUP_FRAMES: u32 = 320;

// ---------------------------------------------------------------------------
// Snapshot latches
// ---------------------------------------------------------------------------

/// True once the mouse-pick has been driven through
/// [`crate::editor::pick_and_dispatch_brush`]. One-shot.
static MOUSE_PICK_FIRED: AtomicBool = AtomicBool::new(false);

/// Pre-click framebuffer PNG saved latch.
static PRE_PNG_SAVED: AtomicBool = AtomicBool::new(false);
/// Post-click framebuffer PNG saved latch.
static POST_PNG_SAVED: AtomicBool = AtomicBool::new(false);

/// Stashed `EditDispatchResult` from the mouse-pick call.
static MOUSE_PICK_RESULT: Mutex<Option<crate::editor::EditDispatchResult>> =
    Mutex::new(None);

/// Reset every latch + the result stash.
pub fn reset_mouse_pick_latches() {
    MOUSE_PICK_FIRED.store(false, Ordering::SeqCst);
    PRE_PNG_SAVED.store(false, Ordering::SeqCst);
    POST_PNG_SAVED.store(false, Ordering::SeqCst);
    if let Ok(mut g) = MOUSE_PICK_RESULT.lock() {
        *g = None;
    }
}

/// Read the captured mouse-pick result, consuming it.
pub fn take_mouse_pick_result() -> Option<crate::editor::EditDispatchResult> {
    MOUSE_PICK_RESULT.lock().ok().and_then(|mut g| g.take())
}

// ---------------------------------------------------------------------------
// Defaults overlay
// ---------------------------------------------------------------------------

/// Apply the streaming-mouse-pick gate's defaults onto `args`. Inherits the
/// streaming-window preset install (`GridPreset::ProceduralStreaming` +
/// noise + VRAM budget) and adds the mouse-pick mode flag.
pub fn apply_streaming_mouse_pick_defaults(args: &mut crate::AppArgs) {
    // Inherit streaming-window's preset install (sets streaming_window_mode +
    // GridPreset::ProceduralStreaming if user didn't override).
    crate::e2e::streaming_window::apply_streaming_window_defaults(args);
    // Disable streaming-window's own analytical path; we use the
    // mouse-pick driver flow instead.
    args.streaming_window_mode = false;
    args.streaming_mouse_pick_mode = true;
    // Also route through the oasis_edit_visual_mode driver phases for the
    // capture/apply/capture flow (OasisShootBefore → OasisApplyEdit →
    // OasisShootAfter). The mouse-pick gate's Update system fires only at
    // OasisApplyEdit + only when streaming_mouse_pick_mode = true; it does
    // NOT conflict with the oasis brush path because oasis-mode's
    // `apply_oasis_edit_brush_and_request_post_snapshot` early-returns when
    // `oasis_edit_visual_mode = false`.
    args.oasis_edit_visual_mode = true;
    reset_mouse_pick_latches();
    println!(
        "e2e_render --streaming-mouse-pick: booting procedural-streaming world \
         (seed={}, sea_level={:.1}, max_segments_per_frame={}), routing through \
         OasisApplyEdit phase to dispatch the synthetic-cursor mouse-pick via \
         editor::pick_and_dispatch_brush at the framebuffer centre; brush = \
         CUBE radius {} type {}; pass requires (a) ray_traversal returned Some \
         AND brush_fired = true AND (b) mean per-pixel delta over central rect \
         >= {:.1} floor.",
        args.noise_seed, args.sea_level, args.max_segments_per_frame,
        STREAMING_MOUSE_PICK_BRUSH_RADIUS,
        STREAMING_MOUSE_PICK_BRUSH_TYPE,
        STREAMING_MOUSE_PICK_DIFF_FLOOR,
    );
}

/// Boot the bevy-naadf App with the streaming-mouse-pick gate defaults.
pub fn run_streaming_mouse_pick() -> AppExit {
    let mut app_args = crate::AppArgs::default();
    apply_streaming_mouse_pick_defaults(&mut app_args);
    crate::run_e2e_render_with_args(app_args)
}

// ---------------------------------------------------------------------------
// Mouse-pick invocation
// ---------------------------------------------------------------------------

/// Drive a synthetic-cursor mouse-pick through
/// [`crate::editor::pick_and_dispatch_brush`] at the framebuffer centre.
fn drive_mouse_pick(
    world_data: &mut WorldData,
    state: &mut crate::editor::EditorState,
    camera: &Camera,
    cam_gxf: &GlobalTransform,
    residency: Option<&crate::streaming::Residency>,
    gpu_pick: Option<&crate::streaming::GpuPickResult>,
) {
    let cursor_pos = match camera.logical_viewport_size() {
        Some(size) => size * 0.5,
        None => {
            eprintln!(
                "e2e_render --streaming-mouse-pick: camera has no logical_viewport_size — \
                 falling back to (128, 128)."
            );
            Vec2::new(128.0, 128.0)
        }
    };

    state.tool = crate::editor::EditTool::Cube;
    state.selected_type = crate::voxel::VoxelTypeId(STREAMING_MOUSE_PICK_BRUSH_TYPE);
    state.radius = STREAMING_MOUSE_PICK_BRUSH_RADIUS;
    state.is_erase = false;
    state.is_continuous = true;

    let v_before = world_data.voxels_cpu.len();
    let b_before = world_data.blocks_cpu.len();
    let pre_pending = world_data.pending_edits.batches.len();

    println!(
        "e2e_render --streaming-mouse-pick: driving synthetic cursor at {cursor_pos:?} \
         through editor::pick_and_dispatch_brush — camera pos {:?}",
        cam_gxf.translation(),
    );

    let result = crate::editor::pick_and_dispatch_brush(
        world_data,
        state,
        camera,
        cam_gxf,
        cursor_pos,
        residency,
        gpu_pick,
        true,  // lmb_pressed
        true,  // lmb_just_pressed
        0.0,   // time_delta_secs (just_pressed snaps, no lerp)
    );

    let v_after = world_data.voxels_cpu.len();
    let b_after = world_data.blocks_cpu.len();
    let post_pending = world_data.pending_edits.batches.len();

    println!(
        "e2e_render --streaming-mouse-pick: pick_and_dispatch_brush returned — \
         hover_hit = {:?}, brush_fired = {}, brush_world_pos = {:?}; \
         voxels_cpu {v_before}→{v_after} (+{}), blocks_cpu {b_before}→{b_after} (+{}), \
         pending_edits batches {pre_pending}→{post_pending} (+{})",
        result.hover_hit,
        result.brush_fired,
        result.brush_world_pos,
        v_after.saturating_sub(v_before),
        b_after.saturating_sub(b_before),
        post_pending.saturating_sub(pre_pending),
    );

    if let Ok(mut g) = MOUSE_PICK_RESULT.lock() {
        *g = Some(result);
    }
}

// ---------------------------------------------------------------------------
// Update system — fires the mouse-pick at OasisApplyEdit
// ---------------------------------------------------------------------------

/// `Update` system — fires the synthetic-cursor mouse-pick exactly once
/// when the driver enters `OasisApplyEdit` AND `streaming_mouse_pick_mode = true`.
///
/// streaming-v2 Phase 3f — every frame (regardless of driver phase) this
/// system publishes the framebuffer-centre pixel into [`GpuPickRequest`] so
/// the render-world bounded pick readback (`streaming::tick_pick_readback`)
/// resolves that pixel during the 120-frame OasisWarmup. By the time the
/// driver reaches `OasisApplyEdit` the [`GpuPickResult`] holds the
/// centre-pixel G-buffer hit; `drive_mouse_pick` then passes it into
/// `pick_and_dispatch_brush`, which falls back to it because the streaming
/// CPU mirror is empty over un-edited terrain.
#[allow(clippy::too_many_arguments)]
pub fn apply_mouse_pick_and_capture_result(
    args: Option<Res<crate::AppArgs>>,
    state: Option<Res<super::driver::E2eState>>,
    world_data: Option<ResMut<WorldData>>,
    oasis: Option<Res<super::oasis_edit_visual::OasisEditVisualState>>,
    residency: Option<Res<crate::streaming::Residency>>,
    camera: Option<Single<(&Camera, &GlobalTransform), With<Camera3d>>>,
    gpu_pick_result: Option<Res<crate::streaming::GpuPickResult>>,
    mut gpu_pick_request: Option<ResMut<crate::streaming::GpuPickRequest>>,
) {
    let Some(args) = args else { return; };
    if !args.streaming_mouse_pick_mode {
        return;
    }
    let Some(state) = state else { return; };
    use super::driver::E2ePhase;

    // (0) Every frame — publish the framebuffer-centre pixel as the bounded
    //     pick readback request. Driving this during OasisWarmup lets the
    //     render-world readback resolve the centre-pixel G-buffer hit before
    //     the OasisApplyEdit mouse-pick consumes it.
    if let (Some(req), Some(cam)) = (gpu_pick_request.as_mut(), camera.as_ref()) {
        if let Some(size) = cam.0.physical_viewport_size() {
            let centre = UVec2::new(size.x / 2, size.y / 2);
            req.set_pixel(centre);
        }
    }

    // (1) Fire the mouse-pick exactly once at OasisApplyEdit.
    if matches!(state.phase, E2ePhase::OasisApplyEdit)
        && !MOUSE_PICK_FIRED.load(Ordering::SeqCst)
    {
        if let (Some(mut wd), Some(cam)) = (world_data, camera) {
            let (cam_ref, cam_gxf_ref) = (cam.0, cam.1);
            let mut local_state = crate::editor::EditorState::default();
            drive_mouse_pick(
                &mut wd,
                &mut local_state,
                cam_ref,
                cam_gxf_ref,
                residency.as_deref(),
                gpu_pick_result.as_deref(),
            );
            MOUSE_PICK_FIRED.store(true, Ordering::SeqCst);
        } else {
            eprintln!(
                "e2e_render --streaming-mouse-pick: WorldData or Camera missing at \
                 OasisApplyEdit — install path failed or was deferred past the warmup \
                 window. The post-App assertion will FAIL with missing mouse-pick result."
            );
        }
    }

    // (2) Diagnostic — save the driver's pre/post framebuffer stash to
    //     this gate's PNG directory.
    if let Some(oasis_state) = oasis {
        if !PRE_PNG_SAVED.swap(true, Ordering::SeqCst) {
            if let Some(fb) = oasis_state.before.as_ref() {
                save_streaming_mouse_pick_screenshot(fb, STREAMING_MOUSE_PICK_BEFORE_PNG);
            } else {
                PRE_PNG_SAVED.store(false, Ordering::SeqCst);
            }
        }
        if !POST_PNG_SAVED.swap(true, Ordering::SeqCst) {
            if let Some(fb) = oasis_state.after.as_ref() {
                save_streaming_mouse_pick_screenshot(fb, STREAMING_MOUSE_PICK_AFTER_PNG);
            } else {
                POST_PNG_SAVED.store(false, Ordering::SeqCst);
            }
        }
    }
}

fn save_streaming_mouse_pick_screenshot(fb: &Framebuffer, filename: &str) {
    let dir = Path::new(STREAMING_MOUSE_PICK_SCREENSHOT_DIR);
    if let Err(e) = std::fs::create_dir_all(dir) {
        eprintln!(
            "e2e_render --streaming-mouse-pick: mkdir {} failed: {e}",
            dir.display()
        );
    }
    let path = dir.join(filename);
    match fb.save_png(&path) {
        Ok(()) => println!(
            "e2e_render --streaming-mouse-pick: screenshot saved to {}",
            path.display()
        ),
        Err(e) => eprintln!(
            "e2e_render --streaming-mouse-pick: {filename} save failed: {e}"
        ),
    }
}

// ---------------------------------------------------------------------------
// Gate trait impl
// ---------------------------------------------------------------------------

/// streaming-v2 Phase 3c — `--streaming-mouse-pick` Gate trait impl.
///
/// Second consumer of the Gate trait (after streaming_window). The
/// `assert` method captures both the analytical (`hover_hit` + `brush_fired`)
/// and framebuffer-delta clauses; the driver's per-gate assertion dispatch
/// (3b debt 1 resolution in `e2e/driver.rs`) invokes this in the Assert phase.
pub struct StreamingMousePickGate;

impl Gate for StreamingMousePickGate {
    fn kind(&self) -> GateKind {
        GateKind::StreamingMousePick
    }

    fn frame_budget(&self) -> FrameBudget {
        FrameBudget {
            warmup: 200,
            post_edit_wait: Some(60),
            drain: 16,
        }
    }

    fn camera_pose(&self, _world_data: Option<&WorldData>) -> Option<Transform> {
        None
    }

    fn assert(
        &self,
        _before: Option<&Framebuffer>,
        _after: Option<&Framebuffer>,
    ) -> Result<String, String> {
        assert_streaming_mouse_pick()
    }

    fn capture_filenames(&self) -> (Option<&'static str>, &'static str) {
        (
            Some(STREAMING_MOUSE_PICK_BEFORE_PNG),
            STREAMING_MOUSE_PICK_AFTER_PNG,
        )
    }

    fn log_tag(&self) -> &'static str {
        "streaming_mouse_pick"
    }
}

// ---------------------------------------------------------------------------
// Post-App assertion
// ---------------------------------------------------------------------------

/// Run the streaming-mouse-pick gate's assertion. Reads the stashed
/// `EditDispatchResult` and the on-disk pre/post framebuffer PNGs and asserts:
///
/// 1. **Analytical:** `pick_and_dispatch_brush` returned `Some(RayHit)` AND
///    `brush_fired = true` — the mouse-pick ray descended through populated
///    terrain via the streaming CPU mirror + `streaming_chunk_index`
///    page-table.
/// 2. **Framebuffer:** the post-click pre/post mean-pixel-delta over the
///    central 30%×30% rect exceeds [`STREAMING_MOUSE_PICK_DIFF_FLOOR`].
///
/// Both clauses fire independent error messages.
pub fn assert_streaming_mouse_pick() -> Result<String, String> {
    let result = take_mouse_pick_result().ok_or_else(|| {
        "streaming-mouse-pick gate FAIL — the gate's Update system never \
         captured a mouse-pick result. The driver may not have reached \
         OasisApplyEdit, or `WorldData` / `Camera` was missing at that \
         phase."
            .to_string()
    })?;

    let analytical_failure = result.hover_hit.is_none() || !result.brush_fired;
    let analytical_msg = format!(
        "ray_traversal -> {}, brush_fired = {}, brush_world_pos = {:?}",
        match &result.hover_hit {
            Some(hit) => format!(
                "Some(RayHit {{ world_pos: {:?}, voxel_pos: {:?}, type: {:?} }})",
                hit.world_pos, hit.voxel_pos, hit.voxel_type
            ),
            None => "None".to_string(),
        },
        result.brush_fired,
        result.brush_world_pos,
    );

    let before_path: PathBuf = PathBuf::from(STREAMING_MOUSE_PICK_SCREENSHOT_DIR)
        .join(STREAMING_MOUSE_PICK_BEFORE_PNG);
    let after_path: PathBuf = PathBuf::from(STREAMING_MOUSE_PICK_SCREENSHOT_DIR)
        .join(STREAMING_MOUSE_PICK_AFTER_PNG);

    // Framebuffer captures may not be saved (driver only stashes them when
    // `oasis_edit_visual_mode = true` and the gate goes through the
    // OasisShootBefore/OasisShootAfter phases). If they're missing, only the
    // analytical clause fires.
    let before = load_png_as_framebuffer(&before_path).ok();
    let after = load_png_as_framebuffer(&after_path).ok();

    let (framebuffer_failure, fb_msg) = match (&before, &after) {
        (Some(before), Some(after)) => {
            if before.width() != after.width() || before.height() != after.height() {
                (
                    true,
                    format!(
                        "pre {}x{} vs post {}x{} framebuffer dimensions mismatch",
                        before.width(),
                        before.height(),
                        after.width(),
                        after.height()
                    ),
                )
            } else {
                let (fx0, fy0, fx1, fy1) = STREAMING_MOUSE_PICK_DIFF_RECT_FRACS;
                let rect = Rect::from_fractional(after, fx0, fy0, fx1, fy1);
                let rect_delta = region_mean_pixel_delta(before, after, rect);
                let full_delta = before.mean_pixel_delta(after);
                let fail = rect_delta < STREAMING_MOUSE_PICK_DIFF_FLOOR;
                (
                    fail,
                    format!(
                        "rect=({},{},{},{}) frac=({:.2},{:.2},{:.2},{:.2}); \
                         rect mean per-pixel RGB Δ={rect_delta:.2} (floor={:.2}); \
                         full-frame mean per-pixel RGB Δ={full_delta:.2}",
                        rect.x0, rect.y0, rect.x1, rect.y1, fx0, fy0, fx1, fy1,
                        STREAMING_MOUSE_PICK_DIFF_FLOOR,
                    ),
                )
            }
        }
        _ => (
            // Treat missing PNGs as framebuffer-failure (no signal) but
            // surface it as a soft signal — the analytical clause is the
            // load-bearing pre-fix signal.
            true,
            format!(
                "framebuffer PNGs missing (before at {:?}, after at {:?}) — \
                 driver did not stash pre/post captures",
                before_path.display(),
                after_path.display(),
            ),
        ),
    };

    // Compose the verdict. Both analytical AND framebuffer must pass.
    if analytical_failure && framebuffer_failure {
        return Err(format!(
            "streaming-mouse-pick gate FAIL — BOTH analytical AND framebuffer assertions \
             failed. {analytical_msg}. {fb_msg}. \
             ray_traversal returned None on the synthetic cursor pose (audit § S7 — \
             streaming CPU-mirror READ path); the brush never fired; the framebuffer is \
             unchanged. Captures saved at {} and {}.",
            before_path.display(),
            after_path.display(),
        ));
    }
    if analytical_failure {
        return Err(format!(
            "streaming-mouse-pick gate FAIL — analytical assertion failed (ray_traversal \
             returned None OR brush_fired = false). {analytical_msg}. {fb_msg}.",
        ));
    }
    if framebuffer_failure {
        return Err(format!(
            "streaming-mouse-pick gate FAIL — framebuffer assertion failed (mean delta below \
             floor). {analytical_msg}. {fb_msg}.",
        ));
    }

    Ok(format!(
        "streaming-mouse-pick gate PASS — {analytical_msg}. {fb_msg}. Captures saved at {} and {}.",
        before_path.display(),
        after_path.display(),
    ))
}

fn load_png_as_framebuffer(path: &Path) -> Result<Framebuffer, String> {
    let img = image::open(path)
        .map_err(|e| format!("image::open failed for {}: {e}", path.display()))?;
    let rgba = img.to_rgba8();
    let width = rgba.width();
    let height = rgba.height();
    let mut data: Vec<[u8; 4]> = Vec::with_capacity((width * height) as usize);
    for px in rgba.pixels() {
        data.push([px[0], px[1], px[2], px[3]]);
    }
    Ok(Framebuffer::from_raw_rgba(data, width, height))
}

fn region_mean_pixel_delta(a: &Framebuffer, b: &Framebuffer, rect: Rect) -> f32 {
    if a.width() != b.width() || a.height() != b.height() {
        return f32::MAX;
    }
    let mut acc = 0.0f64;
    let mut n = 0u64;
    for y in rect.y0..rect.y1 {
        for x in rect.x0..rect.x1 {
            let pa = a.pixel(x, y);
            let pb = b.pixel(x, y);
            for c in 0..3 {
                acc += (pa[c] as f64 - pb[c] as f64).abs();
            }
            n += 1;
        }
    }
    if n == 0 {
        0.0
    } else {
        (acc / (n as f64 * 3.0)) as f32
    }
}

// ---------------------------------------------------------------------------
// 3d-tail (2026-05-21) — perf observation system for item D
// ---------------------------------------------------------------------------
//
// User-reported symptom: `--streaming-mouse-pick` runs at ~1 fps. The brief
// for 3d-tail's item D explicitly says: OBSERVE, do NOT fix. This system is
// the observation surface.
//
// Output: every 10 frames (driven by Bevy's update tick), prints one line
// with `f=<count> dt_p50=<ms> dt_p99=<ms> fps=<smoothed>` AND a sorted-by-
// CPU-time top-5 render-graph span dump from `RenderDiagnosticsPlugin`'s
// `render/<span>/elapsed_cpu` diagnostic family. The output goes to stdout
// alongside the existing `streaming-world: f=...` log lines so the per-
// frame timeline + the per-stage CPU breakdown are in the same log.
//
// Gating: only fires when `args.streaming_mouse_pick_mode = true` so it
// doesn't pollute other gates' output.

/// Per-frame elapsed-time accumulator (main-world clock).
#[derive(Resource, Default)]
pub struct PerfObsState {
    pub last_print_frame: u32,
    pub last_frame_instant: Option<Instant>,
    pub frame_count: u32,
    pub deltas_ms: Vec<f32>,
}

/// Per-frame observation system. Wired only when
/// `streaming_mouse_pick_mode = true`. Bevy's `FrameTimeDiagnosticsPlugin`
/// gives us `fps` / `frame_time` smoothed averages; we ALSO record raw
/// frame deltas locally so we can surface p50 / p99 / max per 10-frame
/// window — the smoothed averages alone hide the 1-fps spikes the user
/// is reporting.
pub fn observe_streaming_perf(
    args: Option<Res<crate::AppArgs>>,
    diagnostics: Res<DiagnosticsStore>,
    mut state: Local<PerfObsState>,
) {
    let Some(args) = args else { return; };
    if !args.streaming_mouse_pick_mode {
        return;
    }

    // Record per-frame wall-clock delta.
    let now = Instant::now();
    if let Some(prev) = state.last_frame_instant {
        let dt_ms = now.duration_since(prev).as_secs_f32() * 1000.0;
        state.deltas_ms.push(dt_ms);
    }
    state.last_frame_instant = Some(now);
    state.frame_count = state.frame_count.saturating_add(1);

    // Print every 10 frames.
    if state.frame_count < state.last_print_frame.saturating_add(10) {
        return;
    }
    state.last_print_frame = state.frame_count;

    // Compute p50 / p99 / max over recent deltas.
    let mut sorted = state.deltas_ms.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p50 = sorted
        .get(sorted.len() / 2)
        .copied()
        .unwrap_or(f32::NAN);
    let p99_idx = ((sorted.len() as f32) * 0.99) as usize;
    let p99 = sorted
        .get(p99_idx.min(sorted.len().saturating_sub(1)))
        .copied()
        .unwrap_or(f32::NAN);
    let max_ms = sorted.last().copied().unwrap_or(f32::NAN);

    // Smoothed FPS from FrameTimeDiagnosticsPlugin.
    let fps_smoothed = diagnostics
        .get(&FrameTimeDiagnosticsPlugin::FPS)
        .and_then(|d| d.smoothed())
        .unwrap_or(f32::NAN as f64);

    // Walk every diagnostic with a path starting `render/` and ending
    // `/elapsed_cpu`, collect (span, smoothed ms), sort, top-N.
    let mut spans: Vec<(String, f64)> = Vec::new();
    for d in diagnostics.iter() {
        let p = d.path().as_str();
        if !(p.starts_with("render/") && p.ends_with("/elapsed_cpu")) {
            continue;
        }
        let Some(ms) = d.smoothed() else { continue; };
        if ms <= 0.0 {
            continue;
        }
        let span_name = p
            .trim_start_matches("render/")
            .trim_end_matches("/elapsed_cpu")
            .to_string();
        spans.push((span_name, ms));
    }
    spans.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let top_n = 8;
    let top_str = spans
        .iter()
        .take(top_n)
        .map(|(n, ms)| format!("{n}={ms:.2}ms"))
        .collect::<Vec<_>>()
        .join(" ");
    let total_render_cpu_ms: f64 = spans.iter().map(|(_, ms)| *ms).sum();

    println!(
        "perf-obs: f={} dt_p50={:.2}ms dt_p99={:.2}ms dt_max={:.2}ms fps_smoothed={:.2} \
         render_cpu_total={:.2}ms top: {}",
        state.frame_count, p50, p99, max_ms, fps_smoothed, total_render_cpu_ms, top_str,
    );

    // Trim the deltas ring so it doesn't grow without bound.
    if state.deltas_ms.len() > 600 {
        let drop = state.deltas_ms.len() - 600;
        state.deltas_ms.drain(0..drop);
    }
}

/// Camera-pin system — pins a downward-looking pose so the mouse-pick at
/// framebuffer-centre projects onto the spawn-area terrain. Wired only
/// when `streaming_mouse_pick_mode = true`.
pub fn pin_streaming_mouse_pick_camera(
    args: Option<Res<crate::AppArgs>>,
    mut camera: Query<(&mut Transform, &mut PositionSplit), With<Camera3d>>,
) {
    let Some(args) = args else { return; };
    if !args.streaming_mouse_pick_mode {
        return;
    }
    let Ok((mut transform, mut position_split)) = camera.single_mut() else {
        return;
    };
    // Birdseye over the streaming world centre. WORLD_SIZE_IN_VOXELS =
    // (4096, 512, 4096); pose camera at world centre y=sea_level+200 looking
    // downward, slightly tilted toward +X so the framebuffer-centre cursor
    // projects onto on-ground terrain.
    let cx = crate::WORLD_SIZE_IN_VOXELS.x as f32 * 0.5;
    let cy = args.sea_level + 200.0;
    let cz = crate::WORLD_SIZE_IN_VOXELS.z as f32 * 0.5;
    let target = Vec3::new(cx + 1.0, args.sea_level, cz);
    let pose = Transform::from_xyz(cx, cy, cz).looking_at(target, Vec3::Y);
    crate::e2e::gate::set_camera_pose(&mut transform, &mut position_split, pose);
}
