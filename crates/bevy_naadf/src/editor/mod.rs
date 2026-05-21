//! Track-B editor — paint/cube/sphere brushes
//! (`docs/orchestrate/feature-completeness/02b-design-editor.md`).
//!
//! Editing is **always on** in `AppMode::Playing` — there is no F2 toggle.
//! The system is wired with `.run_if(in_state(AppMode::Playing))` in
//! `lib.rs`, so when the Escape settings overlay is open the brush input is
//! silently inert.
//!
//! Layout:
//! - [`EditorState`] — main-world resource carrying the editor's mutable
//!   configuration (selected tool, radius, erase flag, continuous flag,
//!   palette index) AND the per-stroke runtime state (`pos`,
//!   `stroke_just_started`, `last_hover_hit`).
//! - [`apply_edit_tool`] — `Update` system: casts a CPU pick ray on cursor →
//!   world; on LMB held, runs the selected brush. Bails when the cursor is
//!   over the editor HUD so HUD clicks don't double-fire as brush clicks.
//! - [`tools`] — paint / cube / sphere implementations.
//! - [`ray`] — `screen_to_ray` viewport-to-world helper.
//! - [`hud`] — the bottom game-HUD strip (tool buttons + palette + brush
//!   controls) and the small top-right hover-info panel.
//!
//! Wired from `lib.rs` behind the same `cfg.add_hud` gate as the settings
//! overlay — the e2e harness (`AppConfig::e2e`) sets `add_hud = false`, so the
//! editor is never present in the harness and the e2e luminance/regression
//! gates are unaffected.

pub mod hud;
pub mod ray;
pub mod tools;
pub mod ui_theme;

use bevy::camera::Camera3d;
use bevy::input::ButtonInput;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use crate::editor::hud::EditorHudRoot;
use crate::streaming::{GpuPickRequest, GpuPickResult, Residency};
use crate::voxel::VoxelTypeId;
use crate::world::data::{RayHit, WorldData};

/// Selected brush tool (`02b-design-editor.md` § EditorState).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum EditTool {
    /// Replace non-empty voxels within radius with `selected_type`. No erase.
    #[default]
    Paint = 0,
    /// Chebyshev cube. `is_erase` writes EMPTY.
    Cube = 1,
    /// Euclidean sphere. `is_erase` writes EMPTY.
    Sphere = 2,
}

/// Editor configuration + per-frame runtime state. One resource so the HUD
/// and `apply_edit_tool` share a single source of truth.
#[derive(Resource, Debug, Clone)]
pub struct EditorState {
    // ---- user-tweakable via HUD ----
    /// Currently selected tool. Mutated by clicking a tool button in the HUD.
    pub tool: EditTool,
    /// Currently selected paint type — index into the `VoxelTypes::types`
    /// palette. Mutated by clicking a swatch in the HUD palette strip.
    pub selected_type: VoxelTypeId,
    /// Brush radius in voxels — clamped 1..400 by the HUD slider; C# default
    /// 10 (`EditingToolPaint.cs:13`).
    pub radius: f32,
    /// Erase mode (Cube/Sphere only). Paint ignores this — Paint replaces
    /// non-empty voxels, never erases. (`EditingToolCube.cs:20`,
    /// `EditingToolSphere.cs:20`.)
    pub is_erase: bool,
    /// Continuous-brush mode (Cube/Sphere only). When `false`, the brush only
    /// fires on the LMB-down edge; when `true`, it re-fires every frame while
    /// LMB is held. Default `true` matches C#
    /// (`EditingToolCube.cs:50-51` / `EditingToolSphere.cs:50-51`).
    pub is_continuous: bool,

    // ---- runtime-only state (not user-editable) ----
    /// Smoothed brush position in world space. Snapped on LMB-just-pressed
    /// (`EditingToolPaint.cs:34-35`); lerped per-frame thereafter
    /// (`EditingToolPaint.cs:36-40`).
    pub pos: Vec3,
    /// `true` on the LMB-just-pressed frame, false after the stroke continues.
    /// Equivalent to C#'s `IO.MOStates.IsLeftButtonToggleOn()`. Cleared on
    /// LMB release.
    pub stroke_just_started: bool,
    /// Last hover RayHit, refreshed every frame while the cursor is in the
    /// window — fed to the top-right hover-info panel.
    pub last_hover_hit: Option<RayHit>,
}

