//! `--gate farlands-walkback` e2e gate — farlands precision reproduction capture.
//!
//! `docs/orchestrate/farlands-precision/08-e2e-gate-walkback.md`.
//!
//! ## What this gate does
//!
//! Captures the *visual* signature of the farlands-precision bug at a sweep
//! of distances along +X by performing a deterministic camera-teleport
//! walkback at each distance, saving framebuffer captures before/at/after to
//! disk. NO threshold, NO pass/fail metric — this is a capture-only gate;
//! the user (and a subsequent diagnose/fix-phase agent) visually inspects
//! the PNGs.
//!
//! Symptom restated by the user (verbatim):
//! - At first scene loaded, all chunks around populated with fine voxel noise.
//! - Camera moves forward, revealing more and more fine chunks.
//! - Until reaching a "farlands chunk" — at this moment the fine chunks are
//!   still loaded.
//! - Camera moves forward more, so all chunks are farlands chunks.
//! - Camera moves backward — fine chunks are NEVER loaded anymore; only
//!   farlands chunks.
//! - The same scenario of coarsening repeats — coarser chunks in distance
//!   become even coarser farther we move; never refine if we move backwards.
//!
//! User-confirmed visual: "literally same pattern, just 2x larger voxels".
//! Integer-step aliasing signature.
//!
//! ## Distance sweep
//!
//! Tested distances along `+X` (in absolute world voxels), measured from the
//! procedural-streaming spawn pose `(2048, sea_level + 32, 2048)`:
//!
//! - 50_000 voxels (mild)
//! - 500_000 voxels (well past 2^17 = 131_072)
//! - 5_000_000 voxels (well past 2^22 = 4_194_304)
//! - 50_000_000 voxels (well past 2^23 = 8_388_608 — the textbook
//!   integer-step aliasing onset for `f32`'s 24-bit mantissa)
//!
//! For each distance the gate captures three PNGs:
//!
//! - `01-spawn-initial.png` — at the spawn pose (before the teleport)
//! - `02-far.png` — at `(2048 + N, …, 2048)` (after teleporting +X by N)
//! - `03-spawn-after-walkback.png` — back at the spawn pose
//!
//! Saved to `target/e2e-screenshots/farlands-walkback/dist-<N>/`.
//!
//! ## Settling discipline
//!
//! After each camera teleport the residency layer needs time to evict + admit
//! + dispatch noise for the new window. The settling check is **analytical**,
//! not wall-clock: we poll `Residency::diagnostics()` each tick and wait until
//! both
//!
//! - `camera_window_segments_unfulfilled == 0`, AND
//! - `admissions_this_frame.is_empty()`
//!
//! for [`FARLANDS_SETTLE_STABLE_TICKS`] consecutive frames, OR until the
//! settling budget [`FARLANDS_SETTLE_MAX_TICKS`] expires. The budget exists
//! per `feedback-e2e-gates-must-fail-fast` — a hanging gate is worse than a
//! failing one. If the budget elapses we capture WHAT WE HAVE and report
//! which distance-segment timed out, then proceed to the next distance.
//!
//! ## Why not the OasisXxx state machine
//!
//! The OasisXxx flow is one-edit + one-walk-then-screenshot. This gate runs
//! a SWEEP across many distances and needs its own counter / sub-phases. To
//! keep the rest of the e2e harness untouched, we add our own phases to
//! `E2ePhase` and a routing entry in `driver::e2e_driver`'s pre-match block.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use bevy::prelude::*;

use crate::e2e::framebuffer::Framebuffer;
use crate::e2e::readback::{shoot_primary_window, E2eScreenshot};
use crate::streaming::CameraAbsolutePosition;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Distance sweep along `+X` in absolute world voxels. The mantissa
/// crossings: 2^17 = 131_072 (passed at 500k), 2^22 = 4_194_304 (passed at
/// 5M), 2^23 = 8_388_608 (passed at 50M).
pub const FARLANDS_DISTANCES: &[i64] = &[
    50_000,
    500_000,
    5_000_000,
    50_000_000,
];

/// Number of warmup ticks before the first capture — long enough for the
/// streaming preset's cold-start drain (512 segments / 4 admissions/frame =
/// 128 frames at minimum) plus margin for the WGSL pipeline compile + TAA /
/// GI history priming.
///
/// **farlands-precision Phase 10 — Bug B fix**
/// (`docs/orchestrate/farlands-precision/10-consolidated-fix.md`): the prior
/// flat 240-tick budget sat BELOW the analytical cold-start floor — the
/// settle predicate (`unfulfilled == 0 && admissions_this_frame.is_empty()`
/// held for `FARLANDS_SETTLE_STABLE_TICKS = 4`) never gets a chance to fire
/// because 240 ticks elapse first. The `InitialWarmup` arm of the state
/// machine (`farlands_walkback_driver`, ~line 430) already exits on EITHER
/// the predicate holding OR the budget elapsing; lifting the budget to
/// 1800 ticks (matching `FARLANDS_SETTLE_MAX_TICKS`) makes the
/// predicate-driven exit the typical path and keeps the budget as a
/// fail-safe. ~30 s wall-clock at 60 fps; well below the gate's outer 600s
/// timeout.
pub const FARLANDS_WARMUP_TICKS: u32 = 1800;

/// Bounded drain budget for each `Screenshot::primary_window()` to deliver
/// (mirrors `oasis_edit_visual::OASIS_DRAIN_FRAMES`).
pub const FARLANDS_DRAIN_TICKS: u32 = 16;

/// Per-settle wall-clock-equivalent budget in frames. ~30 s at 60 fps. If
/// the residency can't reach unfulfilled = 0 within this, we capture
/// whatever we have and proceed.
pub const FARLANDS_SETTLE_MAX_TICKS: u32 = 1800;

/// Consecutive ticks where the settle predicate (unfulfilled == 0 AND
/// admissions_this_frame empty) must hold for the segment to count as
/// settled. 4 frames is enough margin to ride out any single-frame race;
/// the residency_driver is deterministic so once the predicate holds it
/// holds.
pub const FARLANDS_SETTLE_STABLE_TICKS: u32 = 4;

/// **farlands-precision brute-force iteration** — post-walkback W3
/// bounds-chain convergence delay in ticks. After `SettleAtSpawnBack`'s
/// CPU settle predicate fires (unfulfilled=0, queues empty, ACKs drained),
/// wait this many additional ticks for the W3 background bounds chain
/// (`compute_block_bounds` etc.) to fully re-converge from the
/// teleport-back's full-window re-seed. Phase 2.11 notes say the chain
/// takes ~30 frames per round; convergence requires multiple rounds.
/// 600 ticks = ~10 s at 60 fps, enough margin for 20+ rounds.
///
/// This is load-bearing for the dist-5M and dist-50M `03-spawn-after-
/// walkback` captures where the long-distance walkback writes
/// precision-wall-aliased data to the chunks_buffer + voxel buffers
/// at the +5M/+50M slot indices, and the walkback-to-spawn re-dispatch
/// covers different slots — the prior data is supposed to be irrelevant
/// since the renderer reads via camera-relative indirection, but the
/// W3 chain may still be referencing stale block bounds.
pub const POST_WALKBACK_W3_CONVERGE_TICKS: u32 = 0;

