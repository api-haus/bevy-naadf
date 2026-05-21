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

    /// streaming-v2 Phase 3c — write API for the per-admission GPU→CPU
    /// readback (per `03-write-path-design.md` § 4.2). Called by the readback
    /// state machine in `render/construction/readback.rs` when a slot's
    /// post-producer copy lands on the CPU side. After this call the slot is
    /// marked `slot_populated[slot_idx] = true`, so subsequent
    /// `chunk_at_spatial` / `block_at_spatial` / `voxel_pair_at_spatial`
    /// reads on the slot return `Some(...)`.
    ///
    /// **Signature note** — at 3c this is the WRITE API surface for 3c's
    /// own readback wiring. Phase 3d adds CPU-side write-through from
    /// `set_voxels_batch` (per § 11 Decision 2 — write-through avoids the
    /// post-edit readback latency for the just-edited slot).
    ///
    /// `chunks`: `[u32; CHUNKS_PER_SLOT]` slice carrying the slot's chunk
    /// state words (the `.x` channel of `WorldGpu::chunks_buffer`'s
    /// `vec2<u32>` pairs).
    /// `blocks`: chunk-state-dependent — `Some(slice)` for any populated
    /// slot whose chunks include Mixed states (the slice contains the
    /// slot's `BLOCKS_PER_CHUNK * CHUNKS_PER_SLOT` u32s); `None` is
    /// equivalent to "no blocks written this admission" (3c's stub
    /// readback may pass None until the blocks-shadow allocation lands).
    /// `voxels`: same shape as `blocks` for the slot's voxel u32 pairs.
    ///
    /// Idempotent: re-calling for the same slot overwrites the prior
    /// content.
    pub fn populate_slot(
        &mut self,
        slot_idx: usize,
        chunks: &[u32],
        blocks: Option<&[u32]>,
        voxels: Option<&[u32]>,
    ) {
        if slot_idx >= self.max_slots {
            return;
        }
        let chunks_per_slot = CHUNKS_PER_SLOT as usize;
        let blocks_per_slot = chunks_per_slot * BLOCKS_PER_CHUNK as usize;
        let voxels_per_slot = chunks_per_slot * VOXEL_U32S_PER_CHUNK_BUDGETED as usize;

        // chunks_shadow is pre-allocated; copy the slot region.
        let chunk_start = slot_idx * chunks_per_slot;
        let chunk_end = chunk_start + chunks_per_slot;
        if chunks.len() == chunks_per_slot && chunk_end <= self.chunks_shadow.len() {
            self.chunks_shadow[chunk_start..chunk_end].copy_from_slice(chunks);
        }

        // blocks_shadow / voxels_shadow grow lazily on first slot population.
        // 3c eager-allocates the full window's worth on first call.
        if let Some(blocks) = blocks {
            if self.blocks_shadow.is_empty() {
                self.blocks_shadow = vec![0u32; self.max_slots * blocks_per_slot];
            }
            let start = slot_idx * blocks_per_slot;
            let end = start + blocks_per_slot;
            if blocks.len() == blocks_per_slot && end <= self.blocks_shadow.len() {
                self.blocks_shadow[start..end].copy_from_slice(blocks);
            }
        }
        if let Some(voxels) = voxels {
            if self.voxels_shadow.is_empty() {
                self.voxels_shadow = vec![0u32; self.max_slots * voxels_per_slot];
            }
            let start = slot_idx * voxels_per_slot;
            let end = start + voxels_per_slot;
            if voxels.len() == voxels_per_slot && end <= self.voxels_shadow.len() {
                self.voxels_shadow[start..end].copy_from_slice(voxels);
            }
        }

        if let Some(flag) = self.slot_populated.get_mut(slot_idx) {
            *flag = true;
        }
    }

    /// streaming-v2 Phase 3c — eviction handler. Clears the slot's
    /// `slot_populated` flag so subsequent reads return None (= treated as
    /// "unresident chunk"). The shadow buffer regions are left as-is —
    /// re-populating overwrites; reading without populating returns None
    /// via the `slot_populated` gate.
    pub fn evict_slot(&mut self, slot_idx: usize) {
        if let Some(flag) = self.slot_populated.get_mut(slot_idx) {
            *flag = false;
        }
    }

    /// streaming-v2 Phase 3c — reader convenience: equivalent to
    /// `chunk_at_spatial` but takes a `world_chunk_pos` (UVec3 in
    /// world-chunk coordinates). The implementation uses the same
    /// spatial-flat indexing as `ray_traversal` / `get_voxel_type` (per
    /// the touchpoint 4 widening — chunk_pos.x + chunk_pos.y * sx +
    /// chunk_pos.z * sx * sy under the canonical 256×32×256 chunk world).
    /// At 3c the spatial→slot resolution lives implicitly in
    /// `chunks_shadow`'s flat layout: every (world_chunk_pos -> spatial_idx)
    /// resolves through `chunk_at_spatial`'s slot_idx-derivation. 3d's WGSL
    /// indirection-aware version reads through the canonical
    /// `streaming::streaming_chunk_index` SSoT.
    pub fn read_chunk(
        &self,
        world_chunk_pos: bevy::math::UVec3,
        world_size_in_chunks: bevy::math::UVec3,
    ) -> Option<u32> {
        let spatial_idx = world_chunk_pos.x
            + world_chunk_pos.y * world_size_in_chunks.x
            + world_chunk_pos.z * world_size_in_chunks.x * world_size_in_chunks.y;
        self.chunk_at_spatial(spatial_idx)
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

    /// streaming-v2 Phase 3c-tail-C — direct flat-index read of
    /// `blocks_shadow`. The streaming preset's GPU producer writes blocks
    /// sparsely via a cursor-allocated `block_base` pointer stored in each
    /// MIXED chunk's state word. Ray traversal uses that pointer directly
    /// (`block_base + block_pos_in_chunk`) — NOT via spatial-chunk
    /// addressing. This helper exposes the flat read for the streaming
    /// branch of [`crate::world::data::WorldData::ray_traversal`]'s block
    /// descent.
    ///
    /// Returns `None` if `idx >= blocks_shadow.len()` (= cycle hasn't yet
    /// populated blocks_shadow, or block_base points past the GPU buffer's
    /// capped allocation).
    #[inline]
    pub fn blocks_flat(&self, idx: usize) -> Option<u32> {
        self.blocks_shadow.get(idx).copied()
    }

    /// streaming-v2 Phase 3c-tail-C — direct flat-index read of
    /// `voxels_shadow`. Same shape as [`Self::blocks_flat`] but for the
    /// voxel-pair layer. The voxel descent path uses
    /// `voxel_base_pair * 2 + voxel_pos_in_block` as the flat index.
    ///
    /// Returns `None` if `idx >= voxels_shadow.len()` (cycle hasn't
    /// populated yet, or voxel_base_pair points past the GPU allocation).
    #[inline]
    pub fn voxels_flat(&self, idx: usize) -> Option<u32> {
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

    /// streaming-v2 Phase 3c — `populate_slot` writes a slot's chunks into
    /// `chunks_shadow` at the correct spatial offset + flips
    /// `slot_populated`. Reads on that slot return `Some(word)`; reads on
    /// other slots still return None.
    #[test]
    fn populate_slot_writes_chunks_and_flips_populated() {
        let mut snap = WorldDataSnapshot::new(4);
        let chunks_per_slot = CHUNKS_PER_SLOT as usize;
        // Make slot 2's chunks a recognizable pattern: every chunk's word =
        // chunk_in_slot_idx | (some MIXED state encoding).
        let slot_2_chunks: Vec<u32> = (0..chunks_per_slot as u32)
            .map(|i| (2u32 << 30) | i) // MIXED state (bit 31 set) + chunk_in_slot_idx
            .collect();
        snap.populate_slot(2, &slot_2_chunks, None, None);

        assert!(snap.is_slot_populated(2));
        assert!(!snap.is_slot_populated(0));
        assert!(!snap.is_slot_populated(1));
        assert!(!snap.is_slot_populated(3));

        // chunk_at_spatial — slot 2's chunk 0 = global spatial_idx
        // 2 * 4096 = 8192.
        let slot_2_chunk_0_word = snap.chunk_at_spatial(2 * CHUNKS_PER_SLOT);
        assert_eq!(slot_2_chunk_0_word, Some((2u32 << 30) | 0));

        let slot_2_chunk_5_word = snap.chunk_at_spatial(2 * CHUNKS_PER_SLOT + 5);
        assert_eq!(slot_2_chunk_5_word, Some((2u32 << 30) | 5));

        // slot 1's chunks weren't populated → reads return None.
        assert_eq!(snap.chunk_at_spatial(CHUNKS_PER_SLOT), None);
        assert_eq!(snap.chunk_at_spatial(3 * CHUNKS_PER_SLOT), None);
    }

    /// streaming-v2 Phase 3c — `evict_slot` clears `slot_populated` so
    /// subsequent reads return None even though the shadow content is
    /// still in-buffer.
    #[test]
    fn evict_slot_clears_populated_flag() {
        let mut snap = WorldDataSnapshot::new(2);
        let chunks: Vec<u32> = vec![0xABCD_EF01u32; CHUNKS_PER_SLOT as usize];
        snap.populate_slot(0, &chunks, None, None);
        assert!(snap.is_slot_populated(0));
        assert_eq!(snap.chunk_at_spatial(0), Some(0xABCD_EF01u32));

        snap.evict_slot(0);
        assert!(!snap.is_slot_populated(0));
        assert_eq!(snap.chunk_at_spatial(0), None);
    }

    /// streaming-v2 Phase 3c — `populate_slot` lazy-grows blocks_shadow on
    /// first non-None blocks write; subsequent calls reuse the buffer.
    #[test]
    fn populate_slot_lazy_grows_blocks_voxels() {
        let mut snap = WorldDataSnapshot::new(2);
        let chunks_per_slot = CHUNKS_PER_SLOT as usize;
        let blocks_per_slot = chunks_per_slot * BLOCKS_PER_CHUNK as usize;
        let voxels_per_slot = chunks_per_slot * VOXEL_U32S_PER_CHUNK_BUDGETED as usize;

        let chunks: Vec<u32> = vec![0u32; chunks_per_slot];
        let blocks: Vec<u32> = (0..blocks_per_slot as u32).collect();
        let voxels: Vec<u32> = (0..voxels_per_slot as u32).map(|i| i + 100).collect();
        snap.populate_slot(1, &chunks, Some(&blocks), Some(&voxels));

        assert_eq!(snap.blocks_shadow.len(), 2 * blocks_per_slot);
        assert_eq!(snap.voxels_shadow.len(), 2 * voxels_per_slot);

        // block_at_spatial: slot 1, chunk 0, block 5 → spatial_chunk_idx =
        // 1 * 4096 = 4096; block_in_chunk = 5 → result = blocks[5]
        let want_block = snap.block_at_spatial(CHUNKS_PER_SLOT, 5);
        assert_eq!(want_block, Some(5));
    }

    /// streaming-v2 Phase 3c — `read_chunk` accepts a world-chunk-pos
    /// (UVec3) and resolves via the same spatial-flat indexing the
    /// `ray_traversal` touchpoint 4 widening uses (canonical 256×32×256
    /// chunk world).
    #[test]
    fn read_chunk_resolves_world_chunk_pos() {
        let mut snap = WorldDataSnapshot::new(512);
        // Populate slot 0 with chunk-state word that says "MIXED state, ptr=42".
        let mut chunks = vec![EMPTY_CHUNK_SENTINEL; CHUNKS_PER_SLOT as usize];
        chunks[0] = (2u32 << 30) | 42;
        snap.populate_slot(0, &chunks, None, None);

        // World chunk pos (0, 0, 0) → spatial_idx = 0 (= slot 0's chunk 0).
        let word = snap.read_chunk(
            bevy::math::UVec3::new(0, 0, 0),
            bevy::math::UVec3::new(256, 32, 256),
        );
        assert_eq!(word, Some((2u32 << 30) | 42));
    }
}