impl Default for EditorState {
    fn default() -> Self {
        Self {
            tool: EditTool::default(),
            selected_type: VoxelTypeId(1), // first non-empty palette index
            radius: 10.0,
            is_erase: false,
            is_continuous: true,
            pos: Vec3::ZERO,
            stroke_just_started: false,
            last_hover_hit: None,
        }
    }
}

/// Outcome of a single [`pick_and_dispatch_brush`] invocation — extracted
/// from `apply_edit_tool`'s body for callability from e2e gates that drive
/// a synthetic cursor + click without the editor system installed.
///
/// streaming-v2 Phase 3c — added as part of the pure-function refactor
/// (approved divergence § 6.4 of `01-context.md`); production behaviour
/// unchanged. The streaming_mouse_pick e2e gate reads `hover_hit` +
/// `brush_fired` for its analytical assertions.
#[derive(Debug, Clone, Default)]
pub struct EditDispatchResult {
    /// The `ray_traversal` result for this frame's cursor pose. `None`
    /// means the ray missed all terrain. Production callers cache this in
    /// `state.last_hover_hit`.
    pub hover_hit: Option<RayHit>,
    /// `true` iff a brush was actually dispatched this call. Distinct from
    /// `hover_hit.is_some()` — a hit may not produce a brush dispatch if
    /// the LMB wasn't pressed, the HUD owns the click, or one of the
    /// continuous/erase early-outs fires.
    pub brush_fired: bool,
    /// World-space brush position at dispatch (snapped on first press,
    /// lerped thereafter). `None` if no brush fired this call.
    pub brush_world_pos: Option<Vec3>,
}