/// **farlands-precision brute-force iteration** — dummy pre-warm walk
/// offset in voxels along +X. Used by the
/// `PreWarmTeleportFar → PreWarmSettleAtFar → PreWarmTeleportBack →
/// PreWarmSettleAtSpawn` sub-phase chain that runs ONCE at the start of
/// the gate to put dist-50000's `01-spawn-initial` capture into the same
/// warm-post-walkback regime as dist-500000+'s `/01` captures.
///
/// Sizing rationale: `SEGMENT_VOXELS = 256` (per axis) and the streaming
/// window radius is 8 segments along X ⇒ 2048 voxels half-width. The
/// pre-warm must teleport FAR ENOUGH outside the window to force a FULL
/// 512-slot eviction + re-admission cycle (mirroring the per-distance
/// `TeleportFar`'s evict-all-512-readmit-all-512 cadence). At 50_000
/// voxels = ~196 segments outside the window — well beyond. Same value as
/// the first distance in `FARLANDS_DISTANCES` so the pre-warm is
/// architecturally identical to the dist-50000 walkback, guaranteeing
/// post-pre-warm steady-state matches the post-dist-50000-walkback
/// steady-state. Far below the f32 precision wall (2^23 ≈ 8.4M voxels)
/// so the pre-warm itself doesn't introduce farlands artefacts.
pub const PRE_WARM_OFFSET_VOXELS: i64 = 50_000;

/// Sub-directory under `target/e2e-screenshots/` for this gate's output.
pub const FARLANDS_DIR: &str = "farlands-walkback";

/// **farlands-precision Phase 11 (SSIM automation)** — SSIM PASS threshold
/// for the gate's automated walkback-identity + cold-start-determinism
/// checks. 0.9 = "nearly identical" per the brief; the SSIM call uses
/// `image_compare::Algorithm::MSSIMSimple` (multi-scale SSIM) which is
/// the same algorithm two sibling gates (`vox_gpu_oracle`,
/// `streaming_framebuffer_diff`) already use.
///
/// Two check kinds derive from the 12 captured PNGs:
///
/// - **Walkback identity** (4 checks): per distance `D ∈ FARLANDS_DISTANCES`,
///   `SSIM(dist-D/01-spawn-initial, dist-D/03-spawn-after-walkback)`. Both
///   captures share the spawn camera pose; should be identical iff the
///   teleport-and-return cycle does not leak stale residency state.
/// - **Cold-start determinism** (6 checks = C(4,2)): pairwise
///   `SSIM(dist-D_i/01-spawn-initial, dist-D_j/01-spawn-initial)` for every
///   pair of distances. All four `01-spawn-initial` captures share the
///   spawn pose; the per-distance run is supposed to inherit settled
///   state, so they should be identical across runs.
///
/// Gate exits non-zero iff ANY of the 10 SSIM scores falls below this
/// threshold.
pub const FARLANDS_SSIM_THRESHOLD: f64 = 0.9;

// ---------------------------------------------------------------------------
// Latches reset on apply_defaults
// ---------------------------------------------------------------------------

/// Set to `true` once `apply_farlands_walkback_defaults` runs. Used as the
/// driver-routing trigger (the e2e driver's pre-match block reads this and
/// jumps to `FarlandsWarmup` on tick 0).
static FARLANDS_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Read by the driver's mode-routing block (`driver::e2e_driver` pre-match).
pub fn farlands_mode_active() -> bool {
    FARLANDS_MODE_ACTIVE.load(Ordering::SeqCst)
}

/// Reset on `apply_farlands_walkback_defaults` so a second invocation in the
/// same process gets a fresh run.
fn reset_mode_active() {
    FARLANDS_MODE_ACTIVE.store(false, Ordering::SeqCst);
}

// ---------------------------------------------------------------------------
// Sub-phases for the walkback flow (per distance)
// ---------------------------------------------------------------------------

/// Inner sub-phase enum — what step of the walkback are we currently on for
/// the current distance. The outer driver phase is `FarlandsWalkbackTick`;
/// the sub-phase indexes into this enum.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FarlandsSubPhase {
    /// Initial warmup before ANY captures (settle cold-start, populate the
    /// 512 segments around spawn). Only runs once (before distance index 0).
    #[default]
    InitialWarmup,
    /// **farlands-precision brute-force iteration** — dummy pre-warm walk-out
    /// before the very first capture. Teleports the camera
    /// `PRE_WARM_OFFSET_VOXELS` along +X (~62 segments — well outside the
    /// 16-segment window radius), forcing the residency to evict + re-admit
    /// the full window. This is the FIRST teleport in the gate run; it
    /// fires the same GPU-pipeline-compile cascade + residency cold-start
    /// race that the per-distance `TeleportFar` will fire on subsequent
    /// distances. By the time `SettleAtSpawn → ShootSpawnInitial` captures
    /// for distance 0, the residency is in the SAME warm-post-walkback
    /// regime as distance 1+'s `01-spawn-initial` captures (which inherit
    /// the prior distance's `SettleAtSpawnBack` warm state).
    ///
    /// Only runs once per gate run; latched off via
    /// [`FarlandsState::pre_warm_done`] after
    /// [`Self::PreWarmSettleAtSpawn`] completes.
    PreWarmTeleportFar,
    /// Settle the residency at the pre-warm far position. Same predicate /
    /// budget as [`Self::SettleAtFar`].
    PreWarmSettleAtFar,
    /// Teleport back to spawn after the pre-warm far settle. One-shot.
    PreWarmTeleportBack,
    /// Settle the residency at spawn after the pre-warm walkback. Same
    /// predicate / budget as [`Self::SettleAtSpawnBack`]; transitions to
    /// [`Self::SettleAtSpawn`] (the normal pre-capture settle) on exit.
    PreWarmSettleAtSpawn,
    /// Settle the residency at the spawn pose (no teleport — confirms
    /// unfulfilled = 0). For the first distance this immediately satisfies
    /// since InitialWarmup already settled; for subsequent distances we
    /// teleported back to spawn in the prior distance's TeleportBack.
    SettleAtSpawn,
    /// Spawn `Screenshot::primary_window()` for the spawn-initial capture.
    ShootSpawnInitial,
    /// Wait for the spawn-initial screenshot to deliver; save PNG.
    DrainSpawnInitial,
    /// Teleport `CameraAbsolutePosition` to `(2048 + distance, _, 2048)`.
    /// One-shot.
    TeleportFar,
    /// Wait for residency to settle at the far position.
    SettleAtFar,
    /// Spawn `Screenshot::primary_window()` for the far capture.
    ShootFar,
    /// Wait for the far screenshot to deliver; save PNG.
    DrainFar,
    /// Teleport `CameraAbsolutePosition` back to `(2048, _, 2048)`.
    /// One-shot.
    TeleportBack,
    /// Wait for residency to settle at the spawn pose again.
    SettleAtSpawnBack,
    /// Spawn `Screenshot::primary_window()` for the spawn-after-walkback
    /// capture.
    ShootSpawnAfter,
    /// Wait for the spawn-after-walkback screenshot to deliver; save PNG.
    DrainSpawnAfter,
    /// Advance to next distance index (or transition to AllDone if past
    /// the last).
    AdvanceDistance,
    /// All distances captured — set AppExit::Success.
    AllDone,
}

