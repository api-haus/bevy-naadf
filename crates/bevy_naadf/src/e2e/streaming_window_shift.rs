//! streaming-v2 Phase 3h-gate — `--streaming-window-shift` e2e gate.
//!
//! **Captures symptom 2 of the `streaming-v2` orchestration**: the user's
//! live-visual report (2026-05-21, verbatim) — *"the streaming however is
//! broken - every reposition the world moves forward."* On the streaming
//! preset, when the camera repositions, the streamed world appears to shift
//! forward instead of staying fixed in world space.
//!
//! The architect's `04-impl-3h-design.md` § 1 traced this to a concrete
//! mechanism: the renderer indexes the GPU `chunks[]` buffer with a
//! *window-local-derived* `chunk_pos` against a *flat full-world* layout,
//! while the producer writes `chunks[]` flat-window-local. At the boot frame
//! (origin near world-centre) producer and renderer are coincidentally
//! consistent — but on a `set_origin` window shift the renderer re-addresses
//! the already-resident terrain one segment over, so the resident terrain
//! visually slides one segment per origin advance while the buffer content
//! stays physically put.
//!
//! ## What this gate does
//!
//! This gate exercises the streaming preset, forces a window-origin shift,
//! captures the would-be artefact in isolation (camera held at the identical
//! absolute pose across both captures), reduces it to an analytical metric,
//! and asserts that metric against a **calibrated PASS/FAIL threshold**
//! ([`STREAMING_WINDOW_SHIFT_DELTA_FLOOR`]). A symptom-2 regression — the
//! streamed world translating on an origin shift — trips the gate
//! (`Err` → non-zero exit); a correctly-addressed renderer keeps the two
//! captures near-identical and PASSes. streaming-v2 Phase 3h-impl turned
//! this from a pre-fix capture harness into a real gate.
//!
//! ## The capture mechanism — why it isolates the artefact from camera parallax
//!
//! A naive "camera walks, capture before/after" comparison conflates the
//! spurious world-translation with legitimate camera-motion parallax — a
//! before/after delta then mixes the two and is not attributable to the
//! origin shift. This gate avoids that conflation entirely:
//!
//! **Both captures are taken with the camera held at the *identical absolute
//! world position*.** Between capture A and capture B the camera does not
//! move in world space at all — its [`crate::streaming::CameraAbsolutePosition`]
//! is left untouched. The *only* thing that changes between the two captures
//! is the residency window origin: the gate calls
//! [`crate::streaming::WindowedSlotMap::set_origin`] directly on the live
//! `Residency` resource to advance the origin by `+1` segment in X.
//!
//! Because the camera's absolute world position is byte-identical across the
//! two captures, and the world is fixed in world space, a correctly-addressed
//! renderer **must produce the same frame** for A and B — the origin shift is
//! a purely internal re-addressing that a correct `window_indirection` layer
//! compensates for. Therefore any non-trivial pixel difference between A and B
//! is **100% attributable to the window-origin shift, with a zero
//! camera-parallax component**. Under the symptom-2 bug the renderer
//! re-addresses `chunks[]` by the changed window-local position, so the
//! terrain visibly translates and A ≠ B.
//!
//! Driving `set_origin` directly (rather than via a scripted camera walk) is
//! the deliberate design choice that makes the isolation airtight: a scripted
//! walk couples the origin shift to a camera-position change, and the two
//! cannot then be untangled in a single before/after delta. The brief for
//! this dispatch explicitly permits driving `set_origin` directly.
//!
//! ## The metric
//!
//! The gate reduces the artefact to a number: the **mean per-pixel RGB delta**
//! between capture A and capture B, computed over the full frame and over a
//! central rect. A correctly-addressed renderer drives this toward ~0 (only
//! TAA / GI temporal jitter noise on otherwise-identical frames); the
//! symptom-2 bug drives it large (visible terrain translation).
//!
//! The pass/fail threshold ([`STREAMING_WINDOW_SHIFT_DELTA_FLOOR`]) is a
//! **PROVISIONAL, UNCALIBRATED placeholder** — it is calibrated in the
//! downstream fix dispatch against the user-confirmed pre-fix captures. This
//! dispatch reports the raw pre-fix metric only.
//!
//! ## Screenshots
//!
//! Both captures are saved unconditionally as PNGs the user can browse:
//! - `target/e2e-screenshots/streaming-window-shift/streaming_window_shift_frame_a.png`
//!   — capture A (boot origin).
//! - `target/e2e-screenshots/streaming-window-shift/streaming_window_shift_frame_b.png`
//!   — capture B (origin advanced `+1` segment in X), same absolute camera pose.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Mutex;