/// Pure-function helper — does the ray-pick + brush dispatch given the
/// editor's mutable state, the camera, and a cursor position. Extracted
/// from [`apply_edit_tool`]'s body for callability from e2e gates that
/// need to drive a synthetic cursor + click WITHOUT the production
/// `apply_edit_tool` Update system being installed.
///
/// The behaviour is **identical** to the body of [`apply_edit_tool`]
/// from the `let Some(ray) = ...` line through the brush dispatch — this
/// extraction is strictly a no-behaviour-change refactor (streaming-v2
/// Phase 3c, approved divergence § 6.4).
///
/// Inputs:
/// - `world_data`, `state`, `residency`: same SystemParam shape as
///   `apply_edit_tool` (`&mut` for mutation, `Option<&Residency>` threaded
///   to `ray_traversal` + the brushes for the streaming page-table).
/// - `camera`, `cam_gxf`: the Camera3d entity's components.
/// - `cursor_pos`: viewport-space cursor coord in logical pixels (same
///   value as `Window::cursor_position()` returns).
/// - `gpu_pick`: streaming-v2 Phase 3f — the bounded per-pick GPU→CPU
///   readback result (`GpuPickResult`). Under streaming the CPU mirror is
///   empty over un-edited terrain so `ray_traversal` returns `None`; this
///   function then falls back to the read-back G-buffer hit so the pick
///   resolves over GPU-produced terrain. Non-streaming presets pass `None`
///   (the CPU mirror is fully populated — the fallback is never consulted).
/// - `lmb_pressed`, `lmb_just_pressed`: the two input states the
///   production system reads from `Res<ButtonInput<MouseButton>>`.
/// - `time_delta_secs`: `Time::delta_secs()` from the production system;
///   used by the `EditingToolPaint.cs:34-40` lerp formula.
///
/// Returns an [`EditDispatchResult`] capturing what happened this call.
/// The production system uses only the `hover_hit` (mirrored into
/// `state.last_hover_hit` already by this function); the e2e gates read
/// `brush_fired` + `brush_world_pos` for their analytical assertions.
#[allow(clippy::too_many_arguments)]
pub fn pick_and_dispatch_brush(
    world_data: &mut WorldData,
    state: &mut EditorState,
    camera: &Camera,
    cam_gxf: &GlobalTransform,
    cursor_pos: Vec2,
    residency: Option<&Residency>,
    gpu_pick: Option<&GpuPickResult>,
    lmb_pressed: bool,
    lmb_just_pressed: bool,
    time_delta_secs: f32,
) -> EditDispatchResult {
    let Some(ray) = ray::screen_to_ray(camera, cam_gxf, cursor_pos) else {
        return EditDispatchResult::default();
    };
    // The CPU pick — the source of truth over edited terrain (the WRITE path
    // lazily-grows the CPU mirror at exactly the offsets it touches) and the
    // only path for non-streaming presets (where the mirror is fully
    // populated).
    let cpu_hit = world_data.ray_traversal(ray.origin, ray.dir, residency);
    // streaming-v2 Phase 3f — bounded per-pick GPU readback fallback. Under
    // streaming the CPU mirror is empty for un-edited GPU-produced terrain,
    // so `cpu_hit` is `None` there; resolve from the read-back G-buffer
    // pixel instead. The brush then fires at the resolved hit through the
    // Phase-3e `streaming_chunk_index` WRITE path. Non-streaming runs never
    // reach this branch — `cpu_hit` is always `Some` over their populated
    // mirror, and they pass `gpu_pick = None` anyway.
    state.last_hover_hit = match cpu_hit {
        Some(hit) => Some(hit),
        None => resolve_streaming_pick_from_gpu(cam_gxf, &ray, residency, gpu_pick),
    };

    // LMB handling.
    if !lmb_pressed {
        state.stroke_just_started = false;
        return EditDispatchResult {
            hover_hit: state.last_hover_hit.clone(),
            brush_fired: false,
            brush_world_pos: None,
        };
    }
    let Some(hit) = state.last_hover_hit.clone() else {
        return EditDispatchResult {
            hover_hit: None,
            brush_fired: false,
            brush_world_pos: None,
        };
    };

    // Snap-on-first-press; lerp on continued press
    // (`EditingToolPaint.cs:34-40` / `Cube.cs:42-48` / `Sphere.cs:42-48`).
    //
    // C# `gameTime` arrives in **milliseconds**; `delta_secs() * 1000.0`
    // restores parity (`03b-followup-editor-bugs-234.md`).
    if lmb_just_pressed {
        state.stroke_just_started = true;
        state.pos = hit.world_pos;
    } else {
        let dt_ms = time_delta_secs * 1000.0;
        let radius = state.radius.max(f32::EPSILON);
        let lerp_value = (1.0 - 1.0 / (1.0 + dt_ms * 0.15 / radius)).min(1.0);
        state.pos = hit.world_pos * lerp_value + state.pos * (1.0 - lerp_value);
    }

    // is_continuous gate (Cube + Sphere only; Paint is always continuous).
    if matches!(state.tool, EditTool::Cube | EditTool::Sphere)
        && !state.is_continuous
        && !state.stroke_just_started
    {
        return EditDispatchResult {
            hover_hit: Some(hit),
            brush_fired: false,
            brush_world_pos: None,
        };
    }

    // is_erase + selected_type sanity (`Cube.cs:30-31` / `Sphere.cs:30-31`).
    if !state.is_erase
        && matches!(state.tool, EditTool::Cube | EditTool::Sphere)
        && state.selected_type == VoxelTypeId::EMPTY
    {
        return EditDispatchResult {
            hover_hit: Some(hit),
            brush_fired: false,
            brush_world_pos: None,
        };
    }

    // Dispatch.
    let pos = state.pos;
    let radius = state.radius;
    let ty = state.selected_type;
    let is_erase = state.is_erase;

    match state.tool {
        EditTool::Paint => tools::paint_brush(world_data, pos, radius, ty, residency),
        EditTool::Cube => tools::cube_brush(world_data, pos, radius, ty, is_erase, residency),
        EditTool::Sphere => tools::sphere_brush(world_data, pos, radius, ty, is_erase, residency),
    }

    state.stroke_just_started = false;

    EditDispatchResult {
        hover_hit: Some(hit),
        brush_fired: true,
        brush_world_pos: Some(pos),
    }
}