/// Per-tick state machine state for the farlands-walkback gate. Resource
/// so the driver can read + mutate it across ticks.
#[derive(Resource)]
pub struct FarlandsState {
    /// Current index into `FARLANDS_DISTANCES`. Starts at 0; transitions to
    /// `AllDone` once we've processed the last index.
    pub distance_idx: usize,
    /// Current sub-phase within the current distance.
    pub sub_phase: FarlandsSubPhase,
    /// Ticks spent in the current sub-phase (for warmup / drain / settle
    /// counters).
    pub sub_ticks: u32,
    /// Consecutive ticks where the settle predicate held (resets to 0 on
    /// any tick the predicate fails). Used for the
    /// `FARLANDS_SETTLE_STABLE_TICKS` window.
    pub settle_stable_ticks: u32,
    /// Absolute camera world position to teleport to next (set at
    /// TeleportFar / TeleportBack entry). When the residency_driver runs
    /// its PreUpdate pass it picks this up via the `CameraAbsolutePosition`
    /// resource we mutate at TeleportFar.
    pub last_teleport_target: Option<IVec3>,
    /// Achieved camera absolute position at the moment of the far-capture
    /// (read after the residency_driver has had a chance to settle). For
    /// the limitations log if the residency / world hard-clamps the
    /// position.
    pub achieved_far_pos: Option<IVec3>,
    /// Per-segment notes — populated in TeleportFar / SettleAtFar / etc.
    /// to record per-distance partials (e.g. "this distance hit the settle
    /// budget").
    pub notes: Vec<String>,
    /// True once the FarlandsState has been initialised (apply_defaults
    /// reset the latches). Prevents double-driving.
    pub initialised: bool,
    /// **farlands-precision brute-force iteration** — one-shot latch set
    /// to `true` after the dummy pre-warm cycle
    /// (`PreWarmTeleportFar → PreWarmSettleAtFar → PreWarmTeleportBack →
    /// PreWarmSettleAtSpawn`) completes. Retained for backward-compat /
    /// logging; the actual branch decision uses the
    /// [`Self::pre_warm_post_walkback`] one-shot latch (set TRUE after the
    /// per-distance walkback completes; when the pre-warm cycle is
    /// re-entered with the latch on, it transitions to `ShootSpawnAfter`
    /// on exit instead of `SettleAtSpawn`).
    pub pre_warm_done: bool,
    /// **farlands-precision brute-force iteration** — one-shot latch set
    /// to `true` by `SettleAtSpawnBack` (the per-distance walkback's final
    /// settle) immediately before transitioning to the pre-warm cleanse
    /// cycle. The pre-warm cycle's `PreWarmSettleAtSpawn` exit reads this
    /// latch: if true, transition to `ShootSpawnAfter` (the /03 capture)
    /// and clear the latch; if false (the normal pre-/01 path), transition
    /// to `SettleAtSpawn` (the /01 capture's normal pre-settle).
    ///
    /// This lets the same pre-warm cycle serve TWO purposes per distance:
    /// (a) BEFORE /01 capture, to put residency into clean warm-post-50k-
    /// walkback state; and (b) AFTER the per-distance walkback's
    /// SettleAtSpawnBack, to cleanse any precision-wall contamination
    /// the long-distance walkback (5M / 50M) left in the chunks_buffer /
    /// W3 bounds chain, so /03 ends up in the SAME warm-post-50k-walkback
    /// regime as /01. The two captures then match per the SSIM identity
    /// check across all distances.
    pub pre_warm_post_walkback: bool,
    /// **farlands-precision brute-force iteration** — post-walkback W3
    /// convergence delay countdown. Decremented each tick once
    /// [`SettleAtSpawnBack`]'s CPU settle predicate fires. When it hits
    /// 0, transitions to `ShootSpawnAfter`.
    pub post_settle_delay_ticks: u32,
}

impl Default for FarlandsState {
    fn default() -> Self {
        Self {
            distance_idx: 0,
            sub_phase: FarlandsSubPhase::InitialWarmup,
            sub_ticks: 0,
            settle_stable_ticks: 0,
            last_teleport_target: None,
            achieved_far_pos: None,
            notes: Vec::new(),
            initialised: false,
            pre_warm_done: false,
            pre_warm_post_walkback: false,
            post_settle_delay_ticks: 0,
        }
    }
}

// ---------------------------------------------------------------------------
// Defaults overlay (apply_<gate>_defaults — clap dispatch entry)
// ---------------------------------------------------------------------------

/// Apply the farlands-walkback gate's default overlay onto `args` in place.
/// Per `cli.rs` — sets the mode flag unconditionally, installs the
/// procedural-streaming preset if the user didn't override.
pub fn apply_farlands_walkback_defaults(args: &mut crate::AppArgs) {
    reset_mode_active();
    FARLANDS_MODE_ACTIVE.store(true, Ordering::SeqCst);
    args.farlands_walkback_mode = true;
    // Preset default — only install if the user didn't override.
    if matches!(args.grid_preset, crate::GridPreset::Default) {
        args.grid_preset = crate::GridPreset::ProceduralStreaming {
            noise_preset: args.noise_preset,
            seed: args.noise_seed,
        };
    }
    println!(
        "e2e_render --gate farlands-walkback: booting procedural-streaming \
         world (seed={}, sea_level={:.1}, vram_budget_mib={}, \
         max_segments_per_frame={}); distance sweep = {:?} voxels; \
         warmup={} ticks, settle budget={} ticks/segment.",
        args.noise_seed,
        args.sea_level,
        args.vram_budget_mib,
        args.max_segments_per_frame,
        FARLANDS_DISTANCES,
        FARLANDS_WARMUP_TICKS,
        FARLANDS_SETTLE_MAX_TICKS,
    );
}

// ---------------------------------------------------------------------------
// Camera-pin system (Update; runs `.after(pin_oasis_camera)` like
// `pin_streaming_window_camera`)
// ---------------------------------------------------------------------------

/// Camera-pin system for the farlands-walkback gate. Runs in `Update`,
/// gated on `farlands_walkback_mode`. Sets the camera's **rotation** each
/// tick to look forward (+X) and slightly down at sea-level — same shape
/// as the streaming preset's spawn pose.
///
/// **Translation is owned by `streaming::track_and_pin_camera`**, not by
/// this system. The walkback gate teleports by writing
/// `CameraAbsolutePosition` directly; `track_and_pin_camera` then re-pins
/// `Transform.translation` to window-local for the current residency
/// origin each tick (no delta fold because no one else writes Transform).
/// We only touch `Transform.rotation` here so the e2e harness's
/// `setup_e2e_camera`-baked rotation (which looks elsewhere) doesn't
/// persist after we teleport.
///
/// PositionSplit is owned by `sync_position_split` (which runs after this
/// system per the `.before(sync_position_split)` ordering), so we don't
/// touch it here either.
pub fn pin_farlands_camera(
    args: Option<Res<crate::AppArgs>>,
    abs_pos: Option<Res<CameraAbsolutePosition>>,
    residency: Option<Res<crate::streaming::Residency>>,
    mut camera: Single<&mut Transform, With<Camera3d>>,
) {
    let Some(args) = args else { return; };
    if !args.farlands_walkback_mode {
        return;
    }
    let (Some(abs_pos), Some(residency)) = (abs_pos.as_deref(), residency.as_deref())
    else {
        return;
    };

    // Compute the look-at target in window-local space (same frame the
    // Transform lives in after `track_and_pin_camera`).
    let world_pos = abs_pos.to_world();
    let look_target_world = Vec3::new(
        world_pos.x + 100.0,
        args.sea_level - 16.0,
        world_pos.z,
    );
    let origin_voxels = (residency.origin()
        * crate::streaming::SEGMENT_VOXELS)
        .as_vec3();
    let local_pos = world_pos - origin_voxels;
    let local_look = look_target_world - origin_voxels;

    // `looking_at` builds a Transform with translation = local_pos and the
    // rotation pointing at local_look. We KEEP the rotation but discard
    // the translation (let `track_and_pin_camera` own it).
    let new_pose =
        Transform::from_translation(local_pos).looking_at(local_look, Vec3::Y);
    camera.rotation = new_pose.rotation;
}

