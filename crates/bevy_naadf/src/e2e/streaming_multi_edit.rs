//! `--gate streaming-multi-edit` e2e gate.
//!
//! streaming-edit-mousepaint orchestration **pivot phase** ("hardened gate")
//! per `docs/orchestrate/streaming-edit-mousepaint/01b-pivot-handoff.md`.
//!
//! ## Why this gate exists (pivot)
//!
//! Phase 1's `streaming-mouse-pick` gate catches **one** failure mode —
//! `ray_traversal` returns `None` on first click over un-edited streaming
//! terrain — and saves a single before/after pair. The user ran independent
//! manual QA on the live binary and reported a **qualitatively broader**
//! symptom that the single-edit gate cannot discriminate:
//!
//! > "edits made with mouse cursor malform chunks around them, while leaving
//! >  approximately half of the correct imprint"
//!
//! > "first brush erases a neat big cube, then multiple spheres and cube edits
//! >  must cleanly land and i eyeball it"
//!
//! Phase 1's gate's pre/post delta of ≈5.4 cannot tell apart "no brush"
//! (PRE-FIX) from "half-imprint + neighbor damage" (still PRE-FIX, different
//! manifestation). A fix that only partially worked could PASS Phase 1's
//! gate. The user wants visual eyeballing of a multi-edit sequence.
//!
//! ## What the gate does
//!
//! Inherits `streaming-edit`'s walkback + birdseye pre-warm (so we land at a
//! cold-started, settled residency state with the camera looking DOWN at the
//! spawn-area terrain). At `OasisApplyEdit` the gate's Update system fires a
//! **multi-edit sequence** against `WorldData` in a single tick:
//!
//! 1. **First brush** — `cube_brush` with `is_erase = true`, radius ≈ 24,
//!    centred at the spawn pose. "Erases a neat big cube" of terrain.
//! 2. **Multi-sphere edits** — three `sphere_brush` calls at small offsets
//!    around the cleared cube, radius 10, type 1 (non-erase). The sphere
//!    classifier produces a mix of `Inside` and `Mixed` chunks per call;
//!    the gate observes their distinct behaviours.
//! 3. **Multi-cube edits** — three `cube_brush` calls at further offsets,
//!    radius 10, type 2 (non-erase). The cube classifier uses Chebyshev
//!    distance; at radius 10 essentially all touched chunks are `Mixed`
//!    (`r_inside = max(0, r - 16) = 0` → no `Inside` chunks).
//!
//! After the sequence, the driver waits `OASIS_POST_EDIT_WAIT_FRAMES = 300`
//! ticks for TAA/GI to converge over the new geometry, then captures the
//! final framebuffer. The pre-edit + post-edit PNGs are saved unconditionally
//! to `target/e2e-screenshots/streaming-multi-edit/{initial,final}.png` for
//! the user to eyeball.
//!
//! ## Pass/fail (diagnostic only this phase)
//!
//! Per the pivot brief ("user explicitly chose initial + final ONLY; visual
//! check; do NOT calibrate a threshold for fix-validation in this phase"):
//!
//! - **PASS:** the gate's Update system fires the full edit sequence + both
//!   PNGs land on disk. Diagnostic per-edit counters are surfaced (mean
//!   per-pixel delta, full-frame + central rect). NO mean-delta floor is
//!   asserted this phase.
//! - **FAIL:** missing `WorldData` / `Camera` at `OasisApplyEdit` (install
//!   path failed) OR missing PNG capture (driver failure).
//!
//! Phase B (the fix dispatch) calibrates a threshold against the
//! user-confirmed pre-fix captures.
//!
//! ## Edit-write pipeline diagnosis (load-bearing — see docs/.../03-gate-hardening.md)
//!
//! The user's manual-QA symptom maps to a **write-path bug** distinct from
//! Phase 1's `ray_traversal`-returns-None framing:
//!
//! Under streaming the CPU mirror is sparse by design (per W2 R26 page-table
//! design; see `streaming-edit-w2/03-design.md` § 0). `set_voxels_batch`
//! (`world/data.rs:764-1218`) handles a mixed-chunk edit by:
//!
//! 1. Setting `chunk_idx_flat = 0usize` under streaming (line 857-864 —
//!    "meaningless under streaming, ignored by inner loop").
//! 2. Calling `build_chunk_edit_window_from_world(chunks_cpu, blocks_cpu,
//!    voxels_cpu, chunk_idx=0)` to reconstruct the chunk's PRE-EDIT 2048-u32
//!    voxel window (line 894-899).
//! 3. Overlaying the brushed voxels (line 901-905).
//! 4. Writing back via `apply_block_change` + `apply_voxel_change` GPU
//!    dispatches.
//!
//! **The bug:** under streaming `chunks_cpu` is empty (the brush write path
//! never populates it for mixed-chunk edits per the W2 contract). Step (2)
//! reads `chunks_cpu[0]` which is either nonexistent or empty (state 0) →
//! `build_chunk_edit_window_from_world` returns an **all-zero 2048-u32
//! window**. Step (3) overlays brush voxels on top of zeros. Step (4) writes
//! the result: **the chunk's non-brushed voxels get wiped to empty** while
//! the brush voxels stamp correctly.
//!
//! Result: the user sees the brush voxels (the "half-correct imprint") on a
//! background of suddenly-empty chunks (the "malformed neighbors"). This is
//! a different problem from Phase 1's framing (which addressed the READ
//! path via `ray_traversal`).
//!
//! ## Edits for which chunks does this hit?
//!
//! - **Inside chunks** (radius ≥ 16 cube, or radius > 13 sphere) →
//!   `set_chunks_uniform_batch` path. Writes `UniformFull(ty)` directly to
//!   `chunks_cpu[ci]` (sparse lazy-extend); no rebuild needed. **Lands
//!   cleanly.**
//! - **Mixed chunks** (brush boundary chunks; all chunks for small brushes)
//!   → `set_voxels_batch` path. Reads `chunks_cpu[0] = empty` → rebuilds the
//!   chunk as all-empty + brush. **Wipes existing terrain in the chunk.**
//!
//! The multi-edit sequence exposes both classes. The erase-big-cube brush at
//! radius 24 produces some inside-chunks (`r - 16 = 8 > 0`); the radius-10
//! sphere/cube edits produce mostly mixed chunks. The user's "approximately
//! half of the correct imprint" is consistent: inside-chunks fill correctly
//! (a contiguous patch), mixed-chunks at boundary partially wipe.
//!
//! ## Direct brush calls vs `pick_and_dispatch_brush` (decision)
//!
//! The pivot brief asks for "production-code parity (call
//! `editor::pick_and_dispatch_brush`)". Pre-fix, `pick_and_dispatch_brush`
//! returns `EditDispatchResult { brush_fired: false }` on a first synthetic
//! click because `ray_traversal -> None` (Phase 1's diagnosis at line 545-547
//! of `world/data.rs`). **Driving 7 mouse-pick calls would land ZERO edits;
//! the final capture would be visually identical to the initial.** The user
//! would not see the "half-imprint + neighbor damage" symptom they reported.
//!
//! To repro the symptom the user wants to eyeball, the gate calls the brush
//! functions DIRECTLY (`cube_brush` / `sphere_brush`) at synthesised world
//! voxel positions. This is the same production code-path as `pick_and_
//! dispatch_brush` minus the `ray_traversal` cursor lookup. Mirrors
//! `streaming-edit`'s direct `cube_brush` call (`streaming_edit.rs:471`) and
//! `oasis-edit-visual`'s direct `sphere_brush` call (`oasis_edit_visual.rs:282`).
//!
//! Surfaced as a side-note in `03-gate-hardening.md`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use bevy::math::Vec3;
use bevy::prelude::*;