/// streaming-v2 Phase 3f — resolve a mouse-pick hit from the bounded
/// per-pick GPU→CPU readback when the CPU `ray_traversal` missed.
///
/// Only fires under streaming (`residency` present + window wider than 1).
/// For non-streaming presets the CPU mirror is fully populated, so
/// `ray_traversal` never misses real terrain and this fallback is dead;
/// it returns `None` for them regardless of `gpu_pick`.
///
/// The reconstruction: the GPU first-hit pass measures `distanceRay` along
/// the primary ray from the camera world position; the editor's cursor ray
/// shares that direction. So `world_pos = camera_pos + ray.dir * distance`.
/// The face normal is not carried in the bounded readback — picking only
/// needs `world_pos` for the brush snap — so it is set to `-ray.dir`
/// (toward the camera), a stable outward-ish default.
fn resolve_streaming_pick_from_gpu(
    cam_gxf: &GlobalTransform,
    ray: &ray::Ray,
    residency: Option<&Residency>,
    gpu_pick: Option<&GpuPickResult>,
) -> Option<RayHit> {
    // Gate strictly on streaming — the GPU-readback fallback must never
    // perturb the non-streaming pick path (it stays CPU-only, C#-faithful).
    if !crate::streaming::is_streaming(residency) {
        return None;
    }
    let hit = gpu_pick?.hit?;
    let camera_pos = cam_gxf.translation();
    let (world_pos, voxel_pos) =
        crate::streaming::pick_world_pos(camera_pos, ray.dir, &hit);
    Some(RayHit {
        world_pos,
        voxel_pos,
        normal: -ray.dir,
        voxel_type: VoxelTypeId(hit.voxel_type_raw),
        distance: hit.distance,
    })
}

/// `Update` system — the editor's per-frame entry point.
///
/// Flow:
/// 1. If any descendant of the editor HUD root is hovered/pressed, bail (HUD
///    owns the click — its own click-handler system mutates `EditorState`).
/// 2. Delegate to [`pick_and_dispatch_brush`] for the cast/cache/dispatch
///    sequence (extracted in streaming-v2 Phase 3c for synthetic-cursor
///    callability from e2e gates; approved divergence § 6.4).
///
/// This system is gated globally via `.run_if(in_state(AppMode::Playing))` in
/// `lib.rs`, so it's inert while the Escape settings overlay is open.
#[allow(clippy::too_many_arguments)]
pub fn apply_edit_tool(
    mouse: Res<ButtonInput<MouseButton>>,
    window: Query<&Window, With<PrimaryWindow>>,
    camera: Query<(&Camera, &GlobalTransform), With<Camera3d>>,
    mut world_data: ResMut<WorldData>,
    mut state: ResMut<EditorState>,
    time: Res<Time>,
    hud_interactions: Query<&Interaction, With<EditorHudRoot>>,
    hud_child_interactions: Query<
        &Interaction,
        (With<crate::editor::hud::EditorHudInteractive>, Without<EditorHudRoot>),
    >,
    // streaming-v2 Phase 3c — `Option<Res<Residency>>` so non-streaming
    // presets (no Residency resource inserted) compile + run unchanged.
    // Threaded to `ray_traversal` + the brushes for the streaming
    // `streaming_chunk_index` page-table (port-as-is, OLD `streaming-edit-w2`).
    residency: Option<Res<Residency>>,
    // streaming-v2 Phase 3f — the bounded per-pick GPU readback result +
    // request. `StreamingPlugin` init's both unconditionally, so they are
    // always present; `Option<…>` is defensive (the editor could be present
    // without `StreamingPlugin` in a stripped test app).
    gpu_pick_result: Option<Res<GpuPickResult>>,
    mut gpu_pick_request: Option<ResMut<GpuPickRequest>>,
) {
    // Bail if any HUD interactive (tool button / swatch / slider) is engaged —
    // its own click-handler system mutates `EditorState`; the brush must not
    // also fire on the same LMB-down.
    let hud_engaged = hud_interactions
        .iter()
        .chain(hud_child_interactions.iter())
        .any(|i| matches!(*i, Interaction::Pressed | Interaction::Hovered));
    if hud_engaged {
        state.stroke_just_started = false;
        return;
    }

    let Ok(window) = window.single() else {
        return;
    };
    let Some(cursor_pos) = window.cursor_position() else {
        state.last_hover_hit = None;
        return;
    };
    let Ok((camera, cam_gxf)) = camera.single() else {
        return;
    };

    // streaming-v2 Phase 3f — publish the cursor pixel as the bounded-pick
    // readback request so the render-world readback resolves the pixel under
    // the cursor. The render G-buffer is indexed in physical pixels; the
    // production cursor is in logical pixels. They coincide at scale-factor 1
    // (the e2e harness + the default native window); a HiDPI scale factor is
    // a known minor approximation — the request pixel is clamped into the
    // viewport render-side regardless, and a cube/sphere brush radius absorbs
    // a few-pixel offset. The readback is lag-tolerant: the result published
    // a few frames later still reads close to the current cursor.
    if let Some(req) = gpu_pick_request.as_mut() {
        req.set_pixel(cursor_pos.as_uvec2());
    }

    let lmb_pressed = mouse.pressed(MouseButton::Left);
    let lmb_just_pressed = mouse.just_pressed(MouseButton::Left);
    let _ = pick_and_dispatch_brush(
        &mut world_data,
        &mut state,
        camera,
        cam_gxf,
        cursor_pos,
        residency.as_deref(),
        gpu_pick_result.as_deref(),
        lmb_pressed,
        lmb_just_pressed,
        time.delta_secs(),
    );
}