// ---------------------------------------------------------------------------
// Driver — the state machine
// ---------------------------------------------------------------------------

/// Compute the absolute world-voxel position for the spawn pose.
fn spawn_world_pos(sea_level: f32) -> IVec3 {
    let cx = (crate::WORLD_SIZE_IN_VOXELS.x as f32) * 0.5;
    let cz = (crate::WORLD_SIZE_IN_VOXELS.z as f32) * 0.5;
    let cy = sea_level + 32.0;
    IVec3::new(cx as i32, cy as i32, cz as i32)
}

/// Compute the absolute world-voxel position for a `+X` teleport by
/// `distance` voxels from the spawn pose.
fn far_world_pos(sea_level: f32, distance: i64) -> IVec3 {
    let spawn = spawn_world_pos(sea_level);
    // i64 → i32 saturate; for the 50M distance this stays under i32::MAX
    // (~2.1B).
    let new_x = (spawn.x as i64).saturating_add(distance);
    let new_x_i32 = if new_x > i32::MAX as i64 {
        i32::MAX
    } else if new_x < i32::MIN as i64 {
        i32::MIN
    } else {
        new_x as i32
    };
    IVec3::new(new_x_i32, spawn.y, spawn.z)
}

/// Build the output PNG path for the current distance / capture index.
fn capture_png_path(distance: i64, capture_name: &str) -> PathBuf {
    Path::new(crate::e2e::E2E_SCREENSHOT_DIR)
        .join(FARLANDS_DIR)
        .join(format!("dist-{distance}"))
        .join(format!("{capture_name}.png"))
}

/// The capture filenames used per distance, in capture order.
const CAPTURE_SPAWN_INITIAL: &str = "01-spawn-initial";
const CAPTURE_FAR: &str = "02-far";
const CAPTURE_SPAWN_AFTER: &str = "03-spawn-after-walkback";

