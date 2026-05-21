//! streaming-v2 Phase 3b — `WorldDataSnapshot` resource scaffold.
//!
//! Slot-major shadow of `WorldGpu::{chunks, blocks, voxels}` for the
//! streaming preset's CPU consumers (`ray_traversal`,
//! `build_chunk_edit_window_from_world`, `get_voxel_type`).
//!
//! Per `03-write-path-design.md` § 4 Option B — the W2 invariant
//! ("`WorldData::*_cpu` stays empty under streaming") is preserved verbatim;
//! the snapshot is a SIBLING resource that makes the streaming address space
//! EXPLICIT and OWNED by a typed resource rather than overloading the dense
//! `WorldData::*_cpu` buffers with two addressing schemes.
//!
//! ## Phase 3b shape (this file)
//!
//! - The resource exists with empty (sentinel-filled) backing buffers sized
//!   to `max_slot_count * stride`.
//! - `ResMut<WorldDataSnapshot>` access is registered via
//!   `install_procedural_streaming_world`'s `commands.insert_resource` call.
//! - **NO population path** — the per-admission GPU→CPU readback that
//!   writes to `*_shadow` lands in 3c.
//! - **NO consumer call sites** — `build_chunk_edit_window_from_world` does
//!   not yet take an `Option<&WorldDataSnapshot>` parameter. That lands in
//!   3d (per `02-port-surface.md` § 4 + `03-write-path-design.md` § 4.3).
//!
//! ## Phase 3c (next)
//!
//! Extends `render/construction/readback.rs:136`'s state machine with a
//! per-admission variant that writes to `*_shadow` instead of
//! `WorldData::*_cpu` (the old W5 path is reused for the install-from-vox
//! case; the new path is the streaming case). Threads
//! `Option<&WorldDataSnapshot>` through `ray_traversal` + `get_voxel_type`.
//!
//! ## Phase 3d (after 3c)
//!
//! Extends `aadf/edit.rs::build_chunk_edit_window_from_world` with the
//! `Option<&WorldDataSnapshot>` parameter; under streaming the rebuild reads
//! from the shadow at `chunk_idx_spatial` instead of the empty
//! `chunks_cpu[chunk_idx_flat]`. Fixes the WRITE-path mixed-chunk bug
//! ("edits with mouse cursor malform chunks around them, while leaving
//! approximately half of the correct imprint" — user QA 2026-05-20).
//!
//! ## Layout
//!
//! Three slot-major shadow buffers + one populated bitset:
//!
//! - `chunks_shadow: Vec<u32>` — `max_slots * CHUNKS_PER_SLOT` u32s. Indexed
//!   by spatial chunk_idx = `slot * CHUNKS_PER_SLOT + chunk_in_seg_idx`.
//!   Unpopulated slots = sentinel `EMPTY_CHUNK_SENTINEL` (= `0xFFFFFFFF`).
//! - `blocks_shadow: Vec<u32>` — `max_slots * CHUNKS_PER_SLOT *
//!   BLOCKS_PER_CHUNK` u32s. Indexed by `chunk_idx_spatial *
//!   BLOCKS_PER_CHUNK + block_in_chunk`.
//! - `voxels_shadow: Vec<u32>` — `max_slots * CHUNKS_PER_SLOT *
//!   VOXEL_U32S_PER_CHUNK_BUDGETED` u32s.
//! - `slot_populated: Vec<bool>` — per-slot populated flag; set by the
//!   readback writer, cleared on eviction.
//!
//! Sized at install time to the full residency capacity. At the default
//! `WORLD_SIZE_IN_SEGMENTS = (16, 2, 16) = 512` slots:
//! - `chunks_shadow` = 512 × 4096 = 2_097_152 u32 = ~8 MB
//! - `blocks_shadow` = 512 × 4096 × 64 = 134_217_728 u32 = ~512 MB
//! - `voxels_shadow` = 512 × 4096 × 2048 = 4_294_967_296 u32 ≈ 16 GiB —
//!   too large for full pre-allocation; 3c will reshape to a smaller per-
//!   slot voxel pair stride (`VOXEL_U32S_PER_CHUNK_BUDGETED = 2048` is the
//!   maximum; typical chunks use far less). Phase 3b uses the
//!   per-chunk-pair `VOXEL_U32S_PER_BLOCK = 32` × BLOCKS_PER_CHUNK = 2048
//!   shape per the architect's § 4 layout description, but lazily reserves
//!   only the slot-level capacity (no allocation until first 3c population).
//!
//! Phase 3b allocates `chunks_shadow` (~8 MB) up front; `blocks_shadow` /
//! `voxels_shadow` are zero-length under 3b (will grow when 3c populates).