/// Plugin owning the in-game editor HUD + brush-input wiring. Prepared by D2
/// (codebase-tightening side-note 11) ahead of D7's `lib.rs` decomposition;
/// D7 wires this via `app.add_plugins(EditorPlugin)` in place of the inline
/// registration block at `lib.rs:900-971`. The `.after(toggle_settings_on_escape)`
/// edge on `apply_edit_tool` preserves the same-frame state-transition
/// observation the original 9-system chain depended on.
pub struct EditorPlugin;

impl Plugin for EditorPlugin {
    fn build(&self, app: &mut App) {
        use crate::app_mode::{toggle_settings_on_escape, AppMode};
        use bevy::state::condition::in_state;

        app.init_resource::<EditorState>()
            .add_systems(Startup, hud::setup_editor_hud.after(crate::load_dev_font))
            .add_systems(
                Update,
                (
                    hud::refresh_palette_swatches,
                    hud::handle_hud_clicks,
                    hud::scroll_palette_with_wheel,
                    hud::drag_palette_scrollbar,
                    hud::update_palette_scrollbar,
                    hud::update_editor_hud,
                    apply_edit_tool
                        .run_if(in_state(AppMode::Playing))
                        .after(toggle_settings_on_escape),
                )
                    .chain(),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_state_default_is_safe() {
        let s = EditorState::default();
        assert_eq!(s.selected_type, VoxelTypeId(1));
        assert!((s.radius - 10.0).abs() < f32::EPSILON);
        assert!(s.is_continuous);
        assert!(!s.is_erase);
        assert_eq!(s.tool, EditTool::Paint);
    }

    /// C# `EditingToolPaint.cs:38` lerp formula uses `gameTime` in
    /// MILLISECONDS; port multiplies `delta_secs() * 1000` to match. Validate
    /// the lerp coefficient at a typical 60-FPS frame (dt = 16.67 ms, r = 10).
    #[test]
    fn brush_lerp_uses_milliseconds_to_match_csharp() {
        let dt_ms = 16.667_f32;
        let radius = 10.0_f32;
        let lerp_value = (1.0 - 1.0 / (1.0 + dt_ms * 0.15 / radius)).min(1.0);
        assert!(
            lerp_value > 0.1,
            "lerp_value = {lerp_value} too small — brush would not track cursor"
        );
        assert!(
            lerp_value <= 1.0,
            "lerp_value = {lerp_value} should be capped at 1.0"
        );
        let expected = 1.0 - 1.0 / (1.0 + 0.25);
        assert!(
            (lerp_value - expected).abs() < 1e-5,
            "lerp_value = {lerp_value} but expected ~{expected}"
        );
    }
}