use bevy::prelude::*;

use crate::e2e::framebuffer::{Framebuffer, Rect};
use crate::e2e::gate::{FrameBudget, Gate, GateKind};
use crate::world::data::WorldData;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// PNG output directory under the workspace.
pub const STREAMING_WINDOW_SHIFT_SCREENSHOT_DIR: &str =
    "target/e2e-screenshots/streaming-window-shift";

/// Filename for capture A — the streaming preset at the boot residency origin.
pub const STREAMING_WINDOW_SHIFT_FRAME_A_PNG: &str = "streaming_window_shift_frame_a.png";

/// Filename for capture B — the SAME absolute camera pose, residency origin
/// advanced `+1` segment in X.
pub const STREAMING_WINDOW_SHIFT_FRAME_B_PNG: &str = "streaming_window_shift_frame_b.png";

/// Central diff rect (mirror of `streaming_mouse_pick::STREAMING_MOUSE_PICK_DIFF_RECT_FRACS`).
/// 30%×30% region centred on the framebuffer — the camera looks `+X` from the
/// streaming world centre, so resident on-screen terrain projects through this
/// rect; a window-origin shift slides that terrain across it.
pub const STREAMING_WINDOW_SHIFT_DIFF_RECT_FRACS: (f32, f32, f32, f32) =
    (0.35, 0.35, 0.65, 0.65);

/// **Calibrated symptom-2 PASS/FAIL threshold** (streaming-v2 Phase 3h-impl).
/// Mean per-pixel RGB delta ceiling for the central rect: capture A and
/// capture B (same absolute camera pose, origin shifted `+1` segment) must
/// differ by LESS than this for the gate to PASS.
///
/// Calibration:
/// - **Pre-fix metric** (user-confirmed, Phase 3h-gate): central-rect
///   Δ ≈ 59.38 (full-frame ≈ 56.07) — the streamed world visibly translated
///   one segment on the origin shift.
/// - **Post-fix metric** (Phase 3h-impl, chunk-layer slot-major
///   reunification): the world is correctly re-addressed through the
///   `window_indirection` page table, so the two same-pose captures are
///   near-identical. Observed central-rect Δ across runs is **bimodal** —
///   either ≈ 0.000 (frames byte-identical) or ≈ 8.7 (a small residual from
///   post-shift producer-refill / TAA-GI re-settling that has not fully
///   converged by capture B). Max observed post-fix Δ ≈ 8.7.
/// - **Threshold = 24.0**: ~2.75× headroom over the post-fix max (8.7) and
///   the pre-fix 59.38 violates it by 2.5×. A symptom-2 regression
///   (terrain translating a whole segment) lands deterministically in the
///   50-60 range and trips this; a correctly-addressed renderer stays well
///   under it.
pub const STREAMING_WINDOW_SHIFT_DELTA_FLOOR: f32 = 24.0;

/// **Liveness floor** (streaming-v2 Phase 3i). The gate's A-vs-B Δ comparison
/// false-PASSes when the streaming preset renders all-sky (both captures are
/// uniform sky → Δ≈0 → "world stayed fixed" verdict on a non-rendering
/// frame). To close that hole, capture A's central rect must show a
/// per-channel colour spread (max-min over the rect, averaged across R/G/B)
/// of at least this value — a sky-only rect is near-flat (spread → 0), a rect
/// containing terrain has a wide spread (terrain shading vs sky is tens of
/// levels). Conservative floor: a genuinely-rendered streaming frame's
/// central rect spans terrain + horizon + sky and spreads ≫ 16; pure sky
/// spreads only a few levels of gradient. 16.0 cleanly separates the two.
pub const STREAMING_WINDOW_SHIFT_LIVENESS_MIN_SPREAD: f32 = 16.0;

/// The window-origin advance the gate forces, in segments along X. `+1`
/// segment = 256 voxels. One segment is the minimal advance that exercises
/// the symptom-2 mechanism (the renderer re-addresses `chunks[]` one segment
/// over per origin advance).
pub const STREAMING_WINDOW_SHIFT_SEGMENTS_X: i32 = 1;