use crate::e2e::framebuffer::{Framebuffer, Rect};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// PNG output directory under the workspace.
pub const STREAMING_MULTI_EDIT_SCREENSHOT_DIR: &str =
    "target/e2e-screenshots/streaming-multi-edit";

/// Filename for the pre-edit framebuffer capture (initial state).
pub const STREAMING_MULTI_EDIT_INITIAL_PNG: &str = "streaming_multi_edit_initial.png";

/// Filename for the post-edit-sequence framebuffer capture (final state).
pub const STREAMING_MULTI_EDIT_FINAL_PNG: &str = "streaming_multi_edit_final.png";

/// Central diff rect — mirror of `streaming_mouse_pick::STREAMING_MOUSE_PICK_DIFF_RECT_FRACS`.
/// 30%×30% region centred on the framebuffer. The multi-edit sequence's brushes
/// land at world coords around `(2048, sea_level+32, 2048)` which projects to
/// the framebuffer centre from the birdseye pose.
pub const STREAMING_MULTI_EDIT_DIFF_RECT_FRACS: (f32, f32, f32, f32) =
    (0.30, 0.30, 0.70, 0.70);

/// First brush: "erases a neat big cube" — Chebyshev cube, radius 24 voxels
/// (= 48-voxel-edge cube). At this radius `r_inside = r - 16 = 8 > 0`, so
/// the cube's central chunks classify as `Inside` and route through
/// `set_chunks_uniform_batch` (which writes EMPTY chunk state); the boundary
/// chunks classify as `Mixed` and route through `set_voxels_batch` (which
/// triggers the rebuild-from-empty-mirror bug; see module docs).
pub const STREAMING_MULTI_EDIT_ERASE_RADIUS: f32 = 24.0;

