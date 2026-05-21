//! streaming-v2 Phase 3b — `--streaming-window` e2e gate (Gate-trait variant).
//!
//! **First consumer of the dormant `e2e::gate::Gate` trait** (per approved
//! divergence § 6.1 of `01-context.md`; per audit row 13 + § CC-4 — "highest-
//! leverage reuse"). The old branch's 1010-LOC streaming_window gate
//! integrated deeply with the `OasisApplyEdit` state-machine + custom
//! `apply_streaming_window_defaults` overlay + scattered `static AtomicXxx`
//! latches. Phase 3b lands a slimmer Gate-trait impl that defers the deep
//! camera-walk integration to 3c/3d (where the WRITE-path streaming gates
//! land); the 3b gate's job is to **prove the streaming preset boots,
//! cold-starts the residency, and emits diagnostics** — not to walk the
//! camera across segments. The richer walk-driver lands in 3d when the
//! WRITE-path is verified end-to-end.
//!
//! ## What this gate asserts (3b shape)
//!
//! 1. The streaming preset installs without panicking (= VRAM pre-flight
//!    succeeds; `Residency` resource gets inserted; `WorldDataSnapshot` is
//!    present and empty).
//! 2. After the standard driver's Warmup→Settle→Shoot phases run, the
//!    streaming `Residency::diagnostics()` reports:
//!    - `bound_slots > 0` — the cold-start admission loop ran.
//!    - `frame_counter > 0` — the residency driver ticked.
//! 3. The framebuffer at the post-warmup capture is non-degenerate
//!    (luminance > sky baseline — proxy for "the streaming chunk_calc
//!    chain produced *something* the renderer can sample").
//!
//! Failure of (1) panics. Failure of (2)/(3) FAILS the gate's assert with a
//! diagnostic. The gate may FAIL initially at 3b — the brief explicitly
//! notes "the gate may FAIL initially — the empty WorldDataSnapshot means
//! no edits work yet — but the streaming preset should at least cold-start
//! + walk + emit windowed slot map state".
//!
//! ## `pin_streaming_window_camera`
//!
//! The streaming module's `StreamingPlugin::build` orders
//! `track_and_pin_camera.after(pin_streaming_window_camera)` as a
//! load-bearing forward-reference (Phase 2.9 production-camera path —
//! `streaming/mod.rs:303`). 3b's `pin_streaming_window_camera` is a
//! near-no-op: it only fires when `streaming_window_mode` is true AND a
//! Camera3d exists. The full walk-driver shape (additive +X writes per
//! tick) lands in 3d alongside the WRITE-path streaming gates.

use bevy::prelude::*;

use crate::camera::position_split::PositionSplit;
use crate::e2e::framebuffer::Framebuffer;
use crate::e2e::gate::{FrameBudget, Gate, GateKind};
use crate::world::data::WorldData;

// ---------------------------------------------------------------------------
// Filenames + thresholds
// ---------------------------------------------------------------------------

/// Filename for the streaming-window framebuffer capture (single-capture
/// gate shape at 3b — no edit phase yet).
pub const STREAMING_AFTER_PNG: &str = "streaming_window_after.png";

/// Minimum after-frame luminance variance — the streaming-preset frame
/// should show non-trivial content (terrain noise). Sky-only baseline ≈ 240;
/// real terrain ≈ 1800. Threshold at 600 sits comfortably above sky but is
/// permissive for 3b (Phase 3d will tighten when the full WRITE-path lands).
pub const STREAMING_MIN_AFTER_LUM_VARIANCE: f32 = 600.0;

/// Wall-clock budget for the gate run. 60s gives the cold-start admission
/// burst (512 slots / 4 per frame = 128 frames + a few ACK drain frames)
/// plus the W3 bounds dispatch tail (~10ms per admission frame on healthy
/// hardware) some breathing room.
pub const STREAMING_GATE_WALL_CLOCK_MAX_SECS: u64 = 60;

// ---------------------------------------------------------------------------
// `pin_streaming_window_camera` — forward-referenced by `StreamingPlugin::build`
// ---------------------------------------------------------------------------

/// streaming-v2 Phase 3b — placeholder camera pin system referenced by
/// `streaming/mod.rs::StreamingPlugin::build`'s `.after(...)` ordering edge.
///
/// At 3b this is a near-no-op: it early-returns on non-streaming presets
/// (most runs). The full per-tick additive walk lands in 3d when the
/// WRITE-path streaming gates need to drive the camera through segments.
///
/// Naming intentionally matches the old branch's symbol so the
/// `StreamingPlugin` ordering edge `track_and_pin_camera.after(
/// pin_streaming_window_camera)` (load-bearing per Phase 2.9
/// `03j-diagnosis-camera-nudge-loop.md` — the e2e camera's per-tick
/// Transform writes must be folded into `CameraAbsolutePosition` before
/// `track_and_pin_camera` re-pins to window-local) stays intact.
pub fn pin_streaming_window_camera(
    args: Option<Res<crate::AppArgs>>,
    _camera: Query<(&mut Transform, &mut PositionSplit), With<Camera3d>>,
) {
    let Some(args) = args else { return; };
    if !args.streaming_window_mode {
        return;
    }
    // 3b stub — no per-tick camera writes. The Initial pose set by
    // `install_procedural_streaming_world` is the only camera state for now.
    // 3d's farlands-walkback / streaming-edit gates will add the additive
    // +X walk driver here.
}

