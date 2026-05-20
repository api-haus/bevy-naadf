//! `--gate streaming-edit` e2e gate.
//!
//! streaming-edit-w2
//! (`docs/orchestrate/streaming-edit-w2/03-design.md` § 6) — content-decode
//! gate that catches the W2 streaming-edit-path regression by reading back
//! the post-brush GPU `blocks` + `voxels` buffers and asserting the bytes
//! at the brush's spatial address match the brush's intent.
//!
//! ## Why content-decode, not framebuffer pixel-diff
//!
//! The W2 regression's signature is "edits write to one address, the
//! renderer reads from another address" — the GPU bytes are still written
//! somewhere, just at the WRONG spatial offset. A framebuffer-diff gate
//! could be defeated by happy accident if the cursor-derived offset under
//! a particular slot binding aliases visible content. Content-decode
//! reads the bytes at the renderer-truth spatial offset and compares to
//! the brush's intent directly — analytical, deterministic, no SSIM noise.
//!
//! ## Wiring
//!
//! 1. `apply_streaming_edit_defaults` overlays on top of
//!    `apply_streaming_window_defaults` (inherits the streaming preset
//!    install + residency + camera pin) and flips `streaming_edit_mode`.
//! 2. After `OASIS_WARMUP_FRAMES = 200` ticks the driver enters
//!    `OasisShootBefore` / `OasisDrainBefore`; this gate's
//!    [`request_pre_brush_snapshot`] piggy-backs on those phases to fire
//!    a render-world readback of the pre-edit `blocks` + `voxels`
//!    buffers.
//! 3. The driver's `OasisApplyEdit` phase normally fires the streaming-
//!    window's `promote_camera_to_walk`; this gate's
//!    [`apply_brush_and_request_post_snapshot`] additionally invokes
//!    [`crate::editor::tools::sphere_brush`] at the world centre voxel
//!    with `is_erase = false` + `STREAMING_EDIT_BRUSH_TYPE = 1`. The
//!    brush spatial coord lies inside the camera-spawn segment
//!    `(8, 1, 8)` (which is resident throughout the gate because the
//!    streaming preset's window covers the entire world per
//!    `WORLD_SIZE_IN_SEGMENTS = (16, 2, 16)`).
//! 4. After the driver's post-edit wait the gate's Update system fires
//!    a post-brush blocks/voxels/chunks/indirection readback.
//! 5. The driver's `OasisAssert` phase ends the App; the post-App
//!    [`assert_streaming_edit`] (invoked from `bin/e2e_render.rs`)
//!    decodes the brush coord's spatial address from the captured
//!    indirection table and asserts the post-brush block state changed
//!    from pre-brush state.
//!
//! The gate is **deterministic and analytical** — no SSIM, no pixel-diff
//! threshold. Diagnostic PNG captures are saved to
//! `target/e2e-screenshots/streaming-edit-w2/` for the user-verification
//! step (the user looks at them to confirm "the brush coord is in the
//! camera frame; the streaming preset is rendering"), but they are NOT
//! the load-bearing assertion.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::Mutex;

use bevy::prelude::*;
use bevy::render::render_resource::{
    BufferDescriptor, BufferUsages, CommandEncoderDescriptor, MapMode, PollType,
};
use bevy::render::renderer::{RenderDevice, RenderQueue};

use crate::e2e::framebuffer::Framebuffer;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Cold-start drain — mirrors `streaming_cold_start::STREAMING_COLD_START_WARMUP_FRAMES`
/// (200 frames). 128 frames is the minimum for full-window admission at
/// `max_segments_per_frame = 4`; 200 gives ~50% margin for the Frame-0
/// `WorldGpu` race + WGSL pipeline compile.
pub const STREAMING_EDIT_WARMUP_FRAMES: u32 = 200;

/// Sphere brush radius in voxels. Design § 10.6: radius 6 ensures at
/// least one MIXED block (sphere boundary intersects a 4³ block) so the
/// edit path exercises the load-bearing voxel-pointer + block-pointer
/// emission, not just the all-uniform optimisation.
pub const STREAMING_EDIT_BRUSH_RADIUS: f32 = 6.0;

/// Brush voxel type. Design § 10.6: first non-empty palette entry so
/// `pre_block_state = UNIFORM_EMPTY (0) → post_block_state = CHILD (2) or
/// UNIFORM_FULL (1)`. A place brush at a coord above sea-level (the
/// streaming preset's `sea_level + 32` camera spawn) forces a state
/// transition; an erase brush at the same coord would be a no-op.
pub const STREAMING_EDIT_BRUSH_TYPE: u16 = 1;

/// PNG output directory under the workspace.
pub const STREAMING_EDIT_SCREENSHOT_DIR: &str = "target/e2e-screenshots/streaming-edit-w2";

/// Filename for the pre-brush framebuffer capture.
pub const STREAMING_EDIT_BEFORE_PNG: &str = "streaming_edit_before.png";

/// Filename for the post-brush framebuffer capture.
pub const STREAMING_EDIT_AFTER_PNG: &str = "streaming_edit_after.png";

// ---------------------------------------------------------------------------
// Round 3 pre-warm constants (user-verification round 2 → round 3 redirect)
// ---------------------------------------------------------------------------
//
// User feedback after round 2: "both captures show a corrupt chunk in the
// same area". The corruption is the dist-50000 cold-start regime that
// `farlands-walkback`'s pre-warm cycle is known to mask
// (`docs/orchestrate/farlands-precision/21-brute-force-summary.md`). The
// user's directive: "move camera like 50 000 units forward before
// screenshotting anything in this test and doing edits".
//
// Mechanism — mirror `farlands_walkback::PRE_WARM_OFFSET_VOXELS = 50_000`
// but as a one-shot teleport-and-stay (no walk-back to spawn). The brush
// coord is re-derived to be in the post-pre-warm residency window so the
// content-decode assertion still measures the W2 regression.

/// `+X` voxel offset for the pre-warm teleport. Mirrors
/// `farlands_walkback::PRE_WARM_OFFSET_VOXELS`. ~195 segments forward
/// from spawn; well outside the post-spawn cold-start corruption regime
/// the user observed in round 2; far below the f32 precision wall
/// (2^23 ≈ 8.4M voxels) so the pre-warm itself doesn't introduce
/// farlands artefacts.
pub const STREAMING_EDIT_PRE_WARM_OFFSET_VOXELS: i64 = 50_000;

/// Consecutive ticks where the post-pre-warm settle predicate
/// (residency `unfulfilled == 0` AND `admissions_this_frame` empty AND no
/// pending admissions / dispatch ACKs) must hold before the pre-warm
/// finishes. Mirrors `farlands_walkback::FARLANDS_SETTLE_STABLE_TICKS = 4`.
pub const STREAMING_EDIT_PRE_WARM_STABLE_TICKS: u32 = 4;

/// Maximum ticks to wait for the pre-warm cycle (cold-start drain + walk
/// drain + teleport + settle). 1800 ticks ≈ 30 s at 60 fps; matches
/// `farlands_walkback::FARLANDS_SETTLE_MAX_TICKS`. If exceeded the gate
/// proceeds anyway with whatever residency state we have (the post-App
/// content-decode assertion FAILs explicitly on EMPTY_SLOT so we'll get a
/// clear "cold-start drain insufficient" diagnostic).
pub const STREAMING_EDIT_PRE_WARM_MAX_TICKS: u32 = 1800;

// ---------------------------------------------------------------------------
// Snapshot latches — the six static slots the gate writes from the render
// world and the post-App assertion reads.
// ---------------------------------------------------------------------------

/// Pre-brush snapshot request latch. Set by
/// [`request_pre_brush_snapshot`] when the driver enters
/// `OasisDrainBefore`; cleared by [`render_world_blocks_voxels_readback`]
/// once the snapshot fires.
static PRE_SNAPSHOT_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Pre-brush snapshot done latch. Used to avoid re-snapshotting once the
/// first pre-edit readback completes (the pre-edit world state doesn't
/// change between OasisDrainBefore and OasisApplyEdit, so one capture is
/// sufficient).
static PRE_SNAPSHOT_DONE: AtomicBool = AtomicBool::new(false);

/// Post-brush snapshot request latch. Set by
/// [`apply_brush_and_request_post_snapshot`] when the driver enters
/// `OasisDrainAfter`; cleared by [`render_world_blocks_voxels_readback`]
/// once the snapshot fires.
static POST_SNAPSHOT_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Post-brush snapshot done latch.
static POST_SNAPSHOT_DONE: AtomicBool = AtomicBool::new(false);