/// Sphere brush radius for the multi-sphere edits. At radius 10, no chunks
/// classify as `Inside` (`r_inside = max(0, 10 - 12.99) = 0`); every touched
/// chunk is `Mixed`. **This is the load-bearing case for exposing the
/// mixed-chunk wipe symptom** — pure mixed-chunk edits with no
/// `set_chunks_uniform_batch` fast-path to mask the bug.
pub const STREAMING_MULTI_EDIT_SPHERE_RADIUS: f32 = 10.0;

/// Cube brush radius for the multi-cube edits. Same `Inside`-free regime as
/// sphere radius 10 (`r_inside = max(0, 10 - 16) = 0`).
pub const STREAMING_MULTI_EDIT_CUBE_RADIUS: f32 = 10.0;

/// Brush voxel type for the sphere edits (non-empty palette index 1).
pub const STREAMING_MULTI_EDIT_SPHERE_TYPE: u16 = 1;

/// Brush voxel type for the cube edits (distinct palette index 2 so a fix
/// that distinguishes per-brush state can be confirmed by colour).
pub const STREAMING_MULTI_EDIT_CUBE_TYPE: u16 = 2;

// ---------------------------------------------------------------------------
// Latches
// ---------------------------------------------------------------------------

/// One-shot — set by [`apply_multi_edit_and_capture`] the first time it sees
/// `phase == OasisApplyEdit`. Prevents the brush sequence from firing
/// repeatedly across subsequent ticks of the same phase.
static MULTI_EDIT_FIRED: AtomicBool = AtomicBool::new(false);

/// Initial-state PNG saved latch.
static INITIAL_PNG_SAVED: AtomicBool = AtomicBool::new(false);

/// Final-state PNG saved latch.
static FINAL_PNG_SAVED: AtomicBool = AtomicBool::new(false);

/// Reset every latch. Called from [`apply_streaming_multi_edit_defaults`]
/// so re-invocations within the same process get a fresh slate.
pub fn reset_multi_edit_latches() {
    MULTI_EDIT_FIRED.store(false, Ordering::SeqCst);
    INITIAL_PNG_SAVED.store(false, Ordering::SeqCst);
    FINAL_PNG_SAVED.store(false, Ordering::SeqCst);
}

// ---------------------------------------------------------------------------
// Defaults overlay
// ---------------------------------------------------------------------------

