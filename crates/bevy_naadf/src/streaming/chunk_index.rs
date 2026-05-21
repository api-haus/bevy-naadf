//! CPU mirror of the WGSL `streaming_chunk_index_*` family — the page-table
//! lookup that translates a world-space chunk position into the GPU's
//! slot-major chunk index (`slot * CHUNKS_PER_SLOT + chunk_in_seg_idx`).
//!
//! Mirrors the slot-major streaming branch of WGSL `streaming_chunk_index_wc`
//! (`crates/bevy_naadf/src/assets/shaders/world_change.wgsl::streaming_chunk_index_wc`,
//! the `fn` declared around line 147). The byte-identical formula also lives
//! in `chunk_calc.wgsl::streaming_chunk_index_cc` and
//! `world_data.wgsl::streaming_chunk_index` — the three WGSL copies are an
//! SSoT-divergence smell (a generated-constant SSoT is the noted follow-up;
//! see `04-impl-3h-design.md` § 6.1 option b).
//!
//! This module is the **CPU SSoT**. The `cpu_and_wgsl_chunk_index_agree`
//! unit test below pins the cross-language invariant by parsing the **real**
//! `world_change.wgsl` shader text — it is a drift detector, not a re-impl
//! (mirrors `render::construction::shader_drift_guard`).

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

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::math::{IVec3, UVec3};

    /// The real `world_change.wgsl` shader source — pinned at compile time so
    /// the cross-language drift test below parses the actual shader text
    /// rather than re-implementing the formula inline (the failure mode that
    /// masked the Phase-3d/3e/3f addressing split — see
    /// `04-impl-3g-write-render-diagnosis.md` § 6.1).
    const WORLD_CHANGE_WGSL_SRC: &str =
        include_str!("../assets/shaders/world_change.wgsl");

    /// Extract the body of `fn streaming_chunk_index_wc` from a WGSL source,
    /// brace-matched. Mirrors `shader_drift_guard::extract_fn`. Returns the
    /// raw substring (signature + body); `None` if the function is absent.
    fn extract_streaming_chunk_index_wc(src: &str) -> Option<&str> {
        let start = src.find("fn streaming_chunk_index_wc(")?;
        let after = &src[start..];
        let brace_start = after.find('{')?;
        let mut depth: i32 = 0;
        for (i, b) in after.bytes().enumerate().skip(brace_start) {
            match b {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&after[..=i]);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// **Cross-language drift guard** — pin the CPU `streaming_chunk_index`
    /// SSoT against the **real** `world_change.wgsl` shader text.
    ///
    /// Two halves:
    ///
    /// 1. **Parse-the-real-shader assertion.** Extract the
    ///    `streaming_chunk_index_wc` body from the included shader source and
    ///    assert it contains the exact slot-major lines the CPU mirror
    ///    depends on. If a future phase edits the WGSL formula, the substring
    ///    assertion fails — a genuine drift detector, unlike the prior inline
    ///    re-impl which passed CPU-against-CPU and masked the Phase-3d split.
    /// 2. **Numeric agreement, including a `set_origin` shift.** Resolve a
    ///    sweep of `chunk_pos` through the CPU resolver at a non-zero window
    ///    origin, then `set_origin`-shift the window and re-resolve — the CPU
    ///    resolver must still agree with the slot-major formula after the
    ///    shift (the property the symptom-2 bug violated; the pre-3h test
    ///    bound origin 0 only and would not have caught it).
    #[test]
    fn cpu_and_wgsl_chunk_index_agree() {
        // ── Half 1: pin against the real shader text ──────────────────────
        let body = extract_streaming_chunk_index_wc(WORLD_CHANGE_WGSL_SRC)
            .expect(
                "world_change.wgsl must declare `fn streaming_chunk_index_wc` \
                 — the CPU SSoT mirrors it",
            );
        // Strip end-of-line `//` comments so the substring checks bind to
        // code, not commentary.
        let code: String = body
            .lines()
            .map(|l| match l.find("//") {
                Some(i) => &l[..i],
                None => l,
            })
            .collect::<Vec<_>>()
            .join("\n");
        for needle in [
            // slot-major final index — `slot * 4096 + chunk_in_seg_idx`.
            "slot * 4096u + chunk_in_seg_idx",
            // pack stride for the (16, 2, 16) window.
            "seg_local.x + seg_local.y * 16u + seg_local.z * (16u * 2u)",
            // the EMPTY_SLOT page-fault sentinel.
            "0xFFFFFFFFu",
        ] {
            assert!(
                code.contains(needle),
                "world_change.wgsl::streaming_chunk_index_wc drifted — the CPU \
                 SSoT (`streaming::chunk_index`) depends on the literal line \
                 `{needle}`. If the WGSL formula changed, update the CPU \
                 mirror in lockstep.\n--- extracted shader fn ---\n{body}"
            );
        }

        // ── Half 2: numeric agreement at a non-zero origin + after a shift ─
        // Slot-major formula, verified against the shader text in Half 1.
        let slot_major = |chunk_pos: [u32; 3], indir: &[u32]| -> Option<u32> {
            let cs = 16u32;
            let sl = [chunk_pos[0] / cs, chunk_pos[1] / cs, chunk_pos[2] / cs];
            let ci = [chunk_pos[0] % cs, chunk_pos[1] % cs, chunk_pos[2] % cs];
            let pack = (sl[0] + sl[1] * 16 + sl[2] * 32) as usize;
            let slot = *indir.get(pack)?;
            if slot == EMPTY_SLOT {
                return None;
            }
            Some(slot * 4096 + ci[0] + ci[1] * cs + ci[2] * cs * cs)
        };
        let world_size = UVec3::new(256, 32, 256);

        let mut window = WindowedSlotMap::new(UVec3::new(16, 2, 16));
        // Bind 8 warm-up segments along +X so the target lands on a
        // non-zero slot (catches a pass-through-vs-streaming mix-up).
        for x in 0..8 {
            window
                .allocate_and_bind(WorldSegmentPos(IVec3::new(x, 0, 0)))
                .expect("warm-up bind");
        }
        let (slot, _gen) = window
            .allocate_and_bind(WorldSegmentPos(IVec3::new(2, 1, 3)))
            .expect("bind target seg");
        assert!(slot.0 > 0);

        // chunk_pos values inside the bound segments — world-space.
        let probe = [
            [40u32, 16, 56],    // segment (2, 1, 3) — chunk (8, 0, 8)
            [33, 24, 60],       // segment (2, 1, 3) — chunk (1, 8, 12)
            [37, 17, 49],       // segment (2, 1, 3) — chunk (5, 1, 1)
            [0, 0, 0],          // segment (0, 0, 0) — chunk (0, 0, 0)
            [4 * 16 + 3, 4, 5], // segment (4, 0, 0) — chunk (3, 4, 5)
        ];
        for chunk_pos in probe {
            let cpu = streaming_chunk_index(chunk_pos, &window, world_size);
            // The shader feeds window-local chunk coords; at origin (0,0,0)
            // window-local == world-space, so the same `chunk_pos` drives
            // the slot-major formula directly.
            let w = slot_major(chunk_pos, window.indirection_buffer());
            assert_eq!(
                cpu, w,
                "CPU/WGSL disagree at chunk_pos {chunk_pos:?} (origin 0): \
                 cpu={cpu:?} wgsl={w:?}"
            );
        }

        // Unbound segment → page-fault on both sides.
        let unbound = [16u32 * 9, 0, 0]; // seg (9, 0, 0) — not bound
        assert_eq!(
            streaming_chunk_index(unbound, &window, world_size),
            None,
            "unbound segment must page-fault"
        );

        // ── set_origin shift — the symptom-2 property ─────────────────────
        // Shift the window origin by +1 segment in X. `set_origin` rebuilds
        // the indirection table but does NOT move slot content — a world
        // segment resident before the shift keeps its slot id; only its
        // window-local position changes. The CPU resolver must still agree
        // with the slot-major formula fed window-local chunk coords.
        let resident_world_seg = WorldSegmentPos(IVec3::new(2, 1, 3));
        let slot_before = window.lookup_slot(resident_world_seg);
        let evictions = window.set_origin(IVec3::new(1, 0, 0), |_, _| {});
        let slot_after = window.lookup_slot(resident_world_seg);
        assert!(
            evictions > 0,
            "the +1 X shift must evict the segments that left the window"
        );
        assert_eq!(
            slot_before, slot_after,
            "set_origin must NOT move a still-resident segment's slot — \
             stable slot ids across origin shifts are the whole point of \
             the indirection layer (symptom 2)"
        );

        // After the +1 X shift, world segment (2,1,3) is window-local
        // (1,1,3). The renderer feeds the shader window-local chunk coords,
        // so the post-shift slot-major lookup uses window-local chunk_pos.
        let indir_after = window.indirection_buffer();
        for chunk_pos in probe {
            // CPU resolver consumes world-space chunk_pos + the live window.
            let cpu = streaming_chunk_index(chunk_pos, &window, world_size);
            // The shader's window-local chunk_pos = world chunk_pos minus
            // (origin * SEGMENT_CHUNKS). Skip probes that fall out of the
            // shifted window (world segment X 0 left the window).
            let world_seg_x = (chunk_pos[0] / SEGMENT_CHUNKS) as i32;
            if world_seg_x < 1 {
                // Segment X 0 evicted by the +1 shift — CPU page-faults.
                assert_eq!(
                    cpu, None,
                    "chunk_pos {chunk_pos:?} fell out of the shifted window \
                     — must page-fault"
                );
                continue;
            }
            let local_chunk_pos = [
                chunk_pos[0] - 1 * SEGMENT_CHUNKS, // origin.x = 1
                chunk_pos[1],
                chunk_pos[2],
            ];
            let w = slot_major(local_chunk_pos, indir_after);
            assert_eq!(
                cpu, w,
                "CPU/WGSL disagree after set_origin shift at world \
                 chunk_pos {chunk_pos:?} (window-local {local_chunk_pos:?}): \
                 cpu={cpu:?} wgsl={w:?}"
            );
        }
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