// ---------------------------------------------------------------------------
// Cross-system capture stash + observed-origin latches
// ---------------------------------------------------------------------------
//
// The gate's Update system (`drive_streaming_window_shift`) runs the
// `set_origin` shift; the driver's dedicated phases run the captures. The
// observed pre/post origins are stashed in atomics so the post-App assertion
// can report them. Capture A / B framebuffers are stashed in the
// driver-owned `StreamingWindowShiftState` resource.

/// True once the gate's Update system has fired the `set_origin` shift. One-shot.
static SHIFT_FIRED: AtomicBool = AtomicBool::new(false);

/// The residency origin X observed immediately BEFORE the forced shift.
/// `i32::MIN` sentinel = "not yet observed".
static ORIGIN_X_BEFORE: AtomicI32 = AtomicI32::new(i32::MIN);
/// The residency origin X observed immediately AFTER the forced shift.
static ORIGIN_X_AFTER: AtomicI32 = AtomicI32::new(i32::MIN);
/// The residency origin Z observed immediately BEFORE the forced shift.
static ORIGIN_Z_BEFORE: AtomicI32 = AtomicI32::new(i32::MIN);
/// The residency origin Z observed immediately AFTER the forced shift.
static ORIGIN_Z_AFTER: AtomicI32 = AtomicI32::new(i32::MIN);

/// Count of slot evictions the forced `set_origin` callback fired. Lets the
/// assertion confirm the shift did real work (a no-op shift fires zero).
static SHIFT_EVICTIONS: AtomicI32 = AtomicI32::new(-1);

/// The analytical metric — stashed by the assertion-time Δ computation so the
/// gate can self-report it even if PNG decode fails downstream.
static METRIC: Mutex<Option<StreamingWindowShiftMetric>> = Mutex::new(None);

/// Reset every latch — called by the defaults overlay so a re-run inside the
/// same process starts clean.
pub fn reset_streaming_window_shift_latches() {
    SHIFT_FIRED.store(false, Ordering::SeqCst);
    ORIGIN_X_BEFORE.store(i32::MIN, Ordering::SeqCst);
    ORIGIN_X_AFTER.store(i32::MIN, Ordering::SeqCst);
    ORIGIN_Z_BEFORE.store(i32::MIN, Ordering::SeqCst);
    ORIGIN_Z_AFTER.store(i32::MIN, Ordering::SeqCst);
    SHIFT_EVICTIONS.store(-1, Ordering::SeqCst);
    if let Ok(mut g) = METRIC.lock() {
        *g = None;
    }
}

/// The analytical metric the gate reduces the artefact to.
#[derive(Clone, Copy, Debug)]
pub struct StreamingWindowShiftMetric {
    /// Mean per-pixel RGB delta over the full frame, `0.0..=255.0`.
    pub full_frame_delta: f32,
    /// Mean per-pixel RGB delta over the central 30%×30% rect, `0.0..=255.0`.
    pub center_rect_delta: f32,
}

/// True once the gate's Update system has fired the `set_origin` shift.
pub fn shift_fired() -> bool {
    SHIFT_FIRED.load(Ordering::SeqCst)
}

// ---------------------------------------------------------------------------
// Driver-owned state — capture A / B framebuffers
// ---------------------------------------------------------------------------

/// streaming-v2 Phase 3h-gate — the `--streaming-window-shift` gate's
/// driver-owned capture stash.
///
/// The driver's `StreamingWindowShift*` phases populate `frame_a` / `frame_b`;
/// the `StreamingWindowShiftAssert` phase consumes them.
#[derive(Resource, Default)]
pub struct StreamingWindowShiftState {
    /// Capture A — boot residency origin.
    pub frame_a: Option<Framebuffer>,
    /// Capture B — residency origin advanced `+1` segment in X, same absolute
    /// camera pose as A.
    pub frame_b: Option<Framebuffer>,
}

// ---------------------------------------------------------------------------
// Defaults overlay + entry point
// ---------------------------------------------------------------------------