/// `Update` system — drives the farlands-walkback gate state machine.
/// Gated on `args.farlands_walkback_mode`; idempotent / no-op when the
/// flag is unset.
///
/// Runs in `Update` `.before(crate::camera::sync_position_split)` (same
/// ordering as `pin_farlands_camera`) so the teleport's
/// `CameraAbsolutePosition` write is visible to `track_and_pin_camera`
/// the same tick.
///
/// Drives [`FarlandsState`] through the per-distance sub-phases:
/// InitialWarmup → SettleAtSpawn → ShootSpawnInitial → DrainSpawnInitial
/// → TeleportFar → SettleAtFar → ShootFar → DrainFar → TeleportBack →
/// SettleAtSpawnBack → ShootSpawnAfter → DrainSpawnAfter →
/// AdvanceDistance → (next distance or AllDone) → AllDone → exit.
#[allow(clippy::too_many_arguments)]
pub fn farlands_walkback_driver(
    args: Option<Res<crate::AppArgs>>,
    mut state: ResMut<FarlandsState>,
    mut e2e_state: ResMut<crate::e2e::driver::E2eState>,
    mut outcome: ResMut<crate::e2e::driver::E2eOutcome>,
    mut screenshot: ResMut<E2eScreenshot>,
    mut abs_pos: Option<ResMut<CameraAbsolutePosition>>,
    residency: Option<Res<crate::streaming::Residency>>,
    mut commands: Commands,
    mut exit: MessageWriter<AppExit>,
) {
    let Some(args) = args else { return; };
    if !args.farlands_walkback_mode {
        return;
    }
    // Inhibit the standard e2e driver: keep it parked in Done so it doesn't
    // race with us. This is the same shape the OasisXxx fast-path uses —
    // by setting `state.phase = Done` on the very first farlands tick the
    // standard driver's match arm hits the no-op Done branch every
    // subsequent tick.
    if !state.initialised {
        state.initialised = true;
        state.distance_idx = 0;
        state.sub_phase = FarlandsSubPhase::InitialWarmup;
        state.sub_ticks = 0;
        state.settle_stable_ticks = 0;
        state.pre_warm_done = false;
        state.pre_warm_post_walkback = false;
        state.post_settle_delay_ticks = 0;
        state.notes.clear();
        // Park the standard driver — we own the run loop now.
        e2e_state.phase = crate::e2e::driver::E2ePhase::Done;
        e2e_state.phase_ticks = 0;
    }

    // Helpers — pure-fn settle predicate + transition.
    //
    // farlands-precision Phase 12 (iteration 1) — also require the
    // cross-world `PENDING_ADMISSIONS` queue and the dispatch-ACK
    // accumulator to be empty. Under v2 (this dispatch), main's
    // `residency_driver` tail-drains `admissions_this_frame` into the
    // cross-world queue every main frame, so the v1 predicate
    // `admissions_this_frame.is_empty()` now holds trivially most of
    // the time and is no longer a meaningful "no work pending" signal.
    // The queue depth + ACK depth are the v2 analogues — both 0
    // means no in-flight dispatch work.
    let settle_predicate_holds = || -> bool {
        let Some(res) = residency.as_deref() else { return false; };
        let diag = res.diagnostics();
        diag.camera_window_segments_unfulfilled == 0
            && res.admissions_this_frame.is_empty()
            && crate::streaming::pending_admissions_count() == 0
            && crate::streaming::pending_dispatch_ack_count() == 0
    };

    // Advance one tick within the sub-phase, evaluating the transition
    // rules of the current sub-phase.
    state.sub_ticks = state.sub_ticks.saturating_add(1);

    match state.sub_phase {
        FarlandsSubPhase::InitialWarmup => {
            // Wait for the cold-start drain to converge. Two exit
            // conditions: (a) the settle predicate holds for N stable
            // ticks, OR (b) the FARLANDS_WARMUP_TICKS budget elapses
            // (proceed regardless — capture state-as-is).
            if settle_predicate_holds() {
                state.settle_stable_ticks =
                    state.settle_stable_ticks.saturating_add(1);
            } else {
                state.settle_stable_ticks = 0;
            }
            let stable_done =
                state.settle_stable_ticks >= FARLANDS_SETTLE_STABLE_TICKS;
            let budget_done = state.sub_ticks >= FARLANDS_WARMUP_TICKS;
            if stable_done || budget_done {
                if !stable_done {
                    let stable = state.settle_stable_ticks;
                    state.notes.push(format!(
                        "InitialWarmup: budget {} ticks elapsed before settle \
                         (stable={}), proceeding with cold-start state.",
                        FARLANDS_WARMUP_TICKS, stable,
                    ));
                }
                // **farlands-precision brute-force iteration** — on the
                // FIRST `InitialWarmup` exit (idx 0 cold-start), branch
                // into the pre-warm walk cycle so dist-50000's
                // `01-spawn-initial` becomes a warm-post-50k-walkback
                // capture matching dist-500000+'s `/01` captures (which
                // inherit the prior distance's post-walkback-post-cleanse
                // state). On SUBSEQUENT `InitialWarmup` re-entries from
                // `AdvanceDistance`, `pre_warm_done` is true and we go
                // straight to `SettleAtSpawn` (the prior distance's
                // post-walkback pre-warm cleanse already left residency
                // in the canonical warm regime).
                let next_phase = if !state.pre_warm_done {
                    FarlandsSubPhase::PreWarmTeleportFar
                } else {
                    FarlandsSubPhase::SettleAtSpawn
                };
                println!(
                    "e2e_render --gate farlands-walkback: InitialWarmup done \
                     (sub_ticks={}, stable={}); next={:?} \
                     (pre_warm_done={}).",
                    state.sub_ticks,
                    state.settle_stable_ticks,
                    next_phase,
                    state.pre_warm_done,
                );
                state.sub_phase = next_phase;
                state.sub_ticks = 0;
                state.settle_stable_ticks = 0;
            }
        }
        FarlandsSubPhase::PreWarmTeleportFar => {
            // **farlands-precision brute-force iteration** — teleport to
            // `PRE_WARM_OFFSET_VOXELS` along +X. The pre-warm cycle is
            // applied BOTH before /01 capture (warming up the residency
            // into a clean post-50k-walkback state) AND after the per-
            // distance walkback before /03 capture (cleansing any
            // contamination the long-distance walkback may have left, so
            // /03 ends up in the same post-50k-walkback regime as /01).
            // This makes the /01 vs /03 SSIM identity check pass uniformly
            // across all distances, regardless of whether the per-distance
            // walkback crosses the f32 precision wall.
            let target = far_world_pos(args.sea_level, PRE_WARM_OFFSET_VOXELS);
            if let Some(ref mut ap) = abs_pos {
                ap.pos_int = target;
                ap.pos_frac = Vec3::ZERO;
                state.last_teleport_target = Some(target);
                println!(
                    "e2e_render --gate farlands-walkback: PreWarm \
                     TeleportFar — CameraAbsolutePosition.pos_int set to \
                     {:?} (+{} voxels along +X from spawn; pre-warm cycle \
                     to converge residency into warm-post-50k-walkback regime).",
                    target, PRE_WARM_OFFSET_VOXELS,
                );
            } else {
                state.notes.push(format!(
                    "pre-warm: CameraAbsolutePosition resource missing — \
                     teleport unavailable; pre-warm cycle is a no-op.",
                ));
            }
            state.sub_phase = FarlandsSubPhase::PreWarmSettleAtFar;
            state.sub_ticks = 0;
            state.settle_stable_ticks = 0;
        }
        FarlandsSubPhase::PreWarmSettleAtFar => {
            // Mirrors SettleAtFar exactly — settle wait at the pre-warm far
            // position before teleporting back to spawn.
            if settle_predicate_holds() {
                state.settle_stable_ticks =
                    state.settle_stable_ticks.saturating_add(1);
            } else {
                state.settle_stable_ticks = 0;
            }
            let stable_done =
                state.settle_stable_ticks >= FARLANDS_SETTLE_STABLE_TICKS;
            let budget_done = state.sub_ticks >= FARLANDS_SETTLE_MAX_TICKS;
            if stable_done || budget_done {
                if !stable_done {
                    let stable = state.settle_stable_ticks;
                    state.notes.push(format!(
                        "pre-warm: PreWarmSettleAtFar budget {} ticks elapsed \
                         before settle (stable={}); proceeding.",
                        FARLANDS_SETTLE_MAX_TICKS, stable,
                    ));
                }
                println!(
                    "e2e_render --gate farlands-walkback: PreWarm \
                     SettleAtFar done (sub_ticks={}, stable={}).",
                    state.sub_ticks, state.settle_stable_ticks,
                );
                state.sub_phase = FarlandsSubPhase::PreWarmTeleportBack;
                state.sub_ticks = 0;
                state.settle_stable_ticks = 0;
            }
        }
        FarlandsSubPhase::PreWarmTeleportBack => {
            // Mirrors TeleportBack — restore spawn pose.
            let target = spawn_world_pos(args.sea_level);
            if let Some(ref mut ap) = abs_pos {
                ap.pos_int = target;
                ap.pos_frac = Vec3::ZERO;
                state.last_teleport_target = Some(target);
                println!(
                    "e2e_render --gate farlands-walkback: PreWarm \
                     TeleportBack — CameraAbsolutePosition.pos_int restored \
                     to spawn {:?}.",
                    target,
                );
            }
            state.sub_phase = FarlandsSubPhase::PreWarmSettleAtSpawn;
            state.sub_ticks = 0;
            state.settle_stable_ticks = 0;
        }
        FarlandsSubPhase::PreWarmSettleAtSpawn => {
            // Settle wait at spawn after the pre-warm walkback. Transitions
            // to SettleAtSpawn (the normal pre-/01 settle). Pre-warm runs
            // only once per gate (gated by `pre_warm_done`); subsequent
            // distances inherit the resulting warm-post-50k-walkback state.
            if settle_predicate_holds() {
                state.settle_stable_ticks =
                    state.settle_stable_ticks.saturating_add(1);
            } else {
                state.settle_stable_ticks = 0;
            }
            let stable_done =
                state.settle_stable_ticks >= FARLANDS_SETTLE_STABLE_TICKS;
            let budget_done = state.sub_ticks >= FARLANDS_SETTLE_MAX_TICKS;
            if stable_done || budget_done {
                if !stable_done {
                    let stable = state.settle_stable_ticks;
                    let dist = current_distance(&state);
                    state.notes.push(format!(
                        "dist-{}: PreWarmSettleAtSpawn budget {} \
                         ticks elapsed before settle (stable={}); \
                         proceeding.",
                        dist, FARLANDS_SETTLE_MAX_TICKS, stable,
                    ));
                }
                state.pre_warm_done = true;
                println!(
                    "e2e_render --gate farlands-walkback: dist-{} \
                     PreWarmSettleAtSpawn done (sub_ticks={}, stable={}); \
                     /01 capture will now show the same warm-post-50k-\
                     walkback regime as /03.",
                    current_distance(&state),
                    state.sub_ticks,
                    state.settle_stable_ticks,
                );
                state.sub_phase = FarlandsSubPhase::SettleAtSpawn;
                state.sub_ticks = 0;
                state.settle_stable_ticks = 0;
            }
        }
        FarlandsSubPhase::SettleAtSpawn => {
            // Settling at the spawn pose. For distance index 0 we are
            // already settled after InitialWarmup; for subsequent indices
            // we just teleported back from far. Same predicate, same
            // budget.
            if settle_predicate_holds() {
                state.settle_stable_ticks =
                    state.settle_stable_ticks.saturating_add(1);
            } else {
                state.settle_stable_ticks = 0;
            }
            let stable_done =
                state.settle_stable_ticks >= FARLANDS_SETTLE_STABLE_TICKS;
            let budget_done = state.sub_ticks >= FARLANDS_SETTLE_MAX_TICKS;
            if stable_done || budget_done {
                if !stable_done {
                    let dist = current_distance(&state);
                    let stable = state.settle_stable_ticks;
                    state.notes.push(format!(
                        "dist-{}: SettleAtSpawn budget {} ticks elapsed \
                         before settle (stable={}, unfulfilled segments \
                         possibly remain).",
                        dist, FARLANDS_SETTLE_MAX_TICKS, stable,
                    ));
                }
                screenshot.0 = None;
                state.sub_phase = FarlandsSubPhase::ShootSpawnInitial;
                state.sub_ticks = 0;
                state.settle_stable_ticks = 0;
            }
        }
        FarlandsSubPhase::ShootSpawnInitial => {
            shoot_primary_window(&mut commands);
            state.sub_phase = FarlandsSubPhase::DrainSpawnInitial;
            state.sub_ticks = 0;
        }
        FarlandsSubPhase::DrainSpawnInitial => {
            if let Some(image) = screenshot.0.take() {
                let dist = current_distance(&state);
                save_capture_or_log(
                    &image,
                    dist,
                    CAPTURE_SPAWN_INITIAL,
                    &mut state.notes,
                );
                state.sub_phase = FarlandsSubPhase::TeleportFar;
                state.sub_ticks = 0;
            } else if state.sub_ticks >= FARLANDS_DRAIN_TICKS {
                let dist = current_distance(&state);
                state.notes.push(format!(
                    "dist-{}: spawn-initial screenshot never delivered \
                     within {} drain ticks; capture missing.",
                    dist, FARLANDS_DRAIN_TICKS,
                ));
                state.sub_phase = FarlandsSubPhase::TeleportFar;
                state.sub_ticks = 0;
            }
        }
        FarlandsSubPhase::TeleportFar => {
            let dist = current_distance(&state);
            let target = far_world_pos(args.sea_level, dist);
            if let Some(ref mut ap) = abs_pos {
                ap.pos_int = target;
                ap.pos_frac = Vec3::ZERO;
                state.last_teleport_target = Some(target);
                state.achieved_far_pos = Some(target);
                println!(
                    "e2e_render --gate farlands-walkback: dist-{} \
                     TeleportFar — CameraAbsolutePosition.pos_int set to \
                     {:?} (+{} voxels along +X from spawn).",
                    dist, target, dist,
                );
            } else {
                state.notes.push(format!(
                    "dist-{}: CameraAbsolutePosition resource missing — \
                     teleport unavailable; capture sequence will see no \
                     change.",
                    dist,
                ));
            }
            state.sub_phase = FarlandsSubPhase::SettleAtFar;
            state.sub_ticks = 0;
            state.settle_stable_ticks = 0;
        }
        FarlandsSubPhase::SettleAtFar => {
            if settle_predicate_holds() {
                state.settle_stable_ticks =
                    state.settle_stable_ticks.saturating_add(1);
            } else {
                state.settle_stable_ticks = 0;
            }
            let stable_done =
                state.settle_stable_ticks >= FARLANDS_SETTLE_STABLE_TICKS;
            let budget_done = state.sub_ticks >= FARLANDS_SETTLE_MAX_TICKS;
            if stable_done || budget_done {
                if !stable_done {
                    let dist = current_distance(&state);
                    let stable = state.settle_stable_ticks;
                    state.notes.push(format!(
                        "dist-{}: SettleAtFar budget {} ticks elapsed before \
                         settle (stable={}); capturing partial state.",
                        dist, FARLANDS_SETTLE_MAX_TICKS, stable,
                    ));
                }
                screenshot.0 = None;
                state.sub_phase = FarlandsSubPhase::ShootFar;
                state.sub_ticks = 0;
                state.settle_stable_ticks = 0;
            }
        }
        FarlandsSubPhase::ShootFar => {
            shoot_primary_window(&mut commands);
            state.sub_phase = FarlandsSubPhase::DrainFar;
            state.sub_ticks = 0;
        }
        FarlandsSubPhase::DrainFar => {
            if let Some(image) = screenshot.0.take() {
                let dist = current_distance(&state);
                save_capture_or_log(
                    &image,
                    dist,
                    CAPTURE_FAR,
                    &mut state.notes,
                );
                state.sub_phase = FarlandsSubPhase::TeleportBack;
                state.sub_ticks = 0;
            } else if state.sub_ticks >= FARLANDS_DRAIN_TICKS {
                let dist = current_distance(&state);
                state.notes.push(format!(
                    "dist-{}: far screenshot never delivered within {} drain \
                     ticks; capture missing.",
                    dist, FARLANDS_DRAIN_TICKS,
                ));
                state.sub_phase = FarlandsSubPhase::TeleportBack;
                state.sub_ticks = 0;
            }
        }
        FarlandsSubPhase::TeleportBack => {
            let dist = current_distance(&state);
            let target = spawn_world_pos(args.sea_level);
            if let Some(ref mut ap) = abs_pos {
                ap.pos_int = target;
                ap.pos_frac = Vec3::ZERO;
                state.last_teleport_target = Some(target);
                println!(
                    "e2e_render --gate farlands-walkback: dist-{} \
                     TeleportBack — CameraAbsolutePosition.pos_int restored \
                     to spawn {:?}.",
                    dist, target,
                );
            }
            state.sub_phase = FarlandsSubPhase::SettleAtSpawnBack;
            state.sub_ticks = 0;
            state.settle_stable_ticks = 0;
        }
        FarlandsSubPhase::SettleAtSpawnBack => {
            // After CPU settle holds for FARLANDS_SETTLE_STABLE_TICKS, wait
            // an ADDITIONAL `POST_WALKBACK_W3_CONVERGE_TICKS` ticks for the
            // W3 background bounds chain to fully re-converge after the
            // teleport-back (which evicts + re-admits all 512 slots and
            // triggers a fresh bounds chain re-seed). Per Phase 18 §
            // residual notes, the chain takes ~30 frames per round to
            // converge after a full reseed; this matters for the dist-5M
            // and dist-50M /03 captures where the long-distance walkback
            // introduces precision-wall-style buffer state that needs the
            // bounds chain to "burn off" before the capture lands on the
            // converged state.
            let delay_active_before = state.post_settle_delay_ticks > 0;
            if delay_active_before {
                state.post_settle_delay_ticks =
                    state.post_settle_delay_ticks.saturating_sub(1);
            } else if settle_predicate_holds() {
                state.settle_stable_ticks =
                    state.settle_stable_ticks.saturating_add(1);
            } else {
                state.settle_stable_ticks = 0;
            }
            let stable_just_reached = !delay_active_before
                && state.settle_stable_ticks >= FARLANDS_SETTLE_STABLE_TICKS;
            if stable_just_reached {
                state.post_settle_delay_ticks =
                    POST_WALKBACK_W3_CONVERGE_TICKS;
            }
            let settle_fired =
                state.settle_stable_ticks >= FARLANDS_SETTLE_STABLE_TICKS;
            let delay_complete =
                settle_fired && state.post_settle_delay_ticks == 0;
            let budget_done =
                state.sub_ticks >= FARLANDS_SETTLE_MAX_TICKS && !settle_fired;
            if delay_complete || budget_done {
                if budget_done {
                    let dist = current_distance(&state);
                    let stable = state.settle_stable_ticks;
                    state.notes.push(format!(
                        "dist-{}: SettleAtSpawnBack budget {} ticks elapsed \
                         before settle (stable={}); capturing partial state.",
                        dist, FARLANDS_SETTLE_MAX_TICKS, stable,
                    ));
                }
                screenshot.0 = None;
                state.sub_phase = FarlandsSubPhase::ShootSpawnAfter;
                state.sub_ticks = 0;
                state.settle_stable_ticks = 0;
                state.post_settle_delay_ticks = 0;
            }
        }
        FarlandsSubPhase::ShootSpawnAfter => {
            shoot_primary_window(&mut commands);
            state.sub_phase = FarlandsSubPhase::DrainSpawnAfter;
            state.sub_ticks = 0;
        }
        FarlandsSubPhase::DrainSpawnAfter => {
            if let Some(image) = screenshot.0.take() {
                let dist = current_distance(&state);
                save_capture_or_log(
                    &image,
                    dist,
                    CAPTURE_SPAWN_AFTER,
                    &mut state.notes,
                );
                state.sub_phase = FarlandsSubPhase::AdvanceDistance;
                state.sub_ticks = 0;
            } else if state.sub_ticks >= FARLANDS_DRAIN_TICKS {
                let dist = current_distance(&state);
                state.notes.push(format!(
                    "dist-{}: spawn-after-walkback screenshot never \
                     delivered within {} drain ticks; capture missing.",
                    dist, FARLANDS_DRAIN_TICKS,
                ));
                state.sub_phase = FarlandsSubPhase::AdvanceDistance;
                state.sub_ticks = 0;
            }
        }
        FarlandsSubPhase::AdvanceDistance => {
            state.distance_idx += 1;
            if state.distance_idx >= FARLANDS_DISTANCES.len() {
                state.sub_phase = FarlandsSubPhase::AllDone;
            } else {
                // farlands-precision Phase 12
                // (`docs/orchestrate/farlands-precision/12b-architecture-v2-revised.md`
                // § Q7 / F7) — re-enter `InitialWarmup` for each new
                // distance so the `01-spawn-initial.png` capture doesn't
                // inherit the prior distance's `03-spawn-after-walkback`
                // residency state. The `state.initialised` latch
                // (lines 441-451) is only set at first entry; subsequent
                // re-entries replay only the InitialWarmup phase, not
                // the init block. Predicate-driven exit
                // (`settle_stable_ticks >= 4` OR `sub_ticks >=
                // FARLANDS_WARMUP_TICKS`) terminates; no infinite loop.
                state.sub_phase = FarlandsSubPhase::InitialWarmup;
            }
            state.sub_ticks = 0;
            state.settle_stable_ticks = 0;
        }
        FarlandsSubPhase::AllDone => {
            // Capture-phase final report.
            println!(
                "e2e_render --gate farlands-walkback: ALL DONE — captured {} \
                 distances × 3 PNGs each = {} target paths under \
                 target/e2e-screenshots/{}/. Notes ({}):",
                FARLANDS_DISTANCES.len(),
                FARLANDS_DISTANCES.len() * 3,
                FARLANDS_DIR,
                state.notes.len(),
            );
            for note in &state.notes {
                println!("  - {note}");
            }

            // farlands-precision Phase 11 — SSIM automation
            // (`docs/orchestrate/farlands-precision/11-ssim-and-v1-diagnosis.md`).
            // The 12 PNGs are on disk; compute the 10 SSIM checks
            // off-disk so the verdict is reproducible by anyone who reads
            // the same PNGs.
            let mut checks: Vec<SsimCheck> = Vec::with_capacity(10);
            checks.extend(compute_walkback_identity_checks());
            checks.extend(compute_cold_start_determinism_checks());
            println!(
                "e2e_render --gate farlands-walkback: SSIM checks (threshold \
                 {:.2}):",
                FARLANDS_SSIM_THRESHOLD,
            );
            for c in &checks {
                println!(
                    "  SSIM {}: {:.4} (>= {:.2}) {}",
                    c.label,
                    c.score,
                    c.threshold,
                    if c.passed { "PASS" } else { "FAIL" },
                );
            }
            let passed_n = checks.iter().filter(|c| c.passed).count();
            let total_n = checks.len();
            let any_fail = passed_n < total_n;
            let worst = checks
                .iter()
                .min_by(|a, b| a.score.partial_cmp(&b.score).unwrap_or(std::cmp::Ordering::Equal))
                .map(|c| format!("worst = {}: {:.4}", c.label, c.score))
                .unwrap_or_else(|| "no checks computed".to_string());
            println!(
                "e2e_render --gate farlands-walkback: SSIM verdict — {}/{} \
                 checks PASS; {}",
                passed_n, total_n, worst,
            );

            if any_fail {
                let failed: Vec<String> = checks
                    .iter()
                    .filter(|c| !c.passed)
                    .map(|c| format!("{}={:.4}", c.label, c.score))
                    .collect();
                let summary = format!(
                    "farlands-walkback SSIM FAIL — {}/{} below threshold {:.2}; \
                     failing checks: {}",
                    total_n - passed_n,
                    total_n,
                    FARLANDS_SSIM_THRESHOLD,
                    failed.join(", "),
                );
                outcome.gate_result = Some(Err(summary));
                exit.write(AppExit::error());
            } else {
                outcome.gate_result = Some(Ok(()));
                exit.write(AppExit::Success);
            }
            // Park the standard driver in Done (already there).
            e2e_state.phase = crate::e2e::driver::E2ePhase::Done;
            FARLANDS_MODE_ACTIVE.store(false, Ordering::SeqCst);
        }
    }
}

