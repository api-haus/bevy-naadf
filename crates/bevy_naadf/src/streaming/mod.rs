//! streaming-v2 — the streaming-residency machinery for
//! `GridPreset::ProceduralStreaming` (the infinite-world preset).
//!
//! Phase 3a scaffolds the module. The substance lands incrementally:
//!
//! - **3a (this PR)**: `Residency::is_streaming()` SSoT + the free
//!   `is_streaming(Option<&Residency>)` predicate; empty `StreamingPlugin`.
//!   The WGSL bind group + helper functions land alongside this in 3a (see
//!   `assets/shaders/world_data.wgsl` + `world_change.wgsl` + the
//!   `construction_world_layout` 9th binding).
//! - **3b**: the full `Residency` + `WindowedSlotMap` + `sliding_window` +
//!   `chunk_index` + `chunk_source` + `camera` + the `noise_dispatch` GPU
//!   producer chain + the `WorldDataSnapshot` resource scaffold; the
//!   `StreamingPlugin::build` populates with the streaming systems;
//!   `GridPreset::ProceduralStreaming` install path.
//! - **3c**: per-admission GPU→CPU readback into `WorldDataSnapshot`; editor
//!   brush plumbing + READ-side `WorldData` widening + the `streaming_mouse_pick`
//!   e2e gate.
//! - **3d**: WRITE-path snapshot consultation + remaining e2e gates.
//!
//! See `docs/orchestrate/streaming-v2/03-write-path-design.md` for the
//! Option-B WRITE-path design + the full 4-phase staging.

use bevy::prelude::*;

pub mod residency;

pub use residency::Residency;

/// streaming-v2 Phase 3a — Bevy plugin stub for the streaming-residency
/// machinery.
///
/// 3a registers nothing (empty `build`). 3b populates with:
///   - the `residency_driver` system (PreUpdate)
///   - extract systems (`ExtractSchedule`)
///   - per-admission render systems (`Render::Queue`)
///   - the `track_and_pin_camera` ordering hook
///   - the `WorldDataSnapshot` resource scaffold
///
/// Registered unconditionally from `lib.rs::build_app_with_args` after
/// `ConstructionPlugin`. The plugin is a no-op under non-streaming presets
/// (Default / Vox / Empty / WebSkybox) — the `Residency` resource only gets
/// inserted by `install_procedural_streaming_world` (3b), and every plugin
/// system that 3b adds will be gated on `Option<Res<Residency>>` or
/// `resource_exists::<Residency>`.
pub struct StreamingPlugin;

impl Plugin for StreamingPlugin {
    fn build(&self, _app: &mut App) {
        // 3a stub — nothing to register yet. See module docblock for the
        // 3b/3c/3d staging.
    }
}

/// streaming-v2 Phase 3a SSoT free fn — "is the streaming preset active?"
/// for `Option<&Residency>` callers.
///
/// Per approved divergence § 6.2 of `01-context.md` — replaces the old
/// branch's 4-6 inline copies of `residency.is_some_and(|r| r.window.capacity() > 1)`.
/// Two callable shapes (both equivalent):
///
/// ```ignore
/// // For `Option<Res<Residency>>` (the standard Bevy system-param shape):
/// let active = streaming::is_streaming(residency.as_deref());
///
/// // For `&Residency` (when the caller has already unwrapped):
/// let active = residency.is_streaming();
/// ```
///
/// The free fn here delegates to the method on [`Residency`]; consumers
/// pick whichever shape matches their borrow shape. Inlined at the call
/// site under release builds.
#[inline]
pub fn is_streaming(residency: Option<&Residency>) -> bool {
    residency.is_some_and(|r| r.is_streaming())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_fn_handles_none() {
        assert!(!is_streaming(None));
    }

    #[test]
    fn free_fn_matches_method() {
        let r = Residency::empty(4);
        assert_eq!(is_streaming(Some(&r)), r.is_streaming());

        let r = Residency::non_streaming();
        assert_eq!(is_streaming(Some(&r)), r.is_streaming());
    }
}