/// Apply the streaming-window-shift gate's defaults onto `args` in place.
///
/// Inherits the streaming-window preset install (`GridPreset::ProceduralStreaming`
/// + noise + VRAM budget) via [`crate::e2e::streaming_window::apply_streaming_window_defaults`],
/// then disables streaming-window's own analytical path and routes through this
/// gate's dedicated driver fast-path instead.
pub fn apply_streaming_window_shift_defaults(args: &mut crate::AppArgs) {
    // Inherit streaming-window's preset install (sets GridPreset::ProceduralStreaming
    // if user didn't override + the streaming knobs).
    crate::e2e::streaming_window::apply_streaming_window_defaults(args);
    // Disable streaming-window's own standard-driver analytical path; this
    // gate owns a dedicated driver fast-path.
    args.streaming_window_mode = false;
    args.streaming_window_shift_mode = true;
    reset_streaming_window_shift_latches();
    println!(
        "e2e_render --streaming-window-shift: booting procedural-streaming world \
         (seed={}, sea_level={:.1}, max_segments_per_frame={}); the gate captures \
         frame A at the boot residency origin, then forces a +{} segment(s) X \
         window-origin shift via WindowedSlotMap::set_origin WITHOUT moving the \
         camera in world space, then captures frame B at the IDENTICAL absolute \
         camera pose. Any A→B pixel delta is attributable to the origin shift \
         (zero camera parallax) — it captures symptom 2 (\"every reposition the \
         world moves forward\"). Metric: mean per-pixel RGB Δ over the full \
         frame + central rect. NOTE: the {:.1} delta floor is a PROVISIONAL \
         uncalibrated placeholder — this dispatch reports the raw pre-fix metric \
         only.",
        args.noise_seed,
        args.sea_level,
        args.max_segments_per_frame,
        STREAMING_WINDOW_SHIFT_SEGMENTS_X,
        STREAMING_WINDOW_SHIFT_DELTA_FLOOR,
    );
}

/// Boot the bevy-naadf App with the streaming-window-shift gate defaults.
/// Used by `bin/e2e_render.rs::parse_gate_command` to dispatch the gate.
pub fn run_streaming_window_shift() -> AppExit {
    let mut app_args = crate::AppArgs::default();
    apply_streaming_window_shift_defaults(&mut app_args);
    crate::run_e2e_render_with_args(app_args)
}

// ---------------------------------------------------------------------------
// The forced-shift Update system
// ---------------------------------------------------------------------------

