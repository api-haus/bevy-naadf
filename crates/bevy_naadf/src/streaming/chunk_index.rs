//! CPU mirror of the WGSL `streaming_chunk_index_*` family — the page-table
//! lookup that translates a world-space chunk position into the GPU's
//! spatial chunk index (`slot * CHUNKS_PER_SLOT + chunk_in_seg_idx`).
//!
//! Mirrors `crates/bevy_naadf/src/assets/shaders/world_change.wgsl:143-169`
//! `streaming_chunk_index_wc` 1:1. The same algorithm exists verbatim in
//! `chunk_calc.wgsl:142`, `bounds_calc.wgsl:120`, `world_data.wgsl:166` —
//! the four WGSL copies are out-of-scope SSoT rot (see
//! `docs/orchestrate/streaming-edit-w2/03-design.md` § 12.1).
//!
//! This module is the **CPU SSoT**. The
//! `cpu_and_wgsl_chunk_index_agree` unit test below pins the cross-language
//! invariant.

use bevy::math::{IVec3, UVec3};

use crate::flatten_index_u32;
use crate::streaming::residency::SEGMENT_CHUNKS;
use crate::streaming::windowed_slot_map::EMPTY_SLOT;
use crate::streaming::{WindowedSlotMap, WorldSegmentPos};
use crate::CHUNKS_PER_SLOT;

/// Sentinel returned when a chunk pos resolves to an unbound window slot
/// (page-fault). Matches WGSL `world_change.wgsl:162` `0xFFFFFFFFu`.
pub const EMPTY_SLOT_IDX: u32 = EMPTY_SLOT;

/// CPU mirror of WGSL `streaming_chunk_index_wc`
/// (`world_change.wgsl:143-169`).
///
/// Inputs:
/// - `chunk_pos`: a **world-space** chunk coordinate
///   (`[0..size_in_chunks)`). The WGSL side calls this with the equivalent
///   value after the renderer has pre-translated the camera into
///   window-local; on the CPU side the caller holds world chunk_pos.
/// - `window`: the live [`WindowedSlotMap`] (read-only borrow).
/// - `size_in_chunks`: the world's full chunk extent. Used only for the
///   non-streaming pass-through branch (`window.capacity() <= 1`).
///
/// Returns:
/// - `Some(spatial_chunk_idx)` on a streaming hit:
///   `slot * CHUNKS_PER_SLOT + chunk_in_seg_idx`.
/// - `Some(pass_through_flat_idx)` on the non-streaming fall-through:
///   `chunk_pos.x + chunk_pos.y * size.x + chunk_pos.z * size.x * size.y`.
/// - `None` if `chunk_pos` falls outside the resident window OR resolves
///   to an [`EMPTY_SLOT`] indirection entry (page-fault).
///
/// Algorithm faithful to WGSL — `chunk_in_seg_idx = chunk_in_seg.x +
/// chunk_in_seg.y * 16 + chunk_in_seg.z * 256`. The streaming-active gate
/// is `window.capacity() > 1`, mirroring the WGSL
/// `arrayLength(&window_indirection) <= 1u` short-circuit.
pub fn streaming_chunk_index(
    chunk_pos: [u32; 3],
    window: &WindowedSlotMap,
    size_in_chunks: UVec3,
) -> Option<u32> {
    // Non-streaming branch — pass-through flat indexing. Matches
    // `world_change.wgsl:144-148` (the `arrayLength(&window_indirection) <= 1u`
    // gate). The flat index uses `flatten_index_u32(p, size.x, size.x*size.y)`
    // (`common.wgsl:32-34`).
    if window.capacity() <= 1 {
        return Some(flatten_index_u32(
            chunk_pos,
            size_in_chunks.x,
            size_in_chunks.x * size_in_chunks.y,
        ));
    }

    // Streaming branch — translate world chunk_pos through the page table.
    let chunks_per_seg: u32 = SEGMENT_CHUNKS; // = 16

    // Derive the WORLD-segment that owns this chunk_pos (segment = 16
    // chunks per axis).
    let world_seg_xyz = IVec3::new(
        (chunk_pos[0] / chunks_per_seg) as i32,
        (chunk_pos[1] / chunks_per_seg) as i32,
        (chunk_pos[2] / chunks_per_seg) as i32,
    );
    let world_seg = WorldSegmentPos(world_seg_xyz);

    if !window.is_in_window(world_seg) {
        return None;
    }

    // The window's `pack(local_xyz)` is `lx + ly*size.x + lz*size.x*size.y` —
    // for the streaming preset `window_size = (16, 2, 16)` this collapses to
    // `lx + ly*16 + lz*32`, matching the WGSL hardcoded formula. The Rust
    // version is more general; both yield the same value for the
    // streaming preset's window dimensions.
    let local_xyz = window.local_of(world_seg);
    let pack = window.pack(local_xyz);
    let indir = window.indirection_buffer();
    let slot = indir[pack as usize];
    if slot == EMPTY_SLOT {
        return None;
    }

    let chunk_in_seg = [
        chunk_pos[0] % chunks_per_seg,
        chunk_pos[1] % chunks_per_seg,
        chunk_pos[2] % chunks_per_seg,
    ];
    let chunk_in_seg_idx =
        flatten_index_u32(chunk_in_seg, chunks_per_seg, chunks_per_seg * chunks_per_seg);
    Some(slot * CHUNKS_PER_SLOT + chunk_in_seg_idx)
}