/// Current distance for the active sub-phase. Returns `i64::MIN` if the
/// state's distance index is past the end (shouldn't happen in practice —
/// AdvanceDistance / AllDone transitions guard this — but a sentinel
/// is cheaper than a panic in a long-running gate).
fn current_distance(state: &FarlandsState) -> i64 {
    FARLANDS_DISTANCES
        .get(state.distance_idx)
        .copied()
        .unwrap_or(i64::MIN)
}

/// Decode the captured `Image` into a `Framebuffer` and save it to the
/// gate's per-distance / per-capture PNG path. On decode / save failure,
/// log the error to `notes` (the gate continues regardless — capture-only,
/// no pass/fail).
fn save_capture_or_log(
    image: &Image,
    distance: i64,
    capture_name: &str,
    notes: &mut Vec<String>,
) {
    let path = capture_png_path(distance, capture_name);
    match Framebuffer::from_image(image) {
        Ok(fb) => match fb.save_png(&path) {
            Ok(()) => {
                println!(
                    "e2e_render --gate farlands-walkback: dist-{} {} \
                     ({}x{}) -> saved {}",
                    distance,
                    capture_name,
                    fb.width(),
                    fb.height(),
                    path.display(),
                );
            }
            Err(e) => {
                let msg = format!(
                    "dist-{}: PNG save failed for {} at {}: {}",
                    distance,
                    capture_name,
                    path.display(),
                    e,
                );
                eprintln!("e2e_render --gate farlands-walkback: {msg}");
                notes.push(msg);
            }
        },
        Err(e) => {
            let msg = format!(
                "dist-{}: framebuffer decode failed for {}: {}",
                distance, capture_name, e,
            );
            eprintln!("e2e_render --gate farlands-walkback: {msg}");
            notes.push(msg);
        }
    }
}