/// `Update` system — forces exactly one window-origin `set_origin` shift when
/// the driver enters `StreamingWindowShiftDoShift` AND `streaming_window_shift_mode`
/// is set.
///
/// Mechanism (see the module doc for the isolation rationale):
///
/// 1. Read the current residency origin → stash as `ORIGIN_*_BEFORE`.
/// 2. Compute `new_origin = origin + (STREAMING_WINDOW_SHIFT_SEGMENTS_X, 0, 0)`.
/// 3. Call [`crate::streaming::WindowedSlotMap::set_origin`] directly on the
///    live `Residency` resource — this advances the window origin, evicting
///    out-of-window slots and rebuilding the GPU `window_indirection` table.
///    The eviction callback mirrors `residency_driver`'s Pass 1: it records
///    the eviction count and strips evicted slots from `dispatched_once`.
/// 4. Pin `residency.last_camera_seg` to the camera's CURRENT (unchanged)
///    world segment so the production `residency_driver` does NOT re-center
///    the origin back on its next tick — `do_shift` stays false because the
///    camera (`CameraAbsolutePosition`) never moved.
/// 5. Stash the post-shift origin → `ORIGIN_*_AFTER`.
///
/// Crucially the camera's [`crate::streaming::CameraAbsolutePosition`] is
/// **not touched** — the camera stays at the identical absolute world pose
/// across capture A and capture B. `track_and_pin_camera` (which runs every
/// `Update`) re-pins the camera `Transform` to window-local for the new
/// origin; that window-local re-pin is the legitimate, expected consequence
/// of the origin shift, and the renderer consuming it is exactly what makes
/// the symptom-2 artefact appear.
pub fn drive_streaming_window_shift(
    args: Option<Res<crate::AppArgs>>,
    state: Option<Res<super::driver::E2eState>>,
    residency: Option<ResMut<crate::streaming::Residency>>,
    abs_pos: Option<Res<crate::streaming::CameraAbsolutePosition>>,
) {
    let Some(args) = args else { return; };
    if !args.streaming_window_shift_mode {
        return;
    }
    let Some(state) = state else { return; };
    use super::driver::E2ePhase;
    if !matches!(state.phase, E2ePhase::StreamingWindowShiftDoShift) {
        return;
    }
    if SHIFT_FIRED.swap(true, Ordering::SeqCst) {
        // Already fired — one-shot.
        return;
    }
    let Some(mut residency) = residency else {
        eprintln!(
            "e2e_render --streaming-window-shift: Residency resource missing at \
             StreamingWindowShiftDoShift — the streaming preset install failed. \
             The post-App assertion will FAIL."
        );
        return;
    };

    let origin_before = residency.origin();
    ORIGIN_X_BEFORE.store(origin_before.x, Ordering::SeqCst);
    ORIGIN_Z_BEFORE.store(origin_before.z, Ordering::SeqCst);

    let new_origin = origin_before
        + IVec3::new(STREAMING_WINDOW_SHIFT_SEGMENTS_X, 0, 0);

    // Mirror `residency_driver` Pass 1's split-borrow: `set_origin` fires a
    // per-eviction callback while each evicted slot is still tracked.
    let mut evictions = 0i32;
    {
        let crate::streaming::Residency {
            window,
            dispatched_once,
            ..
        } = &mut *residency;
        window.set_origin(new_origin, |_w, slot| {
            evictions += 1;
            // Drop the dispatched-once marker so the slot can be re-dispatched
            // after a future bind — same bookkeeping `residency_driver` does.
            dispatched_once.remove(&slot);
        });
    }
    SHIFT_EVICTIONS.store(evictions, Ordering::SeqCst);

    // Pin `last_camera_seg` to the camera's CURRENT world segment so the
    // production `residency_driver` sees `do_shift == false` on its next
    // tick (the camera did not move, so `cam_seg` is unchanged) and leaves
    // this forced origin in place. Without this, `last_camera_seg` is still
    // the boot value and `residency_driver` would re-center the origin to
    // `target_origin_for_camera_seg(boot_seg)` on the very next frame —
    // undoing the shift before capture B.
    if let Some(abs) = abs_pos.as_deref() {
        let cam_seg = crate::streaming::world_voxel_to_segment(abs.pos_int);
        residency.last_camera_seg = Some(cam_seg.0);
    }

    let origin_after = residency.origin();
    ORIGIN_X_AFTER.store(origin_after.x, Ordering::SeqCst);
    ORIGIN_Z_AFTER.store(origin_after.z, Ordering::SeqCst);

    println!(
        "e2e_render --streaming-window-shift: forced WindowedSlotMap::set_origin — \
         origin {:?} -> {:?} (advanced +{} segment(s) in X); {} slot eviction(s); \
         camera CameraAbsolutePosition left untouched (camera stays at the \
         identical absolute world pose for capture B).",
        origin_before, origin_after, STREAMING_WINDOW_SHIFT_SEGMENTS_X, evictions,
    );
}

// ---------------------------------------------------------------------------
// Gate trait impl
// ---------------------------------------------------------------------------

/// streaming-v2 Phase 3h-gate — `--streaming-window-shift` Gate trait impl.
///
/// Mirrors the `StreamingMousePickGate` shape: a before/after capture pair
/// with the gate owning its own assertion. The driver's dedicated
/// `StreamingWindowShift*` phases drive the warmup → capture A → forced shift
/// → settle → capture B → assert flow.
pub struct StreamingWindowShiftGate;

impl Gate for StreamingWindowShiftGate {
    fn kind(&self) -> GateKind {
        GateKind::StreamingWindowShift
    }

    fn frame_budget(&self) -> FrameBudget {
        FrameBudget {
            // 200 frames warmup — cold-start admissions (512 slots / 4 per
            // frame ≈ 128 frames) + GI / TAA convergence on the streaming
            // terrain before capture A.
            warmup: STREAMING_WINDOW_SHIFT_WARMUP_FRAMES,
            // Frames between the forced shift and capture B — lets the
            // clear-on-bind queue drain, the producer refill admitted slots,
            // and TAA / GI re-stabilise.
            post_edit_wait: Some(STREAMING_WINDOW_SHIFT_POST_SHIFT_WAIT_FRAMES),
            drain: STREAMING_WINDOW_SHIFT_DRAIN_FRAMES,
        }
    }