/// CPU mirror of `streaming_chunk_index_wc` operating on a **raw
/// indirection slice + window-local chunk coords** (no `WindowedSlotMap`
/// required). Used by snapshot-based decoders that have a captured
/// indirection buffer but not the live `WindowedSlotMap` — see e.g.
/// `crate::e2e::streaming_aadf_parity::validate_self_consistency`.
///
/// `local_chunk_pos` is the **window-local** chunk position (chunks in
/// `[0..size.x * 16)` etc.) — the WGSL side processes coordinates after
/// the renderer pre-translates them.
///
/// Returns the spatial chunk index `slot * CHUNKS_PER_SLOT +
/// chunk_in_seg_idx` on hit, or `None` for an `EMPTY_SLOT` indirection
/// entry. Returns the flat pass-through index when `indirection.len()
/// <= 1` (non-streaming).
pub fn streaming_chunk_index_from_indirection(
    local_chunk_pos: [u32; 3],
    indirection: &[u32],
    size_in_chunks: UVec3,
) -> Option<u32> {
    if indirection.len() <= 1 {
        return Some(crate::flatten_index_u32(
            local_chunk_pos,
            size_in_chunks.x,
            size_in_chunks.x * size_in_chunks.y,
        ));
    }
    let chunks_per_seg: u32 = SEGMENT_CHUNKS; // = 16
    let seg_local = [
        local_chunk_pos[0] / chunks_per_seg,
        local_chunk_pos[1] / chunks_per_seg,
        local_chunk_pos[2] / chunks_per_seg,
    ];
    let chunk_in_seg = [
        local_chunk_pos[0] % chunks_per_seg,
        local_chunk_pos[1] % chunks_per_seg,
        local_chunk_pos[2] % chunks_per_seg,
    ];
    // Streaming preset's window is `(16, 2, 16)`, so the WGSL hardcoded
    // pack formula is `lx + ly*16 + lz*32`.
    let pack = seg_local[0] + seg_local[1] * 16 + seg_local[2] * 32;
    if (pack as usize) >= indirection.len() {
        return None;
    }
    let slot = indirection[pack as usize];
    if slot == EMPTY_SLOT {
        return None;
    }
    let chunk_in_seg_idx =
        crate::flatten_index_u32(chunk_in_seg, chunks_per_seg, chunks_per_seg * chunks_per_seg);
    Some(slot * crate::CHUNKS_PER_SLOT + chunk_in_seg_idx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::math::{IVec3, UVec3};

    /// Pin the CPU `streaming_chunk_index` against a verbatim re-impl of
    /// `world_change.wgsl:143-169` `streaming_chunk_index_wc`. Catches
    /// future drift between the four WGSL copies and the Rust SSoT.
    ///
    /// Mirrors the architect's design § 7 test.
    #[test]
    fn cpu_and_wgsl_chunk_index_agree() {
        let mut window = WindowedSlotMap::new(UVec3::new(16, 2, 16));
        // Bind 8 warm-up segments along +X so the target lands on a non-
        // zero slot (catches a CPU/WGSL pass-through-vs-streaming mix-up).
        for x in 0..8 {
            window
                .allocate_and_bind(WorldSegmentPos(IVec3::new(x, 0, 0)))
                .expect("warm-up bind");
        }
        let target = WorldSegmentPos(IVec3::new(2, 1, 3));
        let (slot, _gen) = window
            .allocate_and_bind(target)
            .expect("bind target seg");
        assert!(slot.0 > 0);

        // Verbatim WGSL algorithm from world_change.wgsl:143-169.
        let wgsl = |chunk_pos: [u32; 3], indir: &[u32], size: UVec3| -> Option<u32> {
            if indir.len() <= 1 {
                return Some(
                    chunk_pos[0]
                        + chunk_pos[1] * size.x
                        + chunk_pos[2] * size.x * size.y,
                );
            }
            let cs = 16u32;
            let sl = [chunk_pos[0] / cs, chunk_pos[1] / cs, chunk_pos[2] / cs];
            let ci = [chunk_pos[0] % cs, chunk_pos[1] % cs, chunk_pos[2] % cs];
            // WGSL hardcodes `pack = sl.x + sl.y * 16 + sl.z * 32` (the
            // preset-specific collapse of `lx + ly * window.x +
            // lz * window.x * window.y` for window_size = (16, 2, 16)).
            let pack = sl[0] + sl[1] * 16 + sl[2] * 32;
            let slot = indir[pack as usize];
            if slot == u32::MAX {
                return None;
            }
            let ci_idx = ci[0] + ci[1] * cs + ci[2] * cs * cs;
            Some(slot * 4096 + ci_idx)
        };

        // Sweep a handful of chunk_pos inside the bound segments.
        let world_size = UVec3::new(256, 32, 256);
        for chunk_pos in [
            [40u32, 16, 56],   // segment (2, 1, 3) — chunk (8, 0, 8)
            [33, 24, 60],      // segment (2, 1, 3) — chunk (1, 8, 12)
            [37, 17, 49],      // segment (2, 1, 3) — chunk (5, 1, 1)
            [0, 0, 0],         // segment (0, 0, 0) — chunk (0, 0, 0)
            [4 * 16 + 3, 4, 5], // segment (4, 0, 0) — chunk (3, 4, 5)
        ] {
            let cpu = streaming_chunk_index(chunk_pos, &window, world_size);
            let w = wgsl(chunk_pos, window.indirection_buffer(), world_size);
            assert_eq!(
                cpu, w,
                "CPU/WGSL disagree at chunk_pos {chunk_pos:?}: cpu={cpu:?} wgsl={w:?}"
            );
        }

        // Unbound segment → both return None.
        let unbound_pos = [16u32 * 9, 0, 0]; // seg (9, 0, 0) — not bound
        assert_eq!(
            streaming_chunk_index(unbound_pos, &window, world_size),
            None,
            "unbound segment must page-fault"
        );
    }

    /// Non-streaming branch (capacity <= 1) yields flat pass-through
    /// indexing identical to the WGSL non-streaming fallback at
    /// `world_change.wgsl:144-148`.
    #[test]
    fn non_streaming_capacity_one_returns_flat_index() {
        let window = WindowedSlotMap::new(UVec3::new(1, 1, 1));
        let size = UVec3::new(256, 32, 256);
        // Flat formula: x + y * 256 + z * 256 * 32.
        for chunk_pos in [[0u32, 0, 0], [255, 31, 255], [12, 7, 33]] {
            let expected = chunk_pos[0]
                + chunk_pos[1] * size.x
                + chunk_pos[2] * size.x * size.y;
            assert_eq!(
                streaming_chunk_index(chunk_pos, &window, size),
                Some(expected),
                "non-streaming chunk_pos {chunk_pos:?} must pass through"
            );
        }
    }
}