/// Brush-applied latch. One-shot — set by
/// [`apply_brush_and_request_post_snapshot`] the first time it sees
/// `phase == OasisApplyEdit`.
static BRUSH_APPLIED: AtomicBool = AtomicBool::new(false);

/// PNG-saved latches — separate from snapshot latches because the
/// framebuffers may arrive a tick or two later than we'd hope.
static PRE_PNG_SAVED: AtomicBool = AtomicBool::new(false);
static POST_PNG_SAVED: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------
// Round 3 pre-warm latches
// ---------------------------------------------------------------------------

/// True once the streaming-window walk has been promoted (the pre-warm
/// driver fires `promote_camera_to_walk` once cold-start is complete).
/// Latches off the redundant promotion calls.
static PRE_WARM_WALK_PROMOTED: AtomicBool = AtomicBool::new(false);

/// True once the +50_000-voxel teleport has been written to
/// `CameraAbsolutePosition`. Latched off after the first successful write
/// so subsequent ticks don't keep re-writing.
static PRE_WARM_TELEPORTED: AtomicBool = AtomicBool::new(false);

/// Consecutive ticks the post-teleport settle predicate has held.
/// Cleared on any non-holding tick; pre-warm finishes when this reaches
/// `STREAMING_EDIT_PRE_WARM_STABLE_TICKS`.
static PRE_WARM_SETTLE_STABLE: AtomicU32 = AtomicU32::new(0);

/// Total ticks the pre-warm driver has run for. Used to enforce the
/// `STREAMING_EDIT_PRE_WARM_MAX_TICKS` budget.
static PRE_WARM_TICKS: AtomicU32 = AtomicU32::new(0);

/// True once the pre-warm cycle (cold-start drain → walk drain → teleport
/// → settle) is complete. The driver's `OasisWarmup` branch gates the
/// transition to `OasisShootBefore` on this latch when
/// `streaming_edit_mode = true`.
static PRE_WARM_DONE: AtomicBool = AtomicBool::new(false);

/// Captured residency origin X at the post-brush snapshot — read by
/// [`assert_streaming_edit`] to translate the brush's world segment to
/// the indirection table's local-segment frame. Stored as `AtomicI32`
/// (default `i32::MIN` = "never captured", treat as "origin not yet
/// settled" in the assertion).
static POST_WARM_ORIGIN_X: AtomicI32 = AtomicI32::new(i32::MIN);
static POST_WARM_ORIGIN_Y: AtomicI32 = AtomicI32::new(i32::MIN);
static POST_WARM_ORIGIN_Z: AtomicI32 = AtomicI32::new(i32::MIN);

/// Read accessor — `true` iff the pre-warm cycle has completed. Used by
/// the driver to gate the `OasisWarmup → OasisShootBefore` transition.
pub fn pre_warm_done() -> bool {
    PRE_WARM_DONE.load(Ordering::SeqCst)
}

/// Read the captured post-warm residency origin (or `None` if never
/// captured). Used by [`assert_streaming_edit`].
pub fn post_warm_origin() -> Option<IVec3> {
    let x = POST_WARM_ORIGIN_X.load(Ordering::SeqCst);
    let y = POST_WARM_ORIGIN_Y.load(Ordering::SeqCst);
    let z = POST_WARM_ORIGIN_Z.load(Ordering::SeqCst);
    if x == i32::MIN || y == i32::MIN || z == i32::MIN {
        None
    } else {
        Some(IVec3::new(x, y, z))
    }
}

/// Pre-brush blocks-buffer snapshot (`world_gpu.blocks`).
static PRE_BLOCKS_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);
/// Pre-brush voxels-buffer snapshot (`world_gpu.voxels`).
static PRE_VOXELS_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);

/// Post-brush blocks-buffer snapshot.
static POST_BLOCKS_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);
/// Post-brush voxels-buffer snapshot.
static POST_VOXELS_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);

/// Post-brush chunks-buffer snapshot (`world_gpu.chunks_buffer`) — the
/// chunks layer is the page-table lookup the spatial-address resolver
/// indexes after decoding `slot` via indirection.
static POST_CHUNKS_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);
/// Post-brush indirection-table snapshot
/// (`construction_gpu.window_indirection_buffer`). The post-App
/// assertion uses this to translate the brush's world segment to a slot.
static POST_INDIRECTION_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);

/// Reset every latch / snapshot — called by
/// [`apply_streaming_edit_defaults`] so a second invocation in the same
/// process gets a fresh slate. Mirror of
/// `streaming_aadf_parity::reset_parity_latches`.
pub fn reset_edit_snapshot_latches() {
    PRE_SNAPSHOT_REQUESTED.store(false, Ordering::SeqCst);
    PRE_SNAPSHOT_DONE.store(false, Ordering::SeqCst);
    POST_SNAPSHOT_REQUESTED.store(false, Ordering::SeqCst);
    POST_SNAPSHOT_DONE.store(false, Ordering::SeqCst);
    BRUSH_APPLIED.store(false, Ordering::SeqCst);
    PRE_PNG_SAVED.store(false, Ordering::SeqCst);
    POST_PNG_SAVED.store(false, Ordering::SeqCst);
    PRE_WARM_WALK_PROMOTED.store(false, Ordering::SeqCst);
    PRE_WARM_TELEPORTED.store(false, Ordering::SeqCst);
    PRE_WARM_SETTLE_STABLE.store(0, Ordering::SeqCst);
    PRE_WARM_TICKS.store(0, Ordering::SeqCst);
    PRE_WARM_DONE.store(false, Ordering::SeqCst);
    POST_WARM_ORIGIN_X.store(i32::MIN, Ordering::SeqCst);
    POST_WARM_ORIGIN_Y.store(i32::MIN, Ordering::SeqCst);
    POST_WARM_ORIGIN_Z.store(i32::MIN, Ordering::SeqCst);
    if let Ok(mut g) = PRE_BLOCKS_SNAPSHOT.lock() {
        *g = None;
    }
    if let Ok(mut g) = PRE_VOXELS_SNAPSHOT.lock() {
        *g = None;
    }
    if let Ok(mut g) = POST_BLOCKS_SNAPSHOT.lock() {
        *g = None;
    }
    if let Ok(mut g) = POST_VOXELS_SNAPSHOT.lock() {
        *g = None;
    }
    if let Ok(mut g) = POST_CHUNKS_SNAPSHOT.lock() {
        *g = None;
    }
    if let Ok(mut g) = POST_INDIRECTION_SNAPSHOT.lock() {
        *g = None;
    }
}

/// Read the pre-brush blocks snapshot (consumes — subsequent calls return
/// `None`). Used by [`assert_streaming_edit`].
pub fn take_pre_blocks_snapshot() -> Option<Vec<u32>> {
    PRE_BLOCKS_SNAPSHOT.lock().ok().and_then(|mut g| g.take())
}

/// Read the pre-brush voxels snapshot (consumes).
pub fn take_pre_voxels_snapshot() -> Option<Vec<u32>> {
    PRE_VOXELS_SNAPSHOT.lock().ok().and_then(|mut g| g.take())
}

/// Read the post-brush blocks snapshot (consumes).
pub fn take_post_blocks_snapshot() -> Option<Vec<u32>> {
    POST_BLOCKS_SNAPSHOT.lock().ok().and_then(|mut g| g.take())
}

/// Read the post-brush voxels snapshot (consumes).
pub fn take_post_voxels_snapshot() -> Option<Vec<u32>> {
    POST_VOXELS_SNAPSHOT.lock().ok().and_then(|mut g| g.take())
}

/// Read the post-brush chunks snapshot (consumes).
pub fn take_post_chunks_snapshot() -> Option<Vec<u32>> {
    POST_CHUNKS_SNAPSHOT.lock().ok().and_then(|mut g| g.take())
}

/// Read the post-brush indirection snapshot (consumes).
pub fn take_post_indirection_snapshot() -> Option<Vec<u32>> {
    POST_INDIRECTION_SNAPSHOT.lock().ok().and_then(|mut g| g.take())
}

// ---------------------------------------------------------------------------
// Defaults overlay
// ---------------------------------------------------------------------------