/// Apply the streaming-multi-edit gate's defaults onto `args`. Layers on top
/// of `streaming-edit`'s defaults (which themselves layer on `streaming-window`
/// — preset install + camera pin + walkback pre-warm), then flips
/// `streaming_edit_mode = false` and `streaming_multi_edit_mode = true` to
/// swap the gate's brush trigger from `streaming-edit`'s single direct
/// `cube_brush` call to this gate's multi-edit sequence.
pub fn apply_streaming_multi_edit_defaults(args: &mut crate::AppArgs) {
    super::streaming_edit::apply_streaming_edit_defaults(args);
    args.streaming_edit_mode = false;
    args.streaming_multi_edit_mode = true;
    reset_multi_edit_latches();
    println!(
        "e2e_render --gate streaming-multi-edit: layered on streaming-edit defaults, \
         flipped streaming_edit_mode → false + streaming_multi_edit_mode → true; \
         walkback + birdseye pre-warm inherited (camera at spawn looking DOWN); \
         pre-fix captures: initial state at `OasisDrainBefore`, final state at \
         `OasisDrainAfter`. The edit sequence at `OasisApplyEdit` is: \
         (1) erase cube radius {STREAMING_MULTI_EDIT_ERASE_RADIUS} at spawn, \
         (2) 3× place-sphere radius {STREAMING_MULTI_EDIT_SPHERE_RADIUS} type {STREAMING_MULTI_EDIT_SPHERE_TYPE} at offsets, \
         (3) 3× place-cube radius {STREAMING_MULTI_EDIT_CUBE_RADIUS} type {STREAMING_MULTI_EDIT_CUBE_TYPE} at further offsets. \
         Pass/fail is diagnostic-only (PASS iff both PNGs land on disk); the \
         user visually verifies the captures show the manual-QA symptom \
         (partial imprint + neighbor wipe on mixed chunks) before any fix \
         work resumes."
    );
}

// ---------------------------------------------------------------------------
// Brush sequence
// ---------------------------------------------------------------------------

/// World-space brush positions for the multi-edit sequence. All offsets are
/// in voxels from the spawn pose `(2048, sea_level+32, 2048)`. The Y
/// component is set per-brush from `args.sea_level`.
///
/// **Layout (top-down view from the birdseye camera):**
/// ```text
///     -32          0          +32
///   +-------+-------+-------+
/// -32| cube3 |sphere2|       |
///   +-------+-------+-------+
///   0|       | erase |sphere1|
///   +-------+-------+-------+
/// +32| cube2 |cube1  |sphere3|
///   +-------+-------+-------+
/// ```
///
/// The erase-cube at radius 24 wipes the central 48³-voxel region;
/// individual sphere/cube edits at radius 10 land at the named offsets
/// adjacent to it. From the birdseye camera the sequence forms a
/// visually-distinguishable spread of brush stamps the user can eyeball.
fn brush_positions(sea_level: f32) -> Vec<(BrushKind, Vec3, f32, u16, bool)> {
    let cx = (crate::WORLD_SIZE_IN_VOXELS.x as f32) * 0.5;
    let cz = (crate::WORLD_SIZE_IN_VOXELS.z as f32) * 0.5;
    let cy = sea_level + 32.0;
    let centre = Vec3::new(cx, cy, cz);
    vec![
        // (1) Erase-cube — large radius at centre.
        (
            BrushKind::Cube,
            centre,
            STREAMING_MULTI_EDIT_ERASE_RADIUS,
            0, // type ignored when is_erase=true
            true,
        ),
        // (2a-c) Multi-sphere place.
        (
            BrushKind::Sphere,
            centre + Vec3::new(32.0, 0.0, 0.0),
            STREAMING_MULTI_EDIT_SPHERE_RADIUS,
            STREAMING_MULTI_EDIT_SPHERE_TYPE,
            false,
        ),
        (
            BrushKind::Sphere,
            centre + Vec3::new(0.0, 0.0, -32.0),
            STREAMING_MULTI_EDIT_SPHERE_RADIUS,
            STREAMING_MULTI_EDIT_SPHERE_TYPE,
            false,
        ),
        (
            BrushKind::Sphere,
            centre + Vec3::new(32.0, 0.0, 32.0),
            STREAMING_MULTI_EDIT_SPHERE_RADIUS,
            STREAMING_MULTI_EDIT_SPHERE_TYPE,
            false,
        ),
        // (3a-c) Multi-cube place.
        (
            BrushKind::Cube,
            centre + Vec3::new(0.0, 0.0, 32.0),
            STREAMING_MULTI_EDIT_CUBE_RADIUS,
            STREAMING_MULTI_EDIT_CUBE_TYPE,
            false,
        ),
        (
            BrushKind::Cube,
            centre + Vec3::new(-32.0, 0.0, 32.0),
            STREAMING_MULTI_EDIT_CUBE_RADIUS,
            STREAMING_MULTI_EDIT_CUBE_TYPE,
            false,
        ),
        (
            BrushKind::Cube,
            centre + Vec3::new(-32.0, 0.0, -32.0),
            STREAMING_MULTI_EDIT_CUBE_RADIUS,
            STREAMING_MULTI_EDIT_CUBE_TYPE,
            false,
        ),
    ]
}