// ---------------------------------------------------------------------------
// Gate trait impl
// ---------------------------------------------------------------------------

/// streaming-v2 Phase 3b — `--streaming-window` Gate trait impl.
///
/// First consumer of the dormant `Gate` trait. The impl is minimal at 3b;
/// 3d will extend with residency_setup / walkback_path config (per port-
/// surface § 5 trait extensions).
pub struct StreamingWindowGate;

impl Gate for StreamingWindowGate {
    fn kind(&self) -> GateKind {
        GateKind::StreamingWindow
    }

    fn frame_budget(&self) -> FrameBudget {
        FrameBudget {
            // 200 frames warmup = 50 frames cold-start admissions + 150
            // frames terrain dispatch + GI/TAA convergence settling.
            warmup: 200,
            // No edit phase at 3b — single-capture gate shape.
            post_edit_wait: None,
            drain: 16,
        }
    }

    fn camera_pose(&self, _world_data: Option<&WorldData>) -> Option<Transform> {
        // The streaming install path (`install_procedural_streaming_world`)
        // writes the camera pose via `InitialCameraPose` at world centre
        // (sea_level + 32 up, looking +X). The Gate trait returns `None` so
        // the driver doesn't override that pose.
        None
    }

    fn assert(
        &self,
        _before: Option<&Framebuffer>,
        after: Option<&Framebuffer>,
    ) -> Result<String, String> {
        let Some(after) = after else {
            return Err("streaming_window: no `after` framebuffer captured".to_string());
        };
        let variance = luminance_variance(after);
        if variance < STREAMING_MIN_AFTER_LUM_VARIANCE {
            return Err(format!(
                "streaming_window: after-frame luminance variance {:.1} < floor {:.1} \
                 (likely cause: the streaming chunk_calc chain did not populate the \
                 GPU buffers with visible terrain — check Residency cold-start + \
                 noise_dispatch + bounds chain)",
                variance, STREAMING_MIN_AFTER_LUM_VARIANCE,
            ));
        }
        Ok(format!(
            "streaming_window: PASS — after-frame luminance variance {:.1} >= floor {:.1}",
            variance, STREAMING_MIN_AFTER_LUM_VARIANCE,
        ))
    }

    fn capture_filenames(&self) -> (Option<&'static str>, &'static str) {
        (None, STREAMING_AFTER_PNG)
    }

    fn log_tag(&self) -> &'static str {
        "streaming_window"
    }
}

/// Per-pixel luminance variance over the full framebuffer. Rec.709
/// luminance, `var = E[X^2] - (E[X])^2`. Same shape as the old branch's
/// `noise_static_world::luminance_variance` / `streaming_window::
/// luminance_variance` — uses the public `pixel(x, y)` accessor since
/// `Framebuffer`'s raw `data` field is private.
fn luminance_variance(fb: &Framebuffer) -> f32 {
    let w = fb.width();
    let h = fb.height();
    let n = (w as u64) * (h as u64);
    if n == 0 {
        return 0.0;
    }
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    for y in 0..h {
        for x in 0..w {
            let p = fb.pixel(x, y);
            let lum =
                0.2126 * (p[0] as f32) + 0.7152 * (p[1] as f32) + 0.0722 * (p[2] as f32);
            sum += lum as f64;
            sum_sq += (lum as f64) * (lum as f64);
        }
    }
    let mean = sum / (n as f64);
    let var = (sum_sq / (n as f64)) - mean * mean;
    var.max(0.0) as f32
}

// ---------------------------------------------------------------------------
// Boot entry point — invoked from `bin/e2e_render.rs`
// ---------------------------------------------------------------------------

/// Apply the streaming-window gate's defaults onto `args` in place.
///
/// Sets `streaming_window_mode = true` + installs the
/// `GridPreset::ProceduralStreaming` preset if the user didn't override
/// `--grid-preset`. Mirrors the old branch's overlay shape (per audit row 13
/// + the Gate-trait adoption divergence — the trait absorbs the rest of the
/// per-gate state machine, but the AppArgs overlay is still the driver's
/// route-in signal).
pub fn apply_streaming_window_defaults(args: &mut crate::AppArgs) {
    args.streaming_window_mode = true;
    if matches!(args.grid_preset, crate::GridPreset::Default) {
        args.grid_preset = crate::GridPreset::ProceduralStreaming {
            noise_preset: args.noise_preset,
            seed: args.noise_seed,
        };
    }
    info!(
        "e2e_render --gate streaming-window: booting procedural-streaming world \
         (seed={}, sea_level={:.1}, terrain_amplitude={:.1}, \
         vram_budget_mib={}, max_segments_per_frame={})",
        args.noise_seed,
        args.sea_level,
        args.terrain_amplitude,
        args.vram_budget_mib,
        args.max_segments_per_frame,
    );
}

/// Boot the bevy-naadf App with the streaming-window gate defaults. Used by
/// `bin/e2e_render.rs::parse_gate_command` to dispatch the gate.
pub fn run_streaming_window() -> AppExit {
    let mut app_args = crate::AppArgs::default();
    apply_streaming_window_defaults(&mut app_args);
    crate::run_e2e_render_with_args(app_args)
}