    fn camera_pose(&self, _world_data: Option<&WorldData>) -> Option<Transform> {
        // The streaming install path (`install_procedural_streaming_world`)
        // writes the camera pose via `InitialCameraPose` at the streaming
        // world centre (sea_level + 32 up, looking +X). This gate keeps the
        // camera at that pose for the whole run — no orbit motion. Returns
        // `None` so the driver leaves the install-time pose alone; the
        // dedicated driver phases never write the camera Transform.
        None
    }

    fn assert(
        &self,
        before: Option<&Framebuffer>,
        after: Option<&Framebuffer>,
    ) -> Result<String, String> {
        assert_streaming_window_shift(before, after)
    }

    fn capture_filenames(&self) -> (Option<&'static str>, &'static str) {
        (
            Some(STREAMING_WINDOW_SHIFT_FRAME_A_PNG),
            STREAMING_WINDOW_SHIFT_FRAME_B_PNG,
        )
    }

    fn log_tag(&self) -> &'static str {
        "streaming_window_shift"
    }
}

// ---------------------------------------------------------------------------
// Frame budgets
// ---------------------------------------------------------------------------

/// Warmup frames before capture A — cold-start residency admissions
/// (512 slots / 4 per frame ≈ 128 frames) + GI / TAA convergence margin.
pub const STREAMING_WINDOW_SHIFT_WARMUP_FRAMES: u32 = 200;

/// Frames the driver waits between the forced `set_origin` shift and
/// capture B — lets the clear-on-bind queue drain, the producer refill the
/// newly-admitted slots, and TAA / GI re-stabilise around the shifted origin.
pub const STREAMING_WINDOW_SHIFT_POST_SHIFT_WAIT_FRAMES: u32 = 200;

/// Bounded drain frames for each async screenshot capture.
pub const STREAMING_WINDOW_SHIFT_DRAIN_FRAMES: u32 = 16;

// ---------------------------------------------------------------------------
// Screenshot persistence
// ---------------------------------------------------------------------------

/// Save `fb` as a PNG into this gate's screenshot directory under `filename`.
pub fn save_streaming_window_shift_screenshot(fb: &Framebuffer, filename: &str) {
    let dir = Path::new(STREAMING_WINDOW_SHIFT_SCREENSHOT_DIR);
    if let Err(e) = std::fs::create_dir_all(dir) {
        eprintln!(
            "e2e_render --streaming-window-shift: mkdir {} failed: {e}",
            dir.display()
        );
    }
    let path = dir.join(filename);
    match fb.save_png(&path) {
        Ok(()) => println!(
            "e2e_render --streaming-window-shift: screenshot saved to {}",
            path.display()
        ),
        Err(e) => eprintln!(
            "e2e_render --streaming-window-shift: {filename} save failed: {e}"
        ),
    }
}

// ---------------------------------------------------------------------------
// Post-App assertion
// ---------------------------------------------------------------------------