/// Which brush function to dispatch for each step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrushKind {
    Cube,
    Sphere,
}

/// Drive the full multi-edit sequence (erase-cube → 3× sphere → 3× cube)
/// against `world_data`. Each brush is called directly via
/// `editor::tools::{cube_brush,sphere_brush}` — same production code path
/// the editor's `apply_edit_tool` invokes, just with synthesised world
/// coords instead of an `apply_edit_tool` → `ray_traversal` cursor lookup.
fn drive_multi_edit_sequence(
    world_data: &mut crate::world::data::WorldData,
    residency: Option<&crate::streaming::Residency>,
    sea_level: f32,
) {
    let brushes = brush_positions(sea_level);
    println!(
        "e2e_render --streaming-multi-edit: driving {} brush calls. \
         Centre = ({:.1}, {:.1}, {:.1}); sea_level = {:.1}.",
        brushes.len(),
        (crate::WORLD_SIZE_IN_VOXELS.x as f32) * 0.5,
        sea_level + 32.0,
        (crate::WORLD_SIZE_IN_VOXELS.z as f32) * 0.5,
        sea_level,
    );
    let mut total_chunks_changed = 0usize;
    let mut total_blocks_changed = 0usize;
    let mut total_voxels_changed = 0usize;
    for (i, (kind, pos, radius, ty_raw, is_erase)) in brushes.iter().enumerate() {
        let ty = crate::voxel::VoxelTypeId(*ty_raw);
        let v_before = world_data.voxels_cpu.len();
        let b_before = world_data.blocks_cpu.len();
        let c_before = world_data.chunks_cpu.len();
        let p_before = world_data.pending_edits.batches.len();
        match kind {
            BrushKind::Cube => crate::editor::tools::cube_brush(
                world_data, *pos, *radius, ty, *is_erase, residency,
            ),
            BrushKind::Sphere => crate::editor::tools::sphere_brush(
                world_data, *pos, *radius, ty, *is_erase, residency,
            ),
        }
        let v_after = world_data.voxels_cpu.len();
        let b_after = world_data.blocks_cpu.len();
        let c_after = world_data.chunks_cpu.len();
        let _p_after = world_data.pending_edits.batches.len();
        let chunks_changed: usize = world_data.pending_edits.batches[p_before..]
            .iter()
            .map(|b| b.changed_chunks.len())
            .sum();
        let blocks_changed: usize = world_data.pending_edits.batches[p_before..]
            .iter()
            .map(|b| b.changed_blocks.len() / 65)
            .sum();
        let voxels_changed: usize = world_data.pending_edits.batches[p_before..]
            .iter()
            .map(|b| b.changed_voxels.len() / 33)
            .sum();
        total_chunks_changed += chunks_changed;
        total_blocks_changed += blocks_changed;
        total_voxels_changed += voxels_changed;
        println!(
            "  edit[{i}] {kind:?} pos=({:.1},{:.1},{:.1}) r={:.1} ty={} erase={} \
             → +{chunks_changed} chunks, +{blocks_changed} blocks, +{voxels_changed} voxels; \
             voxels_cpu {v_before}→{v_after} (+{}), blocks_cpu {b_before}→{b_after} (+{}), \
             chunks_cpu {c_before}→{c_after} (+{})",
            pos.x, pos.y, pos.z, radius, ty_raw, is_erase,
            v_after.saturating_sub(v_before),
            b_after.saturating_sub(b_before),
            c_after.saturating_sub(c_before),
        );
    }
    println!(
        "e2e_render --streaming-multi-edit: sequence DONE — \
         total_chunks_changed={total_chunks_changed}, \
         total_blocks_changed={total_blocks_changed}, \
         total_voxels_changed={total_voxels_changed}."
    );
}