/// Apply the streaming-edit gate's defaults onto `args`. Layers on top of
/// `streaming_window`'s defaults (preset install, residency, camera pin),
/// then flips this gate's mode flag and resets the snapshot latches.
///
/// Mirror of `apply_streaming_aadf_parity_defaults` /
/// `apply_streaming_cold_start_defaults`.
pub fn apply_streaming_edit_defaults(args: &mut crate::AppArgs) {
    // Layer onto streaming-window's defaults (preset install + camera
    // pin). NB: this also sets `streaming_window_mode = true` AND
    // `oasis_edit_visual_mode = true` — that's the ROUTING into the
    // OasisXxx driver state machine. Round 2 of the gate-mechanism
    // redirect kept the camera at the spawn pose throughout; round 3
    // adds a +50_000-voxel pre-warm teleport BEFORE the pre-brush
    // capture (see [`streaming_edit_pre_warm_driver`]) so the captures
    // are taken at a non-corrupt chunk regime that mirrors
    // `farlands-walkback`'s post-pre-warm steady state. The brush coord
    // is re-derived to be inside the post-pre-warm residency window
    // (see [`streaming_edit_brush_world_voxel`]).
    super::streaming_window::apply_streaming_window_defaults(args);
    args.streaming_edit_mode = true;
    reset_edit_snapshot_latches();
    println!(
        "e2e_render --gate streaming-edit: layered on streaming-window defaults; \
         cold-start drain = {STREAMING_EDIT_WARMUP_FRAMES} frames (via OASIS_WARMUP_FRAMES); \
         pre-warm teleport = +{STREAMING_EDIT_PRE_WARM_OFFSET_VOXELS} voxels along +X \
         (mirrors `farlands-walkback::PRE_WARM_OFFSET_VOXELS`); \
         brush coord = world centre voxel + pre-warm offset = \
         (2048+{STREAMING_EDIT_PRE_WARM_OFFSET_VOXELS}, sea_level+32, 2048); \
         brush radius = {STREAMING_EDIT_BRUSH_RADIUS} voxels, type = {STREAMING_EDIT_BRUSH_TYPE}; \
         content-decode assertion FAILs if post-brush block state at the \
         brush's spatial address equals pre-brush block state."
    );
}

// ---------------------------------------------------------------------------
// Brush invocation
// ---------------------------------------------------------------------------

/// Compute the brush's world-space voxel coord. Mirrors
/// `install_procedural_streaming_world` (`voxel/grid.rs:211-215`): camera
/// spawns at `(cx, sea_level + 32, cz)` where `cx = cz =
/// WORLD_SIZE_IN_VOXELS.x * 0.5 = 2048`. The streaming-edit gate then
/// pre-warms the camera by `+STREAMING_EDIT_PRE_WARM_OFFSET_VOXELS` along
/// +X (see [`streaming_edit_pre_warm_driver`]), so the brush coord is
/// `(2048 + pre_warm_offset, sea_level + 32, 2048)` — placed AT the
/// post-pre-warm camera centre. This guarantees:
///
/// - The brush coord is in the post-pre-warm residency window (which
///   centres on the camera segment per `target_origin_for_camera_seg`).
/// - The brush coord's local-segment is `(window_size/2, cam_y_seg,
///   window_size/2) = (8, 1, 8)` — the same local-segment as round 2's
///   spawn-pose brush, so the `pack` formula (and hence the indirection
///   lookup) is invariant under the pre-warm teleport.
/// - The brush coord is at `sea_level + 32 = 288` above the heightmap
///   (terrain peaks around `sea_level + amplitude = 320` but the camera
///   stays above terrain in the streaming preset's open-X-corridor), so
///   the pre-brush block is UNIFORM_EMPTY and a place brush forces the
///   state transition the assertion can latch onto.
pub fn streaming_edit_brush_world_voxel(sea_level: f32) -> Vec3 {
    let cx = (crate::WORLD_SIZE_IN_VOXELS.x as f32) * 0.5;
    let cz = (crate::WORLD_SIZE_IN_VOXELS.z as f32) * 0.5;
    let cy = sea_level + 32.0;
    Vec3::new(
        cx + STREAMING_EDIT_PRE_WARM_OFFSET_VOXELS as f32,
        cy,
        cz,
    )
}

/// Convert the brush's world voxel coord to the world-CHUNK position the
/// resolver indexes. `chunk_pos = world_voxel / 16` (floor).
#[cfg(test)]
fn brush_world_chunk_pos(brush_world_voxel: Vec3) -> [u32; 3] {
    [
        (brush_world_voxel.x as i32 / 16).max(0) as u32,
        (brush_world_voxel.y as i32 / 16).max(0) as u32,
        (brush_world_voxel.z as i32 / 16).max(0) as u32,
    ]
}

/// Apply the place-sphere brush at the streaming-preset world centre.
/// Mirror of `oasis_edit_visual::apply_erase_brush` (production runtime
/// path — `crate::editor::tools::sphere_brush`). Takes the live
/// `Residency` so the brush's R26 CPU edit path routes through the
/// streaming page-table.
fn apply_streaming_edit_brush(
    world_data: &mut crate::world::data::WorldData,
    sea_level: f32,
    residency: Option<&crate::streaming::Residency>,
) {
    let centre = streaming_edit_brush_world_voxel(sea_level);
    let radius = STREAMING_EDIT_BRUSH_RADIUS;
    let ty = crate::voxel::VoxelTypeId(STREAMING_EDIT_BRUSH_TYPE);
    let is_erase = false;
    println!(
        "e2e_render --streaming-edit: applying place sphere — centre {:?}, \
         radius {radius:.1} voxels, type {STREAMING_EDIT_BRUSH_TYPE}, sea_level {sea_level:.1}",
        centre,
    );
    let v_before = world_data.voxels_cpu.len();
    let b_before = world_data.blocks_cpu.len();
    crate::editor::tools::sphere_brush(world_data, centre, radius, ty, is_erase, residency);
    let v_after = world_data.voxels_cpu.len();
    let b_after = world_data.blocks_cpu.len();
    let batches = world_data.pending_edits.batches.len();
    let mut chunk_records = 0usize;
    let mut block_records = 0usize;
    let mut voxel_records = 0usize;
    for batch in &world_data.pending_edits.batches {
        chunk_records += batch.changed_chunks.len();
        block_records += batch.changed_blocks.len() / 65;
        voxel_records += batch.changed_voxels.len() / 33;
    }
    println!(
        "e2e_render --streaming-edit: sphere_brush returned — pending_edits batches {batches}, \
         changed_chunks {chunk_records}, changed_blocks {block_records}, changed_voxels {voxel_records}; \
         voxels_cpu {v_before}→{v_after} (+{}), blocks_cpu {b_before}→{b_after} (+{})",
        v_after.saturating_sub(v_before),
        b_after.saturating_sub(b_before),
    );
}

// ---------------------------------------------------------------------------
// Update systems
// ---------------------------------------------------------------------------

/// `Update` system — request the PRE-brush blocks/voxels snapshot when
/// the driver enters `OasisDrainBefore`. The phase fires once per gate
/// run; the snapshot itself happens in the render-world system
/// [`render_world_blocks_voxels_readback`] gated on
/// `PRE_SNAPSHOT_REQUESTED`.
///
/// Wired via `add_e2e_systems` (`e2e/mod.rs`) only when
/// `args.streaming_edit_mode`. Idempotent — subsequent calls after the
/// first successful snapshot are no-ops (gated on `PRE_SNAPSHOT_DONE`).
pub fn request_pre_brush_snapshot(
    args: Option<Res<crate::AppArgs>>,
    state: Option<Res<super::driver::E2eState>>,
) {
    let Some(args) = args else { return; };
    if !args.streaming_edit_mode {
        return;
    }
    if PRE_SNAPSHOT_DONE.load(Ordering::SeqCst) {
        return;
    }
    let Some(state) = state else { return; };
    use super::driver::E2ePhase;
    // We piggy-back on OasisDrainBefore — by the time the driver enters
    // this phase, the framebuffer screenshot has been requested (in
    // OasisShootBefore) and the warmup is complete. The pre-brush GPU
    // state is therefore the cold-start steady state we want to capture.
    if matches!(state.phase, E2ePhase::OasisDrainBefore) {
        PRE_SNAPSHOT_REQUESTED.store(true, Ordering::SeqCst);
    }
}