/// Run the streaming-window-shift gate's assertion against the two captures.
///
/// Reduces the world-translation artefact to an analytical metric: the mean
/// per-pixel RGB delta between capture A (boot origin) and capture B (origin
/// advanced `+1` segment in X, identical absolute camera pose), computed over
/// the full frame and over a central rect. Self-reports the metric to stdout.
///
/// **This dispatch only captures the pre-fix artefact.** The
/// [`STREAMING_WINDOW_SHIFT_DELTA_FLOOR`] comparison uses a PROVISIONAL
/// uncalibrated placeholder threshold — the verdict is reported but is NOT
/// load-bearing. The real threshold is calibrated downstream against
/// user-confirmed pre-fix captures.
pub fn assert_streaming_window_shift(
    before: Option<&Framebuffer>,
    after: Option<&Framebuffer>,
) -> Result<String, String> {
    // Confirm the forced shift actually fired and did real work.
    let shift_fired = SHIFT_FIRED.load(Ordering::SeqCst);
    let ox_before = ORIGIN_X_BEFORE.load(Ordering::SeqCst);
    let ox_after = ORIGIN_X_AFTER.load(Ordering::SeqCst);
    let oz_before = ORIGIN_Z_BEFORE.load(Ordering::SeqCst);
    let oz_after = ORIGIN_Z_AFTER.load(Ordering::SeqCst);
    let evictions = SHIFT_EVICTIONS.load(Ordering::SeqCst);

    let origin_msg = format!(
        "set_origin shift {} — origin X {} -> {}, origin Z {} -> {}, evictions={}",
        if shift_fired { "FIRED" } else { "DID NOT FIRE" },
        fmt_origin(ox_before),
        fmt_origin(ox_after),
        fmt_origin(oz_before),
        fmt_origin(oz_after),
        if evictions < 0 {
            "<not recorded>".to_string()
        } else {
            evictions.to_string()
        },
    );

    if !shift_fired || ox_before == i32::MIN || ox_after == i32::MIN {
        return Err(format!(
            "streaming-window-shift gate FAIL — the forced window-origin shift \
             never fired. {origin_msg}. The gate's Update system \
             (`drive_streaming_window_shift`) did not reach the \
             StreamingWindowShiftDoShift phase, or the `Residency` resource was \
             missing (streaming preset install failed)."
        ));
    }
    if ox_after == ox_before {
        return Err(format!(
            "streaming-window-shift gate FAIL — the forced `set_origin` was a \
             no-op (origin unchanged). {origin_msg}. The shift must advance the \
             origin for the symptom-2 mechanism to manifest."
        ));
    }

    let (Some(a), Some(b)) = (before, after) else {
        return Err(format!(
            "streaming-window-shift gate FAIL — one or both captures are missing \
             (frame_a={}, frame_b={}). {origin_msg}.",
            before.is_some(),
            after.is_some(),
        ));
    };

    if a.width() != b.width() || a.height() != b.height() {
        return Err(format!(
            "streaming-window-shift gate FAIL — capture A {}x{} vs capture B {}x{} \
             dimension mismatch. {origin_msg}.",
            a.width(),
            a.height(),
            b.width(),
            b.height(),
        ));
    }

    // streaming-v2 Phase 3i — LIVENESS CLAUSE. This gate compares capture A
    // vs B; when the streaming preset renders all-sky BOTH captures are
    // uniform sky, the A->B Δ is ≈0, and the symptom-2 verdict below
    // false-PASSes (sky == sky). Before trusting the Δ, assert capture A's
    // central rect is NOT uniform sky — i.e. the world actually rendered.
    // A non-rendering frame is a terrain-producer failure, not a symptom-2
    // PASS. Metric: per-channel colour spread (max-min) of A's central rect;
    // a sky-only rect is near-flat, a rect with terrain has a wide spread.
    let (lfx0, lfy0, lfx1, lfy1) = STREAMING_WINDOW_SHIFT_DIFF_RECT_FRACS;
    let liveness_rect = Rect::from_fractional(a, lfx0, lfy0, lfx1, lfy1);
    let a_central_spread = region_channel_spread(a, liveness_rect);
    if a_central_spread < STREAMING_WINDOW_SHIFT_LIVENESS_MIN_SPREAD {
        return Err(format!(
            "streaming-window-shift gate FAIL — LIVENESS: capture A's central \
             rect is near-uniform (per-channel colour spread {a_central_spread:.2} \
             < {:.2} floor) — the streaming preset rendered all-sky / no \
             terrain. {origin_msg}. The symptom-2 Δ comparison is meaningless \
             on a non-rendering frame (sky-vs-sky Δ≈0 would false-PASS); this \
             is a terrain-producer failure upstream of the symptom-2 metric.",
            STREAMING_WINDOW_SHIFT_LIVENESS_MIN_SPREAD,
        ));
    }

    // The metric. A correctly-addressed renderer drives both deltas toward ~0
    // (the camera's absolute world pose is identical across A and B, so a
    // correct renderer produces the same frame — only TAA / GI temporal
    // jitter survives). The symptom-2 bug drives them large (visible terrain
    // translation re-addressed by the origin shift).
    let full_frame_delta = a.mean_pixel_delta(b);
    let (fx0, fy0, fx1, fy1) = STREAMING_WINDOW_SHIFT_DIFF_RECT_FRACS;
    let rect = Rect::from_fractional(b, fx0, fy0, fx1, fy1);
    let center_rect_delta = region_mean_pixel_delta(a, b, rect);

    let metric = StreamingWindowShiftMetric {
        full_frame_delta,
        center_rect_delta,
    };
    if let Ok(mut g) = METRIC.lock() {
        *g = Some(metric);
    }

    let metric_msg = format!(
        "ANALYTICAL METRIC — A->B mean per-pixel RGB Δ: full-frame={full_frame_delta:.3}, \
         central-rect=({},{},{},{}) frac=({fx0:.2},{fy0:.2},{fx1:.2},{fy1:.2}) \
         Δ={center_rect_delta:.3}",
        rect.x0, rect.y0, rect.x1, rect.y1,
    );

    // Calibrated verdict (streaming-v2 Phase 3h-impl) — symptom-2 PASS iff
    // the central-rect Δ is below the calibrated floor.
    let artefact_present = center_rect_delta >= STREAMING_WINDOW_SHIFT_DELTA_FLOOR;

    println!("e2e_render --streaming-window-shift: {origin_msg}");
    println!("e2e_render --streaming-window-shift: {metric_msg}");
    println!(
        "e2e_render --streaming-window-shift: verdict (calibrated floor {:.1}): \
         central-rect Δ {:.3} {} floor — {}",
        STREAMING_WINDOW_SHIFT_DELTA_FLOOR,
        center_rect_delta,
        if artefact_present { ">=" } else { "<" },
        if artefact_present {
            "symptom-2 artefact PRESENT (the streamed world translated on the \
             origin shift)"
        } else {
            "world stayed fixed across the origin shift"
        },
    );

    if artefact_present {
        return Err(format!(
            "streaming-window-shift gate FAIL — symptom 2 PRESENT. {origin_msg}. \
             {metric_msg}. Central-rect Δ {center_rect_delta:.3} >= calibrated \
             floor {:.1} — the streamed world translated on the window-origin \
             shift (the camera's absolute world pose was held identical across \
             captures A and B, so any Δ this large is a re-addressing artefact).",
            STREAMING_WINDOW_SHIFT_DELTA_FLOOR,
        ));
    }

    Ok(format!(
        "streaming-window-shift gate PASS — symptom 2 resolved. {origin_msg}. \
         {metric_msg}. Central-rect Δ {center_rect_delta:.3} < calibrated floor \
         {:.1} — the world stayed fixed in world space across the origin shift.",
        STREAMING_WINDOW_SHIFT_DELTA_FLOOR,
    ))
}