use bevy::prelude::*;

use crate::{BLOCKS_PER_CHUNK, CHUNKS_PER_SLOT, VOXEL_U32S_PER_CHUNK_BUDGETED};

/// Sentinel value for an unpopulated chunk slot in [`WorldDataSnapshot::
/// chunks_shadow`]. `0xFFFFFFFF` — matches the EMPTY_SLOT semantic the WGSL
/// `streaming_chunk_index` helper uses for the indirection table.
pub const EMPTY_CHUNK_SENTINEL: u32 = 0xFFFF_FFFF;

/// streaming-v2 Phase 3b — slot-major shadow of `WorldGpu::{chunks, blocks,
/// voxels}` for CPU consumers under the streaming preset.
///
/// See module docblock for the full layout + staging.
#[derive(Resource, Debug)]
pub struct WorldDataSnapshot {
    /// Per-resident-slot chunks (the `.x` channel = chunk state + AADF).
    /// Sized to `max_slots * CHUNKS_PER_SLOT`. Unpopulated entries =
    /// [`EMPTY_CHUNK_SENTINEL`].
    pub chunks_shadow: Vec<u32>,
    /// Per-resident-slot blocks. Sized lazily — empty Vec at 3b install,
    /// populated by 3c's per-admission readback.
    pub blocks_shadow: Vec<u32>,
    /// Per-resident-slot voxels. Sized lazily — empty Vec at 3b install,
    /// populated by 3c's per-admission readback.
    pub voxels_shadow: Vec<u32>,
    /// Per-slot populated flag. Set by the 3c readback writer; cleared on
    /// eviction. Read by 3c/3d consumers to detect unresident / in-flight
    /// slots (returns `None` → "treat as empty" for the streaming
    /// `build_chunk_edit_window_from_world` rebuild).
    pub slot_populated: Vec<bool>,
    /// Maximum slot count — `WORLD_SIZE_IN_SEGMENTS.x * y * z`. Used by
    /// readers to bound spatial chunk_idx checks.
    pub max_slots: usize,
}

impl WorldDataSnapshot {
    /// Build a fresh empty snapshot sized for the streaming window.
    ///
    /// `max_slots` is the total residency capacity (default
    /// `WORLD_SIZE_IN_SEGMENTS = 512`). At 3b only `chunks_shadow` is
    /// pre-allocated (~8 MB at default size); `blocks_shadow` /
    /// `voxels_shadow` are zero-length and grow lazily when 3c's readback
    /// populates them.
    pub fn new(max_slots: usize) -> Self {
        let chunks_total = max_slots * CHUNKS_PER_SLOT as usize;
        Self {
            chunks_shadow: vec![EMPTY_CHUNK_SENTINEL; chunks_total],
            blocks_shadow: Vec::new(),
            voxels_shadow: Vec::new(),
            slot_populated: vec![false; max_slots],
            max_slots,
        }
    }

    /// 3b primitive — is the slot at `slot_idx` populated yet?
    #[inline]
    pub fn is_slot_populated(&self, slot_idx: usize) -> bool {
        self.slot_populated.get(slot_idx).copied().unwrap_or(false)
    }

