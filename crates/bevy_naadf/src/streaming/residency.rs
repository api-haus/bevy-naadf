//! streaming-v2 Phase 3a — `Residency` stub.
//!
//! The full streaming-residency machinery (per-frame admissions, evictions,
//! sliding-window driver, GPU indirection upload) lands in Phase 3b alongside
//! the rest of the `streaming/*` module. Phase 3a only needs the *predicate*:
//! `Residency::is_streaming(&self) -> bool` — the SSoT consumed by every
//! editor / `WorldData` / e2e-gate call site that wants to ask "are we in
//! streaming mode?". Per approved divergence § 6.2 of `01-context.md`, we
//! land this SSoT BEFORE the consumer sites multiply (the old branch had 4-6
//! inline copies of `residency.is_some_and(|r| r.window.capacity() > 1)`).
//!
//! ## Phase-3a stub shape
//!
//! The 3a stub carries one field — `total_slots: u32` — which 3b will replace
//! with the full `WindowedSlotMap` window (per the old branch's
//! `streaming/windowed_slot_map.rs`). The predicate semantics stay identical:
//! `total_slots > 1` ↔ streaming preset active; `total_slots <= 1` ↔
//! non-streaming preset (Default / Vox / Empty / WebSkybox). The stub is
//! intentionally minimal: it carries enough state to implement
//! `is_streaming()` honestly without claiming any machinery 3b hasn't landed
//! yet.
//!
//! ## What 3b will change
//!
//! Phase 3b replaces this entire file with the full `Residency` from the old
//! `feat/streaming-world` branch (`streaming/residency.rs:55-1461`), which
//! defines:
//!
//! ```ignore
//! pub struct Residency {
//!     pub window: WindowedSlotMap,
//!     pub admissions_this_frame: Vec<(WorldSegmentPos, SlotIndex, u32)>,
//!     pub evictions_this_frame: Vec<SlotIndex>,
//!     // ... 6+ more fields ...
//! }
//! impl Residency {
//!     pub fn is_streaming(&self) -> bool { self.window.capacity() > 1 }
//! }
//! ```
//!
//! Phase 3a's predicate (`self.total_slots > 1`) is byte-equivalent to
//! 3b's (`self.window.capacity() > 1`) when 3b's `WindowedSlotMap` is sized
//! to the same total. Consumer sites added against this stub do NOT need
//! to change when 3b lands.

use bevy::prelude::*;

/// streaming-v2 Phase 3a stub — the residency table for the streaming
/// preset. See module docblock for the full shape that 3b will land.
///
/// Phase 3a only carries `total_slots` so `is_streaming` has honest state to
/// consult. Constructing a `Residency` requires picking a slot count —
/// `Residency::empty(max_segments_per_frame)` produces a residency sized for
/// the full window (= streaming-active); `Residency::non_streaming()` produces
/// a 1-slot stub (= non-streaming, edge case primarily for unit tests).
///
/// The streaming-install path (`voxel/grid.rs::install_procedural_streaming_world`,
/// lands in 3b) inserts a `Residency::empty(args.max_segments_per_frame)`
/// instance as a main-world resource. Every consumer reads via
/// `Option<Res<Residency>>` and routes through `streaming::is_streaming` (the
/// free fn in `mod.rs`) for the standard `is_some_and(...)` shape.
#[derive(Resource, Clone, Debug)]
pub struct Residency {
    /// Total slot count = window capacity. The streaming preset sets this to
    /// `WORLD_SIZE_IN_SEGMENTS.x * y * z = 512` (one slot per resident
    /// segment); non-streaming presets that for some reason want a `Residency`
    /// resource (currently none; placeholder) set it to 1. The predicate
    /// `is_streaming() = total_slots > 1` matches the old branch's
    /// `window.capacity() > 1` shape exactly.
    pub total_slots: u32,
}

impl Residency {
    /// Build a residency sized for the streaming window (= streaming active).
    ///
    /// `_max_segments_per_frame` is the CLI knob from `AppArgs` — currently
    /// unused by the 3a stub (no admissions queue yet); 3b consumes it.
    pub fn empty(_max_segments_per_frame: u32) -> Self {
        Self {
            total_slots: crate::WORLD_SIZE_IN_SEGMENTS.x
                * crate::WORLD_SIZE_IN_SEGMENTS.y
                * crate::WORLD_SIZE_IN_SEGMENTS.z,
        }
    }

    /// Build a 1-slot residency stub (= NOT streaming).
    ///
    /// Useful for unit tests that want to thread a `Residency` reference
    /// through a call site while asserting the streaming branch is NOT
    /// taken. Production code paths never insert this; they either insert
    /// `Residency::empty(...)` (streaming preset) or no resource at all
    /// (non-streaming presets).
    pub fn non_streaming() -> Self {
        Self { total_slots: 1 }
    }

    /// streaming-v2 Phase 3a SSoT — "is the streaming preset active?".
    ///
    /// Matches the old branch's `window.capacity() > 1` shape. Phase 3b
    /// replaces the body with `self.window.capacity() > 1`; consumer sites
    /// using `r.is_streaming()` stay unchanged.
    #[inline]
    pub fn is_streaming(&self) -> bool {
        self.total_slots > 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_streaming_predicate() {
        assert!(Residency::empty(4).is_streaming());
        assert!(!Residency::non_streaming().is_streaming());
    }

    #[test]
    fn empty_uses_world_size_in_segments() {
        let r = Residency::empty(4);
        let expected = crate::WORLD_SIZE_IN_SEGMENTS.x
            * crate::WORLD_SIZE_IN_SEGMENTS.y
            * crate::WORLD_SIZE_IN_SEGMENTS.z;
        assert_eq!(r.total_slots, expected);
        // C# canonical `(16, 2, 16)` window → 512 slots.
        assert_eq!(r.total_slots, 512);
    }
}