/// Format a stashed origin atomic for logging (`i32::MIN` = not observed).
fn fmt_origin(v: i32) -> String {
    if v == i32::MIN {
        "<not observed>".to_string()
    } else {
        v.to_string()
    }
}

/// Mean per-pixel RGB delta between `a` and `b` over `rect`, `0.0..=255.0`.
/// Mirrors `streaming_mouse_pick::region_mean_pixel_delta`.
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

/// streaming-v2 Phase 3i — per-channel colour spread (`max - min`, averaged
/// across R/G/B) of `fb` over `rect`, `0.0..=255.0`. A uniform-sky rect is
/// near-flat (spread → 0); a rect containing rendered terrain has a wide
/// spread. Used by the liveness clause to reject all-sky capture-A frames.
fn region_channel_spread(fb: &Framebuffer, rect: Rect) -> f32 {
    let mut min = [255u8; 3];
    let mut max = [0u8; 3];
    let mut n = 0u64;
    for y in rect.y0..rect.y1 {
        for x in rect.x0..rect.x1 {
            let p = fb.pixel(x, y);
            for c in 0..3 {
                min[c] = min[c].min(p[c]);
                max[c] = max[c].max(p[c]);
            }
            n += 1;
        }
    }
    if n == 0 {
        return 0.0;
    }
    let mut acc = 0.0f32;
    for c in 0..3 {
        acc += (max[c] as f32) - (min[c] as f32);
    }
    acc / 3.0
}

/// Resolve the absolute on-disk paths of the two capture PNGs.
pub fn capture_png_paths() -> (PathBuf, PathBuf) {
    let dir = PathBuf::from(STREAMING_WINDOW_SHIFT_SCREENSHOT_DIR);
    (
        dir.join(STREAMING_WINDOW_SHIFT_FRAME_A_PNG),
        dir.join(STREAMING_WINDOW_SHIFT_FRAME_B_PNG),
    )
}