/// `Update` system — apply the brush exactly once when the driver enters
/// `OasisApplyEdit`, then request the POST-brush snapshot when the driver
/// enters `OasisDrainAfter`. Also opportunistically saves the
/// driver-stashed pre/post framebuffers to this gate's PNG directory
/// (`target/e2e-screenshots/streaming-edit-w2/`) since the driver only
/// saves them to `target/e2e-screenshots/streaming_window_*.png` when
/// `streaming_window_mode = true`.
///
/// The brush is invoked via the production runtime path (`sphere_brush`)
/// to exercise the W2 CPU edit-dispatch chain end-to-end. The driver
/// concurrently calls `promote_camera_to_walk` (because the gate layers
/// onto `streaming_window_mode = true`), but the walk doesn't evict the
/// brush coord — the streaming preset's window covers the whole world.
///
/// Track of the PNG save latches — separate from BRUSH_APPLIED /
/// snapshot-done latches because the framebuffers are stashed by the
/// driver and may not be available on the first tick we observe the
/// relevant phase.
pub fn apply_brush_and_request_post_snapshot(
    args: Option<Res<crate::AppArgs>>,
    state: Option<Res<super::driver::E2eState>>,
    world_data: Option<ResMut<crate::world::data::WorldData>>,
    oasis: Option<Res<super::oasis_edit_visual::OasisEditVisualState>>,
    residency: Option<Res<crate::streaming::Residency>>,
) {
    let Some(args) = args else { return; };
    if !args.streaming_edit_mode {
        return;
    }
    let Some(state) = state else { return; };
    use super::driver::E2ePhase;
    // (1) Fire the brush exactly once at OasisApplyEdit.
    if matches!(state.phase, E2ePhase::OasisApplyEdit)
        && !BRUSH_APPLIED.load(Ordering::SeqCst)
    {
        if let Some(mut wd) = world_data {
            apply_streaming_edit_brush(&mut wd, args.sea_level, residency.as_deref());
            BRUSH_APPLIED.store(true, Ordering::SeqCst);
        } else {
            eprintln!(
                "e2e_render --streaming-edit: WorldData resource missing at \
                 OasisApplyEdit — install path failed or was deferred past \
                 the warmup window. The post-brush snapshot will still fire \
                 but the assertion will likely FAIL with `block state did \
                 not change`."
            );
        }
    }
    // (2) Request the post-brush snapshot at OasisDrainAfter (after the
    // post-brush framebuffer screenshot has been requested + drained).
    if !POST_SNAPSHOT_DONE.load(Ordering::SeqCst)
        && matches!(state.phase, E2ePhase::OasisDrainAfter)
    {
        POST_SNAPSHOT_REQUESTED.store(true, Ordering::SeqCst);
    }
    // (3) Diagnostic-only — save the driver's pre/post framebuffer
    // stash to this gate's PNG directory. The framebuffers are populated
    // by the driver at OasisDrainBefore / OasisDrainAfter; we save them
    // once each via the PNG_SAVED latches.
    if let Some(oasis_state) = oasis {
        if !PRE_PNG_SAVED.swap(true, Ordering::SeqCst) {
            if let Some(fb) = oasis_state.before.as_ref() {
                save_streaming_edit_screenshot(fb, STREAMING_EDIT_BEFORE_PNG);
            } else {
                // Not yet — undo the swap (try again next tick).
                PRE_PNG_SAVED.store(false, Ordering::SeqCst);
            }
        }
        if !POST_PNG_SAVED.swap(true, Ordering::SeqCst) {
            if let Some(fb) = oasis_state.after.as_ref() {
                save_streaming_edit_screenshot(fb, STREAMING_EDIT_AFTER_PNG);
            } else {
                POST_PNG_SAVED.store(false, Ordering::SeqCst);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Round 3 pre-warm driver — teleport camera +50_000 voxels before captures
// ---------------------------------------------------------------------------

/// `Update` system — drives the pre-warm cycle that takes the camera from
/// the streaming preset's spawn pose `(2048, 288, 2048)` to the post-warm
/// pose `(2048 + STREAMING_EDIT_PRE_WARM_OFFSET_VOXELS, 288, 2048)` before
/// the pre-brush framebuffer + GPU snapshot.
///
/// **Why a pre-warm?** Round 2's diagnostic PNGs showed a corrupt chunk
/// near the spawn pose — the same dist-50000-cold-start regime that the
/// `farlands-walkback` gate's `PRE_WARM_OFFSET_VOXELS = 50_000` cycle is
/// known to mask
/// (`docs/orchestrate/farlands-precision/21-brute-force-summary.md`).
/// Mirroring that pre-warm pattern here puts the captures in the same
/// "post-50k-walkback warm regime" the user has already accepted as
/// clean.
///
/// **Mechanism (5 stages — driven from the same Update tick):**
///
/// 1. Stage A — cold-start drain at spawn pose. Inherits the existing
///    `pin_streaming_window_camera` pre-walk arm. We wait for
///    `state.phase_ticks >= OASIS_WARMUP_FRAMES` AND the residency settle
///    predicate (cold_start_complete + admissions empty + queues drained).
/// 2. Stage B — promote the camera-walk. Calls
///    `streaming_window::promote_camera_to_walk()` which latches
///    `CAMERA_WALKED = true` and seeds `WALK_TICKS_REMAINING = 256`.
///    This kicks `pin_streaming_window_camera` out of its pre-walk arm
///    (which would HARD-PIN Transform to the spawn pose every tick and
///    undo our teleport).
/// 3. Stage C — drain the natural walk. The pin's walk arm adds +4 voxels
///    per tick; after 256 ticks Transform has moved +1024 voxels in X and
///    `WALK_TICKS_REMAINING == 0`. From that point forward
///    `pin_streaming_window_camera` is a no-op (post-walk arm holds the
///    Transform untouched), so `track_and_pin_camera` is the sole
///    authority over Transform.
/// 4. Stage D — teleport via `CameraAbsolutePosition`. Write
///    `pos_int = (2048 + 50_000, sea_level + 32, 2048)`,
///    `pos_frac = ZERO`. `track_and_pin_camera` reads this on the same
///    tick and re-pins Transform to the new window-local frame; the
///    `residency_driver` (PreUpdate next tick) detects the camera-segment
///    crossing and shifts the residency origin to centre on the new
///    position.
/// 5. Stage E — settle at the post-warm pose. Wait for the residency
///    settle predicate to hold for `STREAMING_EDIT_PRE_WARM_STABLE_TICKS`
///    consecutive ticks. Once stable, capture the residency origin into
///    the static latches (`POST_WARM_ORIGIN_X/Y/Z`) and set
///    `PRE_WARM_DONE = true`. The driver's `OasisWarmup → OasisShootBefore`
///    transition observes this latch and proceeds to the pre-brush
///    capture.
///
/// Inactive on non-streaming-edit gates (early-returns on the mode flag).
/// Idempotent — runs every tick; the per-stage latches gate the work so
/// the body is at-most ~5 atomic loads + a settle-predicate read per tick.
pub fn streaming_edit_pre_warm_driver(
    args: Option<Res<crate::AppArgs>>,
    state: Option<Res<super::driver::E2eState>>,
    mut abs_pos: Option<ResMut<crate::streaming::CameraAbsolutePosition>>,
    residency: Option<Res<crate::streaming::Residency>>,
) {
    let Some(args) = args else { return; };
    if !args.streaming_edit_mode {
        return;
    }
    if PRE_WARM_DONE.load(Ordering::SeqCst) {
        return;
    }
    let Some(state) = state else { return; };
    use super::driver::E2ePhase;
    // Only run during OasisWarmup — outside this phase the gate has
    // either not entered the OasisXxx flow yet (Warmup) or has already
    // moved past the pre-warm window (post-Shoot).
    if !matches!(state.phase, E2ePhase::OasisWarmup) {
        return;
    }

    PRE_WARM_TICKS.fetch_add(1, Ordering::SeqCst);

    // Settle predicate — mirror of `farlands_walkback`'s
    // `settle_predicate_holds`. Requires (a) the camera-window unfulfilled
    // count is 0, (b) admissions_this_frame is empty, (c) no pending
    // cross-world admissions queued, and (d) no in-flight dispatch ACKs.
    let settle_predicate_holds = |res: &crate::streaming::Residency| -> bool {
        let diag = res.diagnostics();
        diag.camera_window_segments_unfulfilled == 0
            && res.admissions_this_frame.is_empty()
            && crate::streaming::pending_admissions_count() == 0
            && crate::streaming::pending_dispatch_ack_count() == 0
    };

    let Some(res) = residency.as_deref() else {
        // Residency resource not yet inserted — non-streaming preset or
        // pre-install tick. Wait.
        return;
    };

    // Stage A — wait for the spawn-pose cold-start drain to complete.
    // `OASIS_WARMUP_FRAMES = 120` is the driver's per-tick floor; we
    // additionally require the settle predicate to hold so the cold-start
    // dispatched_once chain has drained.
    if !PRE_WARM_WALK_PROMOTED.load(Ordering::SeqCst) {
        if state.phase_ticks < super::oasis_edit_visual::OASIS_WARMUP_FRAMES {
            return;
        }
        if !settle_predicate_holds(res) {
            return;
        }
        // Stage B — promote the walk. This flips the pin out of
        // pre-walk and into the additive-walk arm; the walk drains
        // naturally over `STREAMING_WALK_TICKS = 256` ticks.
        super::streaming_window::promote_camera_to_walk();
        PRE_WARM_WALK_PROMOTED.store(true, Ordering::SeqCst);
        println!(
            "e2e_render --streaming-edit: Stage A → B — cold-start drain \
             complete (warmup_ticks={}); promoted streaming-window walk \
             to flip `pin_streaming_window_camera` out of pre-walk arm.",
            state.phase_ticks,
        );
        return;
    }

    // Stage C — wait for the natural walk to drain.
    if !PRE_WARM_TELEPORTED.load(Ordering::SeqCst) {
        if super::streaming_window::walk_ticks_remaining() > 0 {
            return;
        }
        // Walk drained — `pin_streaming_window_camera` is now a no-op
        // and `track_and_pin_camera` is the sole Transform authority.
        // Stage D — write the +50_000 teleport into
        // `CameraAbsolutePosition`. The streaming preset spawn is
        // `(2048, sea_level + 32, 2048)`; we add the pre-warm offset
        // along +X. Y is preserved at `sea_level + 32` so the camera
        // stays above the heightmap.
        let target_x: i32 = (crate::WORLD_SIZE_IN_VOXELS.x as i32) / 2
            + STREAMING_EDIT_PRE_WARM_OFFSET_VOXELS as i32;
        let target_y: i32 = (args.sea_level as i32) + 32;
        let target_z: i32 = (crate::WORLD_SIZE_IN_VOXELS.z as i32) / 2;
        if let Some(ref mut ap) = abs_pos {
            ap.pos_int = IVec3::new(target_x, target_y, target_z);
            ap.pos_frac = Vec3::ZERO;
            PRE_WARM_TELEPORTED.store(true, Ordering::SeqCst);
            // Reset settle counter — the teleport invalidates any
            // prior settle progress (new segments need to admit).
            PRE_WARM_SETTLE_STABLE.store(0, Ordering::SeqCst);
            println!(
                "e2e_render --streaming-edit: Stage C → D — walk drain \
                 complete (walk_ticks_remaining=0); teleported \
                 CameraAbsolutePosition.pos_int to ({}, {}, {}) (+{} \
                 voxels along +X from spawn). Residency will follow on \
                 next PreUpdate tick.",
                target_x,
                target_y,
                target_z,
                STREAMING_EDIT_PRE_WARM_OFFSET_VOXELS,
            );
        } else {
            // `CameraAbsolutePosition` resource missing — streaming
            // preset failed to install or was deferred. Pre-warm
            // cannot fire; bail by marking pre-warm done so the
            // gate proceeds (the post-App assertion will FAIL with
            // EMPTY_SLOT / wrong-content, which is the right signal
            // for a preset-install regression).
            eprintln!(
                "e2e_render --streaming-edit: CameraAbsolutePosition \
                 resource missing at pre-warm — streaming preset install \
                 failed or was deferred. Marking pre-warm DONE; the \
                 post-App assertion will FAIL with EMPTY_SLOT / wrong-\
                 content, which is the regression signal."
            );
            PRE_WARM_DONE.store(true, Ordering::SeqCst);
        }
        return;
    }

    // Stage E — post-teleport settle. Each tick: if the settle
    // predicate holds, increment the consecutive counter; otherwise
    // reset. Once we hit STREAMING_EDIT_PRE_WARM_STABLE_TICKS in a row,
    // capture origin + set PRE_WARM_DONE.
    if settle_predicate_holds(res) {
        let next = PRE_WARM_SETTLE_STABLE
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        if next >= STREAMING_EDIT_PRE_WARM_STABLE_TICKS {
            let origin = res.origin();
            POST_WARM_ORIGIN_X.store(origin.x, Ordering::SeqCst);
            POST_WARM_ORIGIN_Y.store(origin.y, Ordering::SeqCst);
            POST_WARM_ORIGIN_Z.store(origin.z, Ordering::SeqCst);
            PRE_WARM_DONE.store(true, Ordering::SeqCst);
            println!(
                "e2e_render --streaming-edit: Stage E DONE — post-warm \
                 settle predicate held for {} consecutive ticks; \
                 residency origin = {:?}; total pre-warm ticks = {}. \
                 Driver will now proceed to OasisShootBefore for the \
                 pre-brush capture.",
                next,
                origin,
                PRE_WARM_TICKS.load(Ordering::SeqCst),
            );
        }
    } else {
        PRE_WARM_SETTLE_STABLE.store(0, Ordering::SeqCst);
    }

    // Budget guard — if we exceed STREAMING_EDIT_PRE_WARM_MAX_TICKS, give
    // up and proceed anyway. The post-App assertion will FAIL with
    // EMPTY_SLOT if residency really didn't drain — which is the right
    // diagnostic for a settle-divergence regression.
    let ticks = PRE_WARM_TICKS.load(Ordering::SeqCst);
    if ticks >= STREAMING_EDIT_PRE_WARM_MAX_TICKS
        && !PRE_WARM_DONE.load(Ordering::SeqCst)
    {
        let origin = res.origin();
        POST_WARM_ORIGIN_X.store(origin.x, Ordering::SeqCst);
        POST_WARM_ORIGIN_Y.store(origin.y, Ordering::SeqCst);
        POST_WARM_ORIGIN_Z.store(origin.z, Ordering::SeqCst);
        PRE_WARM_DONE.store(true, Ordering::SeqCst);
        eprintln!(
            "e2e_render --streaming-edit: pre-warm BUDGET ELAPSED \
             ({ticks} ticks ≥ {}); proceeding without full settle. \
             Residency origin at budget exit = {origin:?}; \
             unfulfilled segments = {}. The post-App content-decode \
             assertion may FAIL with EMPTY_SLOT.",
            STREAMING_EDIT_PRE_WARM_MAX_TICKS,
            res.diagnostics().camera_window_segments_unfulfilled,
        );
    }
}

// ---------------------------------------------------------------------------
// Render-world readback
// ---------------------------------------------------------------------------

/// Render-world system — performs synchronous GPU readback of
/// `world_gpu.blocks` + `world_gpu.voxels` + (post-edit only)
/// `world_gpu.chunks_buffer` + `construction_gpu.window_indirection_buffer`.
///
/// On streaming preset each of blocks/voxels is `chunk_count * 64 * 4
/// bytes` = `2_097_152 * 64 * 4` = 512 MiB per buffer. A single readback
/// of two 512 MiB buffers is ~3 s on typical desktop GPUs; the gate's
/// wall-clock budget (600+ s) absorbs this comfortably.
///
/// Runs in `Render::Cleanup` (`.after(RenderSystems::Render)`) so it sees
/// the latest GPU state of the frame.
pub fn render_world_blocks_voxels_readback(
    world_gpu: Option<Res<crate::render::prepare::WorldGpu>>,
    construction_gpu: Option<Res<crate::render::construction::ConstructionGpu>>,
    render_device: Res<RenderDevice>,
    render_queue: Res<RenderQueue>,
) {
    let do_pre = PRE_SNAPSHOT_REQUESTED.swap(false, Ordering::SeqCst);
    let do_post = POST_SNAPSHOT_REQUESTED.swap(false, Ordering::SeqCst);
    if !do_pre && !do_post {
        return;
    }
    let Some(world_gpu) = world_gpu else {
        return;
    };

    let blocks_size_bytes = world_gpu.blocks.capacity()
        * std::mem::size_of::<u32>() as u64;
    let voxels_size_bytes = world_gpu.voxels.capacity()
        * std::mem::size_of::<u32>() as u64;
    let chunks_extent = world_gpu.chunks_size_in_chunks;
    let chunks_count = (chunks_extent.x * chunks_extent.y * chunks_extent.z) as u64;
    let chunks_size_bytes = chunks_count * 8; // vec2<u32>
    // Indirection: 16*2*16 = 512 u32s for the streaming preset.
    let indirection_size_bytes: u64 = (16 * 2 * 16) * 4;

    let blocks_staging = render_device.create_buffer(&BufferDescriptor {
        label: Some("streaming_edit_blocks_readback_staging"),
        size: blocks_size_bytes,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let voxels_staging = render_device.create_buffer(&BufferDescriptor {
        label: Some("streaming_edit_voxels_readback_staging"),
        size: voxels_size_bytes,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    // Chunks + indirection only needed for the post-brush snapshot
    // (their pre-brush state is unused by the assertion; the
    // post-brush state lets us decode the spatial address).
    let (chunks_staging, indirection_staging) = if do_post {
        let chunks = render_device.create_buffer(&BufferDescriptor {
            label: Some("streaming_edit_chunks_readback_staging"),
            size: chunks_size_bytes,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let indir = if construction_gpu
            .as_deref()
            .and_then(|g| g.window_indirection_buffer.as_ref())
            .is_some()
        {
            Some(render_device.create_buffer(&BufferDescriptor {
                label: Some("streaming_edit_indirection_readback_staging"),
                size: indirection_size_bytes,
                usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }))
        } else {
            None
        };
        (Some(chunks), indir)
    } else {
        (None, None)
    };

    let mut enc = render_device.create_command_encoder(&CommandEncoderDescriptor {
        label: Some("streaming_edit_blocks_voxels_readback_enc"),
    });
    enc.copy_buffer_to_buffer(
        world_gpu.blocks.buffer(),
        0,
        &blocks_staging,
        0,
        blocks_size_bytes,
    );
    enc.copy_buffer_to_buffer(
        world_gpu.voxels.buffer(),
        0,
        &voxels_staging,
        0,
        voxels_size_bytes,
    );
    if let Some(chunks_dst) = chunks_staging.as_ref() {
        enc.copy_buffer_to_buffer(
            &world_gpu.chunks_buffer,
            0,
            chunks_dst,
            0,
            chunks_size_bytes,
        );
    }
    if let (Some(indir_buf), Some(indir_staging)) = (
        construction_gpu
            .as_deref()
            .and_then(|g| g.window_indirection_buffer.as_ref()),
        indirection_staging.as_ref(),
    ) {
        enc.copy_buffer_to_buffer(
            indir_buf,
            0,
            indir_staging,
            0,
            indirection_size_bytes,
        );
    }
    render_queue.submit([enc.finish()]);

    let blocks_slice = blocks_staging.slice(..);
    blocks_slice.map_async(MapMode::Read, |r| {
        if let Err(e) = r {
            bevy::log::warn!("streaming-edit: blocks map_async failed: {e:?}");
        }
    });
    let voxels_slice = voxels_staging.slice(..);
    voxels_slice.map_async(MapMode::Read, |r| {
        if let Err(e) = r {
            bevy::log::warn!("streaming-edit: voxels map_async failed: {e:?}");
        }
    });
    let chunks_slice_opt = chunks_staging.as_ref().map(|b| b.slice(..));
    if let Some(slice) = chunks_slice_opt.as_ref() {
        slice.map_async(MapMode::Read, |r| {
            if let Err(e) = r {
                bevy::log::warn!("streaming-edit: chunks map_async failed: {e:?}");
            }
        });
    }
    let indirection_slice_opt = indirection_staging.as_ref().map(|b| b.slice(..));
    if let Some(slice) = indirection_slice_opt.as_ref() {
        slice.map_async(MapMode::Read, |r| {
            if let Err(e) = r {
                bevy::log::warn!("streaming-edit: indirection map_async failed: {e:?}");
            }
        });
    }

    if let Err(e) = render_device.poll(PollType::wait_indefinitely()) {
        bevy::log::warn!("streaming-edit: render_device.poll failed: {e:?}");
        return;
    }

    let blocks_data = blocks_slice.get_mapped_range();
    let blocks_out: Vec<u32> = bytemuck::cast_slice(&blocks_data).to_vec();
    drop(blocks_data);
    blocks_staging.unmap();

    let voxels_data = voxels_slice.get_mapped_range();
    let voxels_out: Vec<u32> = bytemuck::cast_slice(&voxels_data).to_vec();
    drop(voxels_data);
    voxels_staging.unmap();

    if do_pre {
        if let Ok(mut g) = PRE_BLOCKS_SNAPSHOT.lock() {
            *g = Some(blocks_out.clone());
        }
        if let Ok(mut g) = PRE_VOXELS_SNAPSHOT.lock() {
            *g = Some(voxels_out.clone());
        }
        PRE_SNAPSHOT_DONE.store(true, Ordering::SeqCst);
        bevy::log::info!(
            "streaming-edit: pre-brush blocks/voxels snapshot captured \
             ({} blocks u32s, {} voxels u32s).",
            blocks_out.len(),
            voxels_out.len(),
        );
    }
    if do_post {
        if let Ok(mut g) = POST_BLOCKS_SNAPSHOT.lock() {
            *g = Some(blocks_out);
        }
        if let Ok(mut g) = POST_VOXELS_SNAPSHOT.lock() {
            *g = Some(voxels_out);
        }
        if let Some(slice) = chunks_slice_opt {
            let data = slice.get_mapped_range();
            let out: Vec<u32> = bytemuck::cast_slice(&data).to_vec();
            drop(data);
            if let Some(s) = chunks_staging.as_ref() {
                s.unmap();
            }
            if let Ok(mut g) = POST_CHUNKS_SNAPSHOT.lock() {
                *g = Some(out);
            }
        }
        if let Some(slice) = indirection_slice_opt {
            let data = slice.get_mapped_range();
            let out: Vec<u32> = bytemuck::cast_slice(&data).to_vec();
            drop(data);
            if let Some(s) = indirection_staging.as_ref() {
                s.unmap();
            }
            if let Ok(mut g) = POST_INDIRECTION_SNAPSHOT.lock() {
                *g = Some(out);
            }
        }
        POST_SNAPSHOT_DONE.store(true, Ordering::SeqCst);
        bevy::log::info!(
            "streaming-edit: post-brush blocks/voxels/chunks/indir snapshot captured."
        );
    }
}

// ---------------------------------------------------------------------------
// Diagnostic PNG saves
// ---------------------------------------------------------------------------

/// Save a framebuffer to `target/e2e-screenshots/streaming-edit-w2/<filename>`.
/// Best-effort — logs failure but does not propagate. Diagnostic only;
/// the gate's PASS/FAIL is purely the content-decode assertion in
/// [`assert_streaming_edit`].
pub fn save_streaming_edit_screenshot(fb: &Framebuffer, filename: &str) {
    let dir = Path::new(STREAMING_EDIT_SCREENSHOT_DIR);
    if let Err(e) = std::fs::create_dir_all(dir) {
        eprintln!(
            "e2e_render --streaming-edit: create_dir_all({}) failed: {e}",
            dir.display()
        );
    }
    let path = dir.join(filename);
    match fb.save_png(&path) {
        Ok(()) => println!(
            "e2e_render --streaming-edit: screenshot saved to {}",
            path.display()
        ),
        Err(e) => eprintln!(
            "e2e_render --streaming-edit: {filename} save failed: {e}"
        ),
    }
}

// ---------------------------------------------------------------------------
// Post-App assertion — content-decode
// ---------------------------------------------------------------------------

/// Run the streaming-edit assertion against the captured pre/post
/// snapshots. Returns `Ok(report)` on PASS, `Err(msg)` on FAIL.
///
/// The body inlines the spatial-address algorithm (mirror of WGSL
/// `world_change.wgsl:143-169 streaming_chunk_index_wc` + the existing
/// CPU decoder at `streaming_aadf_parity.rs:321-338`). The function does
/// NOT depend on `crate::streaming::chunk_index::streaming_chunk_index`
/// (which is an impl-fix deliverable; the gate must compile + run
/// BEFORE the W2 fix is applied).
///
/// FAIL modes (in order of evaluation):
/// 1. Any snapshot missing → "<latch> snapshot missing"
///    (gate bug or readback never fired).
/// 2. Brush coord's segment is NON-RESIDENT (indirection slot ==
///    EMPTY_SLOT) → cold-start drain insufficient.
/// 3. `block_spatial` out of `post_blocks` bounds → buffer-sizing bug
///    (R26 mis-allocation; should not happen with `chunk_count * 64`
///    sizing).
/// 4. Pre vs post block-state at `block_spatial` UNCHANGED → **the W2
///    regression** (the CPU edit path wrote elsewhere, the renderer
///    reads here and sees the unchanged pre-edit content).
/// 5. Post block state == CHILD (2) but voxel half at `voxel_spatial`
///    doesn't carry brush type → voxel address or content wrong.
/// 6. Post block state == UNIFORM_FULL (1) but block payload doesn't
///    carry brush type → block payload wrong.
pub fn assert_streaming_edit() -> Result<String, String> {
    let pre_blocks =
        take_pre_blocks_snapshot().ok_or("pre-blocks snapshot missing")?;
    let pre_voxels =
        take_pre_voxels_snapshot().ok_or("pre-voxels snapshot missing")?;
    let post_blocks =
        take_post_blocks_snapshot().ok_or("post-blocks snapshot missing")?;
    let post_voxels =
        take_post_voxels_snapshot().ok_or("post-voxels snapshot missing")?;
    let post_chunks =
        take_post_chunks_snapshot().ok_or("post-chunks snapshot missing")?;
    let post_indir =
        take_post_indirection_snapshot().ok_or("post-indir snapshot missing")?;
    // Silence unused warnings until the voxel-half / pre-voxel
    // diagnostic uses them; we still keep the snapshot side-effects so
    // the assertion is robust against future tightening.
    let _ = (&pre_voxels, &post_chunks);

    // Brush coord — fixed for the gate, mirroring the streaming preset's
    // camera spawn PLUS the round-3 pre-warm offset along +X. Default
    // sea_level = 256.0; we hard-code the world voxel rather than reading
    // args (this runs post-App). The Y component (`256 + 32 = 288`) is
    // identical to round 2; only X shifts by
    // `STREAMING_EDIT_PRE_WARM_OFFSET_VOXELS = 50_000`. The brush coord
    // is the post-pre-warm camera centre — see
    // [`streaming_edit_brush_world_voxel`] for the rationale.
    let pre_warm_x: u32 = STREAMING_EDIT_PRE_WARM_OFFSET_VOXELS as u32; // = 50_000
    let brush_world_voxel: [u32; 3] = [2048 + pre_warm_x, 256 + 32, 2048]; // = [52048, 288, 2048]
    let chunk_pos: [u32; 3] = [
        brush_world_voxel[0] / 16, // = 52048 / 16 = 3253
        brush_world_voxel[1] / 16, // = 288 / 16 = 18
        brush_world_voxel[2] / 16, // = 2048 / 16 = 128
    ];
    let chunks_per_seg: u32 = 16;
    // World-segment coord — used both for cold-start residency-check
    // diagnostics AND as the source for the local-segment translation
    // below. Pre-round-3 the variable was named `seg_local` and the gate
    // worked because at the spawn pose `origin = (0, 0, 0)` so
    // `world_seg == local_seg`. Post-round-3 the camera teleports
    // `+50_000` voxels along +X, so the residency origin shifts to
    // centre the camera (per `target_origin_for_camera_seg`) and the
    // two no longer coincide. The fix: derive `local_seg` explicitly
    // from `world_seg - origin` using the post-warm origin captured by
    // [`streaming_edit_pre_warm_driver`].
    let world_seg: [u32; 3] = [
        chunk_pos[0] / chunks_per_seg, // = 3253 / 16 = 203
        chunk_pos[1] / chunks_per_seg, // = 18 / 16 = 1
        chunk_pos[2] / chunks_per_seg, // = 128 / 16 = 8
    ];
    let post_warm_origin =
        post_warm_origin().unwrap_or_else(|| IVec3::ZERO);
    // local_seg = world_seg - origin. Expected post-warm origin =
    // (203 - 8, 0, 8 - 8) = (195, 0, 0) per
    // `target_origin_for_camera_seg`; expected local_seg = (8, 1, 8) —
    // the SAME local-segment the round-2 spawn-pose brush landed in.
    let local_seg_signed: [i32; 3] = [
        world_seg[0] as i32 - post_warm_origin.x,
        world_seg[1] as i32 - post_warm_origin.y,
        world_seg[2] as i32 - post_warm_origin.z,
    ];
    if local_seg_signed.iter().any(|&v| v < 0) {
        return Err(format!(
            "streaming-edit gate FAIL — local_seg derivation underflowed \
             (world_seg {world_seg:?} - origin {post_warm_origin:?} = \
             {local_seg_signed:?}). The pre-warm teleport landed the \
             brush coord LEFT of the residency window's leading edge — \
             likely a target_origin_for_camera_seg regression."
        ));
    }
    let local_seg: [u32; 3] = [
        local_seg_signed[0] as u32,
        local_seg_signed[1] as u32,
        local_seg_signed[2] as u32,
    ];
    let chunk_in_seg: [u32; 3] = [
        chunk_pos[0] % chunks_per_seg, // = 3253 % 16 = 5
        chunk_pos[1] % chunks_per_seg, // = 18 % 16 = 2
        chunk_pos[2] % chunks_per_seg, // = 128 % 16 = 0
    ];
    // `pack(local_xyz) = lx + ly * 16 + lz * (16 * 2)` —
    // `WORLD_SIZE_IN_SEGMENTS = (16, 2, 16)`. Mirror of
    // `WindowedSlotMap::pack` (`windowed_slot_map.rs:456-471`).
    // Expected pack (post-warm): 8 + 1*16 + 8*32 = 280 (same as round 2).
    let pack = local_seg[0] + local_seg[1] * 16 + local_seg[2] * 32;
    if (pack as usize) >= post_indir.len() {
        return Err(format!(
            "streaming-edit gate FAIL — pack {pack} OOB \
             (post_indir.len() = {}). World seg {world_seg:?} → \
             local_seg {local_seg:?} (origin {post_warm_origin:?}) \
             outside the indirection table — likely a residency-window-\
             size regression OR pre-warm teleport landed outside the \
             window.",
            post_indir.len()
        ));
    }
    let slot = post_indir[pack as usize];
    if slot == u32::MAX {
        return Err(format!(
            "streaming-edit gate FAIL — brush coord {brush_world_voxel:?} \
             (chunk_pos {chunk_pos:?}, world_seg {world_seg:?}, \
             local_seg {local_seg:?}, origin {post_warm_origin:?}, \
             pack {pack}) is in a NON-RESIDENT segment (slot = EMPTY_SLOT \
             = 0xFFFFFFFF). The pre-warm cycle's post-teleport settle \
             didn't admit the camera-row segment in time \
             (STREAMING_EDIT_PRE_WARM_MAX_TICKS = {STREAMING_EDIT_PRE_WARM_MAX_TICKS} \
             insufficient) OR the residency window has shifted so the \
             camera-row segment is no longer resident."
        ));
    }
    let chunk_in_seg_idx = chunk_in_seg[0]
        + chunk_in_seg[1] * chunks_per_seg
        + chunk_in_seg[2] * chunks_per_seg * chunks_per_seg; // = 5 + 32 + 0 = 37
    let chunk_idx_spatial = slot * crate::CHUNKS_PER_SLOT + chunk_in_seg_idx;

    // Block-in-chunk + voxel-in-block from the brush's world voxel.
    let block_in_chunk: [u32; 3] = [
        (brush_world_voxel[0] % 16) / 4,
        (brush_world_voxel[1] % 16) / 4,
        (brush_world_voxel[2] % 16) / 4,
    ];
    let block_pos_flat =
        block_in_chunk[0] + block_in_chunk[1] * 4 + block_in_chunk[2] * 16;
    let voxel_in_block: [u32; 3] = [
        brush_world_voxel[0] % 4,
        brush_world_voxel[1] % 4,
        brush_world_voxel[2] % 4,
    ];
    let voxel_index_in_block =
        voxel_in_block[0] + voxel_in_block[1] * 4 + voxel_in_block[2] * 16;
    let voxel_pair = voxel_index_in_block / 2;

    // R26 spatial addresses (see `ray_tracing.wgsl:346, 361-363`).
    let block_spatial =
        chunk_idx_spatial * crate::BLOCKS_PER_CHUNK + block_pos_flat;
    let voxel_spatial = chunk_idx_spatial
        * crate::VOXEL_U32S_PER_CHUNK_BUDGETED
        + block_pos_flat * crate::VOXEL_U32S_PER_BLOCK
        + voxel_pair;

    if (block_spatial as usize) >= post_blocks.len() {
        return Err(format!(
            "streaming-edit gate FAIL — block_spatial {block_spatial} OOB \
             (post_blocks.len() = {}). Brush coord {brush_world_voxel:?} → \
             chunk_pos {chunk_pos:?} → slot {slot} → chunk_idx_spatial \
             {chunk_idx_spatial}. Likely an R26 buffer-sizing regression \
             (expected `chunk_count * 64`).",
            post_blocks.len()
        ));
    }

    let pre_block_word = pre_blocks
        .get(block_spatial as usize)
        .copied()
        .unwrap_or(0);
    let pre_block_state = pre_block_word >> 30;
    let post_block_word = post_blocks[block_spatial as usize];
    let post_block_state = post_block_word >> 30;

    if pre_block_state == post_block_state {
        return Err(format!(
            "streaming-edit gate FAIL — block at spatial address \
             {block_spatial} did NOT change state across the brush (pre \
             state = {pre_block_state}, post state = {post_block_state}, \
             pre word = {pre_block_word:#010x}, post word = \
             {post_block_word:#010x}). This is the W2 regression: the CPU \
             edit path wrote to the WRONG address; the renderer reads here \
             and sees the unchanged pre-edit content. Brush coord \
             {brush_world_voxel:?} → chunk_pos {chunk_pos:?} → world_seg \
             {world_seg:?} → origin {post_warm_origin:?} → local_seg \
             {local_seg:?} → pack {pack} → slot {slot} → chunk_idx_spatial \
             {chunk_idx_spatial} → block_pos_flat {block_pos_flat} → \
             block_spatial {block_spatial}; voxel_spatial {voxel_spatial}."
        ));
    }

    // The block state changed — descend to the voxel layer to confirm
    // the brush type landed at the right voxel.
    let mut voxel_report = String::new();
    if post_block_state == 2 {
        // CHILD — read the voxel pair.
        if (voxel_spatial as usize) >= post_voxels.len() {
            return Err(format!(
                "streaming-edit gate FAIL — voxel_spatial {voxel_spatial} \
                 OOB (post_voxels.len() = {}). Brush spatial decode: \
                 chunk_idx_spatial {chunk_idx_spatial}, block_pos_flat \
                 {block_pos_flat}, voxel_pair {voxel_pair}.",
                post_voxels.len()
            ));
        }
        let voxel_pair_u32 = post_voxels[voxel_spatial as usize];
        let is_high = (voxel_index_in_block & 1) == 1;
        let voxel_half = if is_high {
            (voxel_pair_u32 >> 16) & 0xFFFF
        } else {
            voxel_pair_u32 & 0xFFFF
        };
        let voxel_full_flag = (voxel_half & 0x8000) != 0;
        let voxel_payload = (voxel_half & 0x7FFF) as u16;
        if !voxel_full_flag || voxel_payload != STREAMING_EDIT_BRUSH_TYPE {
            return Err(format!(
                "streaming-edit gate FAIL — decoded voxel at spatial \
                 address {voxel_spatial} (block_spatial {block_spatial}, \
                 voxel_pair_u32 {voxel_pair_u32:#010x}, voxel_half \
                 {voxel_half:#06x}, is_high {is_high}) is NOT the placed \
                 brush type. Expected full_flag = 1 + payload = \
                 {STREAMING_EDIT_BRUSH_TYPE}; got full_flag = \
                 {voxel_full_flag} + payload = {voxel_payload}. Either the \
                 voxel write went to the wrong address or the wrong content."
            ));
        }
        voxel_report = format!(
            "voxel at spatial {voxel_spatial} = full payload {voxel_payload} \
             (matches brush)"
        );
    } else if post_block_state == 1 {
        // UNIFORM_FULL — read the block's payload.
        let block_payload = (post_block_word & 0x7FFF) as u16;
        if block_payload != STREAMING_EDIT_BRUSH_TYPE {
            return Err(format!(
                "streaming-edit gate FAIL — uniform-full block at spatial \
                 address {block_spatial} (word {post_block_word:#010x}, \
                 payload {block_payload}) is NOT the placed brush type. \
                 Expected {STREAMING_EDIT_BRUSH_TYPE}; got {block_payload}."
            ));
        }
        voxel_report = format!(
            "uniform-full block at spatial {block_spatial} = payload {block_payload}"
        );
    }

    Ok(format!(
        "streaming-edit gate PASS — block state {pre_block_state}→{post_block_state} \
         at spatial address {block_spatial} (chunk_idx_spatial \
         {chunk_idx_spatial}, slot {slot}, block_pos_flat {block_pos_flat}); \
         {voxel_report}."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Smoke test: the brush world voxel coord lands inside the
    /// post-pre-warm camera segment (203, 1, 8) under default
    /// sea_level = 256. The pre-warm teleports the camera
    /// `+STREAMING_EDIT_PRE_WARM_OFFSET_VOXELS = 50_000` along +X from
    /// spawn `(2048, 288, 2048)`, so the camera segment becomes
    /// (52048/256, 288/256, 2048/256) = (203, 1, 8).
    #[test]
    fn brush_world_voxel_lands_in_post_pre_warm_camera_segment() {
        let centre = streaming_edit_brush_world_voxel(256.0);
        // Expected x = 2048 + 50_000 = 52048; y = 288; z = 2048.
        assert!((centre.x - 52048.0).abs() < 0.01);
        assert!((centre.y - 288.0).abs() < 0.01);
        assert!((centre.z - 2048.0).abs() < 0.01);
        let chunk = brush_world_chunk_pos(centre);
        // chunk_pos = (52048/16, 288/16, 2048/16) = (3253, 18, 128).
        assert_eq!(chunk, [3253, 18, 128]);
        // world_seg = (3253/16, 18/16, 128/16) = (203, 1, 8).
        let world_seg = [chunk[0] / 16, chunk[1] / 16, chunk[2] / 16];
        assert_eq!(world_seg, [203, 1, 8]);
    }

    /// Smoke test: the pack formula matches the WGSL preset constant
    /// `lx + ly * 16 + lz * 32` for `WORLD_SIZE_IN_SEGMENTS = (16, 2, 16)`.
    /// Post-pre-warm the residency origin centres on the camera segment
    /// (per `target_origin_for_camera_seg`); for camera segment
    /// (203, 1, 8) the origin is (203-8, 0, 8-8) = (195, 0, 0); the
    /// local-segment of the brush is (203-195, 1-0, 8-0) = (8, 1, 8) —
    /// the SAME local-segment as the round-2 spawn-pose brush, so the
    /// pack is invariant under the pre-warm teleport.
    #[test]
    fn pack_formula_matches_streaming_preset_post_pre_warm() {
        // local_seg (8, 1, 8) → pack = 8 + 16 + 256 = 280.
        let local_seg = [8u32, 1, 8];
        let pack = local_seg[0] + local_seg[1] * 16 + local_seg[2] * 32;
        assert_eq!(pack, 280);
        // Confirm 280 < indirection table capacity (= 16 * 2 * 16 = 512).
        assert!(pack < 512);
    }

    /// Smoke test: `reset_edit_snapshot_latches` clears every latch
    /// (snapshot latches AND the round-3 pre-warm latches).
    #[test]
    fn reset_clears_every_latch() {
        PRE_SNAPSHOT_REQUESTED.store(true, Ordering::SeqCst);
        PRE_SNAPSHOT_DONE.store(true, Ordering::SeqCst);
        POST_SNAPSHOT_REQUESTED.store(true, Ordering::SeqCst);
        POST_SNAPSHOT_DONE.store(true, Ordering::SeqCst);
        BRUSH_APPLIED.store(true, Ordering::SeqCst);
        PRE_WARM_WALK_PROMOTED.store(true, Ordering::SeqCst);
        PRE_WARM_TELEPORTED.store(true, Ordering::SeqCst);
        PRE_WARM_SETTLE_STABLE.store(42, Ordering::SeqCst);
        PRE_WARM_TICKS.store(99, Ordering::SeqCst);
        PRE_WARM_DONE.store(true, Ordering::SeqCst);
        POST_WARM_ORIGIN_X.store(195, Ordering::SeqCst);
        POST_WARM_ORIGIN_Y.store(0, Ordering::SeqCst);
        POST_WARM_ORIGIN_Z.store(0, Ordering::SeqCst);
        if let Ok(mut g) = PRE_BLOCKS_SNAPSHOT.lock() {
            *g = Some(vec![1, 2, 3]);
        }
        reset_edit_snapshot_latches();
        assert!(!PRE_SNAPSHOT_REQUESTED.load(Ordering::SeqCst));
        assert!(!PRE_SNAPSHOT_DONE.load(Ordering::SeqCst));
        assert!(!POST_SNAPSHOT_REQUESTED.load(Ordering::SeqCst));
        assert!(!POST_SNAPSHOT_DONE.load(Ordering::SeqCst));
        assert!(!BRUSH_APPLIED.load(Ordering::SeqCst));
        assert!(!PRE_WARM_WALK_PROMOTED.load(Ordering::SeqCst));
        assert!(!PRE_WARM_TELEPORTED.load(Ordering::SeqCst));
        assert_eq!(PRE_WARM_SETTLE_STABLE.load(Ordering::SeqCst), 0);
        assert_eq!(PRE_WARM_TICKS.load(Ordering::SeqCst), 0);
        assert!(!PRE_WARM_DONE.load(Ordering::SeqCst));
        assert_eq!(POST_WARM_ORIGIN_X.load(Ordering::SeqCst), i32::MIN);
        assert_eq!(POST_WARM_ORIGIN_Y.load(Ordering::SeqCst), i32::MIN);
        assert_eq!(POST_WARM_ORIGIN_Z.load(Ordering::SeqCst), i32::MIN);
        assert!(PRE_BLOCKS_SNAPSHOT.lock().unwrap().is_none());
        assert!(post_warm_origin().is_none());
    }
}