// ---------------------------------------------------------------------------
// Update system — fires the multi-edit sequence at OasisApplyEdit
// ---------------------------------------------------------------------------

/// `Update` system — fires the multi-edit sequence exactly once when the
/// driver enters `OasisApplyEdit` AND `streaming_multi_edit_mode = true`.
/// Also opportunistically saves the driver-stashed `OasisEditVisualState.
/// before` / `.after` framebuffers to this gate's PNG directory.
///
/// Mirrors `streaming_edit::apply_brush_and_request_post_snapshot`'s shape,
/// swapping the single direct `cube_brush` call for the multi-edit
/// sequence.
///
/// Wired via `add_e2e_systems` (`e2e/mod.rs`) only when
/// `args.streaming_multi_edit_mode`. Idempotent — `MULTI_EDIT_FIRED` gates
/// the one-shot behaviour.
pub fn apply_multi_edit_and_capture(
    args: Option<Res<crate::AppArgs>>,
    state: Option<Res<super::driver::E2eState>>,
    world_data: Option<ResMut<crate::world::data::WorldData>>,
    oasis: Option<Res<super::oasis_edit_visual::OasisEditVisualState>>,
    residency: Option<Res<crate::streaming::Residency>>,
) {
    let Some(args) = args else {
        return;
    };
    if !args.streaming_multi_edit_mode {
        return;
    }
    let Some(state) = state else {
        return;
    };
    use super::driver::E2ePhase;

    // (1) Fire the multi-edit sequence exactly once at OasisApplyEdit.
    if matches!(state.phase, E2ePhase::OasisApplyEdit)
        && !MULTI_EDIT_FIRED.load(Ordering::SeqCst)
    {
        if let Some(mut wd) = world_data {
            drive_multi_edit_sequence(&mut wd, residency.as_deref(), args.sea_level);
            MULTI_EDIT_FIRED.store(true, Ordering::SeqCst);
        } else {
            eprintln!(
                "e2e_render --streaming-multi-edit: WorldData resource missing at \
                 OasisApplyEdit — install path failed or was deferred past the \
                 warmup window. The post-App assertion will FAIL with `missing \
                 multi-edit fired` diagnostic."
            );
        }
    }

    // (2) Opportunistically save the driver's pre/post framebuffer stash to
    //     this gate's PNG directory.
    if let Some(oasis_state) = oasis {
        if !INITIAL_PNG_SAVED.swap(true, Ordering::SeqCst) {
            if let Some(fb) = oasis_state.before.as_ref() {
                save_streaming_multi_edit_screenshot(fb, STREAMING_MULTI_EDIT_INITIAL_PNG);
            } else {
                INITIAL_PNG_SAVED.store(false, Ordering::SeqCst);
            }
        }
        if !FINAL_PNG_SAVED.swap(true, Ordering::SeqCst) {
            if let Some(fb) = oasis_state.after.as_ref() {
                save_streaming_multi_edit_screenshot(fb, STREAMING_MULTI_EDIT_FINAL_PNG);
            } else {
                FINAL_PNG_SAVED.store(false, Ordering::SeqCst);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// PNG saver
// ---------------------------------------------------------------------------

fn save_streaming_multi_edit_screenshot(fb: &Framebuffer, filename: &str) {
    let dir = Path::new(STREAMING_MULTI_EDIT_SCREENSHOT_DIR);
    if let Err(e) = std::fs::create_dir_all(dir) {
        eprintln!(
            "e2e_render --streaming-multi-edit: mkdir {} failed: {e}",
            dir.display()
        );
    }
    let path = dir.join(filename);
    match fb.save_png(&path) {
        Ok(()) => println!(
            "e2e_render --streaming-multi-edit: screenshot saved to {}",
            path.display()
        ),
        Err(e) => eprintln!(
            "e2e_render --streaming-multi-edit: {filename} save failed: {e}"
        ),
    }
}

// ---------------------------------------------------------------------------
// Post-App assertion — diagnostic only this phase
// ---------------------------------------------------------------------------

/// Post-App assertion. **PASS criterion is structural this phase** (per the
/// pivot brief): the gate's Update system fired the edit sequence and both
/// PNGs landed on disk. Diagnostic per-pixel deltas are surfaced for the
/// user to eyeball alongside the PNGs.
///
/// Phase B (the fix dispatch) will calibrate a mean-delta floor against the
/// user-confirmed pre-fix captures.
pub fn assert_streaming_multi_edit() -> Result<String, String> {
    // Structural: did the edit sequence actually fire? (If
    // `MULTI_EDIT_FIRED == false` at this point the driver never reached
    // `OasisApplyEdit` or the `WorldData` resource was missing.)
    if !MULTI_EDIT_FIRED.load(Ordering::SeqCst) {
        return Err(format!(
            "streaming-multi-edit gate FAIL — the gate's Update system never \
             fired the multi-edit sequence. Possible causes: driver did not \
             reach OasisApplyEdit (pre-warm timeout / cold-start drain \
             insufficient), or `WorldData` resource missing at that phase. \
             Inspect the gate logs for the 'WorldData resource missing' \
             diagnostic.",
        ));
    }

    let initial_path = Path::new(STREAMING_MULTI_EDIT_SCREENSHOT_DIR)
        .join(STREAMING_MULTI_EDIT_INITIAL_PNG);
    let final_path = Path::new(STREAMING_MULTI_EDIT_SCREENSHOT_DIR)
        .join(STREAMING_MULTI_EDIT_FINAL_PNG);

    let initial = load_png_as_framebuffer(&initial_path).map_err(|e| {
        format!(
            "streaming-multi-edit gate FAIL — could not load initial PNG at {}: {e}",
            initial_path.display()
        )
    })?;
    let final_fb = load_png_as_framebuffer(&final_path).map_err(|e| {
        format!(
            "streaming-multi-edit gate FAIL — could not load final PNG at {}: {e}",
            final_path.display()
        )
    })?;

    if initial.width() != final_fb.width() || initial.height() != final_fb.height() {
        return Err(format!(
            "streaming-multi-edit gate FAIL — pre {}x{} vs post {}x{} framebuffer \
             dimensions mismatch.",
            initial.width(),
            initial.height(),
            final_fb.width(),
            final_fb.height()
        ));
    }

    // Diagnostic deltas — no pass/fail threshold this phase.
    let (fx0, fy0, fx1, fy1) = STREAMING_MULTI_EDIT_DIFF_RECT_FRACS;
    let rect = Rect::from_fractional(&final_fb, fx0, fy0, fx1, fy1);
    let rect_delta = region_mean_pixel_delta(&initial, &final_fb, rect);
    let full_delta = initial.mean_pixel_delta(&final_fb);

    Ok(format!(
        "streaming-multi-edit gate PASS — edit sequence fired and both captures \
         landed on disk. \
         rect=({},{},{},{}) frac=({:.2},{:.2},{:.2},{:.2}); \
         rect mean per-pixel RGB Δ={rect_delta:.2}; \
         full-frame mean per-pixel RGB Δ={full_delta:.2}. \
         (Diagnostic only; no threshold enforced this phase per the pivot \
         brief — the USER eyeballs the captures.) \
         Captures: {} and {}.",
        rect.x0, rect.y0, rect.x1, rect.y1, fx0, fy0, fx1, fy1,
        initial_path.display(),
        final_path.display(),
    ))
}

/// Load a saved PNG back as a `Framebuffer`. Mirror of
/// `streaming_mouse_pick::load_png_as_framebuffer`.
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

/// Mean per-pixel RGB delta over `rect`. Mirror of
/// `streaming_mouse_pick::region_mean_pixel_delta`.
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