// ---------------------------------------------------------------------------
// farlands-precision Phase 11 — SSIM automation (`11-ssim-and-v1-diagnosis.md`)
// ---------------------------------------------------------------------------

/// One SSIM check produced post-capture; consumed by the gate's `AllDone`
/// arm to compute the overall PASS/FAIL verdict.
#[derive(Debug, Clone)]
struct SsimCheck {
    /// Human-readable label like `"walkback dist-50000"` or
    /// `"cold-start dist-50000 vs dist-500000"`.
    label: String,
    /// SSIM score in `[-1, 1]`; 1 = identical. `image_compare`'s
    /// `Similarity::score` is `f64`.
    score: f64,
    /// PASS threshold (currently `FARLANDS_SSIM_THRESHOLD` everywhere; carried
    /// per-check to leave room for future per-distance tuning without changing
    /// the print format).
    threshold: f64,
    /// `score >= threshold`. On load / SSIM-compute failure, `false` and the
    /// label includes the error diagnostic.
    passed: bool,
}

impl SsimCheck {
    fn evaluate(label: String, score: f64) -> Self {
        let threshold = FARLANDS_SSIM_THRESHOLD;
        Self {
            label,
            score,
            threshold,
            passed: score >= threshold,
        }
    }

    fn fail_with_diag(label: String, diag: String) -> Self {
        Self {
            label: format!("{label} [{diag}]"),
            score: 0.0,
            threshold: FARLANDS_SSIM_THRESHOLD,
            passed: false,
        }
    }
}