    /// 3b primitive — read the chunk word at a spatial chunk_idx (=
    /// `slot * CHUNKS_PER_SLOT + chunk_in_seg_idx`).
    ///
    /// Returns `Some(word)` if the chunk_idx is in range AND the owning slot
    /// is populated; `None` otherwise. 3c/3d consumers treat `None` as
    /// "unresident chunk" (= step past in DDA / return empty pre-edit
    /// window).
    #[inline]
    pub fn chunk_at_spatial(&self, spatial_idx: u32) -> Option<u32> {
        let idx = spatial_idx as usize;
        let slot_idx = idx / (CHUNKS_PER_SLOT as usize);
        if !self.is_slot_populated(slot_idx) {
            return None;
        }
        let chunk = self.chunks_shadow.get(idx).copied()?;
        if chunk == EMPTY_CHUNK_SENTINEL {
            None
        } else {
            Some(chunk)
        }
    }

    /// 3c primitive (stubbed at 3b for forward-compatibility) — read a block
    /// word at `chunk_idx_spatial * BLOCKS_PER_CHUNK + block_in_chunk`.
    /// Returns `None` until 3c's readback populates `blocks_shadow`.
    #[inline]
    pub fn block_at_spatial(&self, spatial_chunk_idx: u32, block_in_chunk: u32) -> Option<u32> {
        let chunk_slot_idx = (spatial_chunk_idx as usize) / (CHUNKS_PER_SLOT as usize);
        if !self.is_slot_populated(chunk_slot_idx) {
            return None;
        }
        let idx = (spatial_chunk_idx as usize) * (BLOCKS_PER_CHUNK as usize)
            + (block_in_chunk as usize);
        self.blocks_shadow.get(idx).copied()
    }

    /// 3c primitive (stubbed at 3b for forward-compatibility) — read a voxel
    /// u32 pair at `chunk_idx_spatial * VOXEL_U32S_PER_CHUNK_BUDGETED +
    /// voxel_pair_in_chunk`. Returns `None` until 3c's readback populates
    /// `voxels_shadow`.
    #[inline]
    pub fn voxel_pair_at_spatial(
        &self,
        spatial_chunk_idx: u32,
        voxel_pair_in_chunk: u32,
    ) -> Option<u32> {
        let chunk_slot_idx = (spatial_chunk_idx as usize) / (CHUNKS_PER_SLOT as usize);
        if !self.is_slot_populated(chunk_slot_idx) {
            return None;
        }
        let idx = (spatial_chunk_idx as usize) * (VOXEL_U32S_PER_CHUNK_BUDGETED as usize)
            + (voxel_pair_in_chunk as usize);
        self.voxels_shadow.get(idx).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_snapshot_has_unpopulated_slots() {
        let snap = WorldDataSnapshot::new(4);
        assert_eq!(snap.max_slots, 4);
        assert_eq!(snap.slot_populated.len(), 4);
        assert!(snap.slot_populated.iter().all(|&b| !b));
        assert_eq!(snap.chunks_shadow.len(), 4 * CHUNKS_PER_SLOT as usize);
        assert!(snap
            .chunks_shadow
            .iter()
            .all(|&c| c == EMPTY_CHUNK_SENTINEL));
        assert!(snap.blocks_shadow.is_empty());
        assert!(snap.voxels_shadow.is_empty());
    }

    #[test]
    fn unpopulated_slot_reads_return_none() {
        let snap = WorldDataSnapshot::new(2);
        // Slot 0, chunk 0 — slot is unpopulated → None
        assert_eq!(snap.chunk_at_spatial(0), None);
        assert_eq!(snap.block_at_spatial(0, 0), None);
        assert_eq!(snap.voxel_pair_at_spatial(0, 0), None);
        // Slot 1, chunk 0 (spatial_idx = CHUNKS_PER_SLOT) — same
        assert_eq!(snap.chunk_at_spatial(CHUNKS_PER_SLOT), None);
    }

    #[test]
    fn default_residency_size_pre_alloc() {
        // Canonical residency: WORLD_SIZE_IN_SEGMENTS = (16, 2, 16) → 512
        // slots. chunks_shadow pre-allocates 512 × 4096 = 2_097_152 u32 ≈
        // 8 MiB.
        let snap = WorldDataSnapshot::new(512);
        assert_eq!(snap.chunks_shadow.len(), 512 * 4096);
    }
}