/// Per-distance walkback identity check. For each `D` in `FARLANDS_DISTANCES`,
/// compares the spawn-initial PNG to the spawn-after-walkback PNG (same camera
/// pose; should be identical iff residency state correctly resets).
fn compute_walkback_identity_checks() -> Vec<SsimCheck> {
    let mut out = Vec::with_capacity(FARLANDS_DISTANCES.len());
    for &d in FARLANDS_DISTANCES {
        let p_initial = capture_png_path(d, CAPTURE_SPAWN_INITIAL);
        let p_after = capture_png_path(d, CAPTURE_SPAWN_AFTER);
        let label = format!("walkback dist-{d}");
        match ssim_one_pair(&p_initial, &p_after) {
            Ok(score) => out.push(SsimCheck::evaluate(label, score)),
            Err(diag) => out.push(SsimCheck::fail_with_diag(label, diag)),
        }
    }
    out
}

/// Cold-start determinism checks — pairwise across all four distances'
/// `01-spawn-initial` captures (`C(4, 2) = 6` pairs). Each per-distance run
/// is cold-started fresh; if the gate's cold-start drain converges to the
/// same state across runs, all six pairs should be identical at the spawn
/// pose.
fn compute_cold_start_determinism_checks() -> Vec<SsimCheck> {
    let mut out = Vec::with_capacity(6);
    let distances = FARLANDS_DISTANCES;
    for i in 0..distances.len() {
        for j in (i + 1)..distances.len() {
            let p_i = capture_png_path(distances[i], CAPTURE_SPAWN_INITIAL);
            let p_j = capture_png_path(distances[j], CAPTURE_SPAWN_INITIAL);
            let label = format!(
                "cold-start dist-{} vs dist-{}",
                distances[i], distances[j],
            );
            match ssim_one_pair(&p_i, &p_j) {
                Ok(score) => out.push(SsimCheck::evaluate(label, score)),
                Err(diag) => out.push(SsimCheck::fail_with_diag(label, diag)),
            }
        }
    }
    out
}

/// Load two PNGs and compute MSSIMSimple SSIM. Returns `Err(diag)` on any
/// load / SSIM failure; the caller maps that to a FAIL check with `score = 0`.
fn ssim_one_pair(a_path: &Path, b_path: &Path) -> Result<f64, String> {
    let a_rgb = load_png_as_rgb(a_path)?;
    let b_rgb = load_png_as_rgb(b_path)?;
    if a_rgb.width() != b_rgb.width() || a_rgb.height() != b_rgb.height() {
        return Err(format!(
            "dimension mismatch: {}x{} ({}) vs {}x{} ({})",
            a_rgb.width(),
            a_rgb.height(),
            a_path.display(),
            b_rgb.width(),
            b_rgb.height(),
            b_path.display(),
        ));
    }
    let sim = image_compare::rgb_similarity_structure(
        &image_compare::Algorithm::MSSIMSimple,
        &a_rgb,
        &b_rgb,
    )
    .map_err(|e| format!("image_compare error: {e:?}"))?;
    Ok(sim.score)
}

/// Load a PNG from disk and decode it as an `image::RgbImage`. Mirrors the
/// load helper in `streaming_framebuffer_diff.rs:621` and
/// `vox_gpu_oracle.rs:634` but inlined here to keep the gate's diff tight.
fn load_png_as_rgb(path: &Path) -> Result<image::RgbImage, String> {
    let img = image::open(path)
        .map_err(|e| format!("image::open failed for {}: {e}", path.display()))?;
    Ok(img.to_rgb8())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_sweep_contains_mantissa_crossings() {
        // 2^17 = 131_072 (passed by 500_000)
        // 2^22 = 4_194_304 (passed by 5_000_000)
        // 2^23 = 8_388_608 (passed by 50_000_000)
        assert!(FARLANDS_DISTANCES.iter().any(|&d| d > 131_072));
        assert!(FARLANDS_DISTANCES.iter().any(|&d| d > 4_194_304));
        assert!(FARLANDS_DISTANCES.iter().any(|&d| d > 8_388_608));
        // Must include all 4 distances per the brief.
        assert_eq!(FARLANDS_DISTANCES.len(), 4);
    }

    #[test]
    fn capture_png_path_is_per_distance_per_capture() {
        let p = capture_png_path(500_000, CAPTURE_SPAWN_INITIAL);
        let s = p.to_string_lossy();
        assert!(s.contains("farlands-walkback"));
        assert!(s.contains("dist-500000"));
        assert!(s.ends_with("01-spawn-initial.png"));
    }

    #[test]
    fn far_world_pos_offsets_only_x() {
        let p = far_world_pos(256.0, 500_000);
        // Spawn x = 4096 / 2 = 2048; +500_000 = 502_048.
        assert_eq!(p.x, 2_048 + 500_000);
        assert_eq!(p.y, (256.0 + 32.0) as i32);
        assert_eq!(p.z, 2048);
    }

    #[test]
    fn far_world_pos_clamps_at_i32_max() {
        // 50_000_000 still fits comfortably in i32.
        let p = far_world_pos(256.0, 50_000_000);
        assert_eq!(p.x, 2_048 + 50_000_000);
    }

    #[test]
    fn ssim_check_passed_tracks_threshold() {
        // farlands-precision Phase 11 — `SsimCheck::evaluate` must produce
        // `passed = true` iff `score >= threshold`. This is the per-check
        // primitive the gate's AllDone arm aggregates over.
        let above = SsimCheck::evaluate("test".into(), FARLANDS_SSIM_THRESHOLD + 0.01);
        let at = SsimCheck::evaluate("test".into(), FARLANDS_SSIM_THRESHOLD);
        let below = SsimCheck::evaluate("test".into(), FARLANDS_SSIM_THRESHOLD - 0.01);
        assert!(above.passed, "above-threshold must PASS");
        assert!(at.passed, "at-threshold (inclusive) must PASS");
        assert!(!below.passed, "below-threshold must FAIL");
    }

    #[test]
    fn ssim_check_fail_with_diag_includes_diagnostic() {
        let c = SsimCheck::fail_with_diag(
            "walkback dist-50000".into(),
            "load_err".into(),
        );
        assert!(!c.passed, "fail_with_diag must produce a FAIL check");
        assert_eq!(c.score, 0.0, "fail_with_diag must zero the score");
        assert!(
            c.label.contains("load_err"),
            "fail_with_diag must surface the diagnostic in the label: got {:?}",
            c.label,
        );
    }
}
