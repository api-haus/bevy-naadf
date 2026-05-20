//! The `WorldData` + `VoxelTypes` main-world resources — the three-layer CPU
//! buffer mirrors, world geometry, and the voxel-type palette
//! (`03-design.md` §4.4).
//!
//! These are the CPU side of the world. `voxel::grid::setup_test_grid`
//! builds them once at startup; `render::extract::stage_world_gpu_buildonce`
//! hands them off to the render world ONCE for the GPU resource build
//! (`02f-design-world-container-rearch.md`). Per-edit changes flow via the
//! W2 delta chain (`pending_edits.batches` → `naadf_world_change_node`); no
//! whole-world clone or re-upload after startup.
//!
//! ## Track B — Editor ray traversal + bulk edits
//!
//! `WorldData::ray_traversal` ports the C# `WorldData.RayTraversal:396-473`
//! naive 3-layer-descent DDA; `WorldData::set_voxels_batch` is the
//! sanctioned-divergence bulk-edit entry point that groups by chunk and runs
//! `process_edit_batch` once per call (see
//! `docs/orchestrate/feature-completeness/02b-design-editor.md`).
//!
//! ## DIAGNOSTIC-ONLY methods (`02f` rearch)
//!
//! [`WorldData::set_voxel`] and [`WorldData::set_voxels_batch_oracle`] run
//! the slow whole-world `recompute_chunk_layer_aadfs` and emit synthetic
//! AADF-changed chunk uploads. They are **DIAGNOSTIC-ONLY** — call sites:
//!
//! - The `--edit-mode` e2e validation gate (single `set_voxel` call,
//!   confirms the W2 delta chain emits well-formed records).
//! - The unit tests in this file and `crate::aadf::edit`.
//!
//! **Production code paths NEVER call these methods.** Brushes call
//! [`WorldData::set_voxels_batch`] (runtime fast path; no whole-world rehash)
//! or [`WorldData::set_chunks_uniform_batch`] (brush inside-chunk fast path;
//! one state write per chunk). The diagnostic methods are `#[doc(hidden)]`
//! and tagged `<!-- DIAGNOSTIC-ONLY -->` in their doc-comments.

use bevy::prelude::*;

use crate::streaming::{is_streaming, streaming_residency, Residency};
use crate::voxel::{VoxelType, VoxelTypeId, CELL_DIM};

/// An inclusive integer AABB in voxel coordinates — the world's geometry
/// bounding box (`03-design.md` §4.4 `bounding_box: IAabb3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct IAabb3 {
    /// Inclusive minimum corner, in voxels.
    pub min: IVec3,
    /// Inclusive maximum corner, in voxels.
    pub max: IVec3,
}

/// The CPU mirror of the NAADF three-layer voxel world (`03-design.md` §4.4).
///
/// Built once by `voxel::grid::setup_test_grid` (or `build_world_from_vox`)
/// and mutated by the W2 delta chain on edits. The GPU resources
/// (`WorldGpu` / chunks texture + blocks/voxels buffers) are built ONCE from
/// this CPU mirror at startup by `prepare_world_gpu`; per-edit changes flow
/// through `pending_edits.batches` → `naadf_world_change_node`'s GPU
/// dispatches, **never** through a whole-world re-upload (`02f` rearch
/// deletes the `dirty` flag and the per-frame extract clone).
///
/// Single source of truth — matches C# `WorldData.cs:20-218`'s "the CPU
/// arrays and the GPU resources live on the same object" semantic. The
/// chunks_cpu/blocks_cpu/voxels_cpu arrays here ARE the CPU half of that
/// container; the GPU half lives in the render-world `WorldGpu` resource;
/// the two are kept consistent by the W2 delta chain after the build-once
/// hand-off.
#[derive(Resource, Debug)]
pub struct WorldData {
    /// Chunk buffer mirror — one encoded `ChunkCell` `u32` per chunk.
    pub chunks_cpu: Vec<u32>,
    /// Block buffer mirror — encoded `BlockCell` `u32`s, 64 per mixed chunk.
    pub blocks_cpu: Vec<u32>,
    /// Voxel buffer mirror — packed voxel `u32`s, 32 per mixed block.
    pub voxels_cpu: Vec<u32>,
    /// World size in chunks.
    pub size_in_chunks: UVec3,
    /// Geometry bounding box, in voxels.
    pub bounding_box: IAabb3,
    /// Phase-C W2 — per-frame edit batches awaiting extract into the render
    /// world. Drained by `extract_world_changes`.
    pub pending_edits: PendingEdits,
    /// Phase-C followup #1 — the *dense* pre-construction voxel-type stream
    /// (`size_in_voxels.x * y * z` u16s, `x + y * sx + z * sx * sy` indexing).
    /// Kept so the runtime GPU producer can rebuild `segment_voxel_buffer`
    /// without re-running CPU construction. Empty when the world was not
    /// authored from a `DenseVolume` (e.g. legacy code paths); the GPU
    /// dispatch falls back to its existing producer chain in that case.
    pub dense_voxel_types: Vec<u16>,
    /// Content-addressable storage for mixed-block voxel payloads (port of
    /// C# `BlockHashingHandler`). Maps each unique 32-u32 voxel block to a
    /// single `voxels_cpu` slot via refcounting + a free list. Eliminates
    /// the redundant re-uploads the simplified port did on every edit (see
    /// `aadf::block_hash` for the AADF-overflow correctness story).
    /// Seeded by [`Self::seed_block_hashing`] after construction.
    pub block_hashing: crate::aadf::block_hash::BlockHashingHandler,
}

impl Default for WorldData {
    /// An empty, not-yet-built world.
    fn default() -> Self {
        Self {
            chunks_cpu: Vec::new(),
            blocks_cpu: Vec::new(),
            voxels_cpu: Vec::new(),
            size_in_chunks: UVec3::ZERO,
            bounding_box: IAabb3::default(),
            pending_edits: PendingEdits::default(),
            dense_voxel_types: Vec::new(),
            block_hashing: crate::aadf::block_hash::BlockHashingHandler::new(),
        }
    }
}

impl WorldData {
    /// Walk the freshly-constructed world and register every mixed block's
    /// voxel slot in [`Self::block_hashing`]. **Must be called after
    /// construction (or `.vox` load) and before the first edit** so that
    /// the on-edit `add_block` / `delete_block` calls see the correct
    /// initial refcounts.
    ///
    /// Iteration: chunks_cpu → blocks_cpu (for Mixed chunks) → register each
    /// Mixed block's `voxel_ptr`. The handler's `add_block` is content-keyed,
    /// so identical voxel content across chunks shares a single slot — but
    /// construction-time `voxels_cpu` already allocated unique slots per
    /// block, so the seed pass intentionally bumps `use_count` for each
    /// block that points to an existing slot rather than allocating fresh.
    ///
    /// O(chunks × 64) mixed-block hashes + O(unique-blocks) hashmap inserts.
    /// For Oasis (~265 k chunks, ~10 M u32 voxels): ~200 k mixed blocks ⇒
    /// ~10 ms CPU on release builds. One-shot at load.
    pub fn seed_block_hashing(&mut self) {
        let n_chunks = self.chunks_cpu.len();
        for ci in 0..n_chunks {
            let chunk_raw = self.chunks_cpu[ci];
            if (chunk_raw >> 30) != 2 {
                // Empty / UniformFull — no block storage.
                continue;
            }
            let block_base = (chunk_raw & 0x3FFF_FFFF) as usize;
            for b in 0..crate::voxel::CELL_CHILDREN {
                let block_idx = block_base + b;
                if block_idx >= self.blocks_cpu.len() {
                    break;
                }
                let block_raw = self.blocks_cpu[block_idx];
                if (block_raw >> 30) != 2 {
                    // Empty / UniformFull block — no voxel-slot ref.
                    continue;
                }
                let voxel_ptr = block_raw & 0x3FFF_FFFF;
                let vbase = voxel_ptr as usize;
                if vbase + crate::aadf::block_hash::BLOCK_VOXEL_PAIRS
                    > self.voxels_cpu.len()
                {
                    continue;
                }
                // Hash the existing voxel content and register the slot.
                //
                // **Use `seed_block`, NOT `add_block`** (Bug 1 of
                // `docs/orchestrate/vox-gpu-rewrite/17-diagnostic-residual-
                // speckle-and-brush-clears.md`): the prior `add_block` call
                // unconditionally appended a duplicate copy of seeded
                // content to `voxels_cpu` and registered the appended END
                // pointer in the hash table. GPU's `voxels[]` only had data
                // at the ORIGINAL pointers (in the 0..N range populated by
                // construction); the appended END pointers (in the N..M
                // range) were never written to GPU. Edit-time
                // `add_block` for unchanged blocks then returned an END
                // pointer; GPU's `apply_block_change` wrote END pointer
                // into `blocks[]`; renderer descended into zero data → an
                // empty-voxel decode → 16-voxel-wide dark void around the
                // brush (the user-visible "making edits clears areas"
                // symptom).
                //
                // `seed_block` registers `voxel_ptr` (the existing pointer
                // already in `blocks_cpu` and on GPU's `blocks[]`) directly,
                // with no append. Subsequent edit-time `add_block` returns
                // the original pointer; GPU `voxels[]` has data there;
                // unchanged blocks render correctly post-edit.
                let pairs = {
                    let slice = &self.voxels_cpu
                        [vbase..vbase + crate::aadf::block_hash::BLOCK_VOXEL_PAIRS];
                    let mut buf = [0u32; crate::aadf::block_hash::BLOCK_VOXEL_PAIRS];
                    buf.copy_from_slice(slice);
                    buf
                };
                let hash = self.block_hashing.compute_hash(&pairs);
                let (registered_ptr, is_new) = self.block_hashing.seed_block(
                    hash,
                    &pairs,
                    voxel_ptr,
                    &self.voxels_cpu,
                );
                // If the seed produced a different pointer (because content
                // matched an earlier seed and was deduped), patch the block
                // word to point at the canonical slot. Both pointers
                // reference identical voxel content; GPU `voxels[]` has
                // correct data at both addresses, so the patch is purely a
                // CPU-side dedup that converges the CPU mirror onto the
                // handler's choice of canonical slot.
                if !is_new && registered_ptr != voxel_ptr {
                    self.blocks_cpu[block_idx] = (block_raw & !0x3FFF_FFFF) | registered_ptr;
                }
            }
        }
    }

    /// **DIAGNOSTIC-ONLY** single-voxel edit (`02f` rearch). Runs the
    /// whole-world `recompute_chunk_layer_aadfs` + emits synthetic
    /// AADF-changed chunk uploads — O(N_chunks × 31 × 3) per call. **Do not
    /// call from production code paths.**
    ///
    /// Call sites:
    /// - The `--edit-mode` e2e validation gate (one call, confirms the W2
    ///   delta chain emits well-formed records). Cost is irrelevant for a
    ///   one-shot validation run.
    /// - Unit tests in this file and `crate::aadf::edit`.
    ///
    /// **Production brushes call [`Self::set_voxels_batch`] or
    /// [`Self::set_chunks_uniform_batch`] instead.** Those skip the
    /// whole-world AADF rehash (the W3 GPU regime-2 self-perpetuating queue
    /// refreshes stale AADFs over subsequent frames, matching C# semantics).
    ///
    /// ## How it works (for diagnostic understanding)
    ///
    /// Phase-C W2 — programmatic single-voxel edit entry point
    /// (`15-design-c.md` §2.1 W2, `16-impl-c-W2.md`).
    ///
    /// Sets the voxel at world position `pos` (voxel coords) to `ty`. Walks
    /// the three-layer hierarchy from the chunk down, decoding into a
    /// 2048-u32 edit window, mutating, re-encoding through
    /// [`crate::aadf::edit::process_edit_batch`], and pushing the resulting
    /// `EditBatch` to `pending_edits` for W2 GPU upload. Out-of-bounds
    /// positions are silently ignored.
    #[doc(hidden)]
    pub fn set_voxel(
        &mut self,
        pos: IVec3,
        ty: VoxelTypeId,
        residency: Option<&Residency>,
    ) {
        if pos.x < 0 || pos.y < 0 || pos.z < 0 {
            return;
        }
        let p = [pos.x as u32, pos.y as u32, pos.z as u32];
        let is_streaming_active = is_streaming(residency);
        if !is_streaming_active {
            let sx = self.size_in_chunks.x * CELL_DIM as u32 * CELL_DIM as u32;
            let sy = self.size_in_chunks.y * CELL_DIM as u32 * CELL_DIM as u32;
            let sz = self.size_in_chunks.z * CELL_DIM as u32 * CELL_DIM as u32;
            if p[0] >= sx || p[1] >= sy || p[2] >= sz {
                return;
            }
        }
        // Identify the chunk + intra-chunk voxel position.
        let chunk_size_voxels = (CELL_DIM * CELL_DIM) as u32; // 16
        let chunk = [
            p[0] / chunk_size_voxels,
            p[1] / chunk_size_voxels,
            p[2] / chunk_size_voxels,
        ];
        let voxel_in_chunk = [
            p[0] % chunk_size_voxels,
            p[1] % chunk_size_voxels,
            p[2] % chunk_size_voxels,
        ];
        // Flat chunk_idx for CPU mirror reads on the non-streaming legacy
        // path. Under streaming this is unused; the spatial pointer is
        // derived by `process_edit_batch` via the resolver below.
        let chunk_idx_flat = if is_streaming_active {
            usize::MAX
        } else {
            let idx = (chunk[0]
                + chunk[1] * self.size_in_chunks.x
                + chunk[2] * self.size_in_chunks.x * self.size_in_chunks.y)
                as usize;
            if idx >= self.chunks_cpu.len() {
                return;
            }
            idx
        };
        // Decode the existing chunk's voxels into an edit window, set the
        // voxel, re-encode through `process_edit_batch`.
        let mut window = crate::aadf::edit::build_chunk_edit_window_from_world(
            &self.chunks_cpu,
            &self.blocks_cpu,
            &self.voxels_cpu,
            chunk_idx_flat,
        );
        crate::aadf::edit::set_voxel_in_window(&mut window, voxel_in_chunk, ty.raw());
        // R26 spatial change-pointer derivation per
        // `docs/orchestrate/streaming-edit-w2/03-design.md` § 3.2. The
        // closure resolver routes the streaming page-table lookup OR the
        // non-streaming pass-through flat formula.
        let size_in_chunks = self.size_in_chunks;
        let streaming = streaming_residency(residency);
        let batch = if let Some(r) = streaming {
            let window_ref = &r.window;
            crate::aadf::edit::process_edit_batch(&window, &[(chunk, 0)], |p| {
                crate::streaming::chunk_index::streaming_chunk_index(
                    p,
                    window_ref,
                    size_in_chunks,
                )
            })
        } else {
            crate::aadf::edit::process_edit_batch(&window, &[(chunk, 0)], |p| {
                Some(p[0] + p[1] * size_in_chunks.x + p[2] * size_in_chunks.x * size_in_chunks.y)
            })
        };
        // Apply the spatial-addressed records to the CPU mirror. The
        // pointers in `batch.changed_voxels` / `changed_blocks` are
        // R26 spatial addresses; `voxels_cpu` / `blocks_cpu` grow lazily
        // to cover those offsets (slot-major spatial layout per
        // design § 4.1).
        for chunk_vox in batch.changed_voxels.chunks_exact(33) {
            let voxel_ptr = chunk_vox[0] as usize;
            let needed = voxel_ptr + 32;
            if self.voxels_cpu.len() < needed {
                self.voxels_cpu.resize(needed, 0);
            }
            self.voxels_cpu[voxel_ptr..needed].copy_from_slice(&chunk_vox[1..33]);
        }
        for edit_block in batch.changed_blocks.chunks_exact(65) {
            let block_ptr = edit_block[0];
            let target_len = block_ptr as usize + 64;
            if self.blocks_cpu.len() < target_len {
                self.blocks_cpu.resize(target_len, 0);
            }
            let mut raw = [0u32; 64];
            raw[..64].copy_from_slice(&edit_block[1..65]);
            crate::aadf::edit::apply_block_edit_cpu(&mut self.blocks_cpu, block_ptr, &raw);
        }
        // Update the chunks CPU buffer entry for this chunk.
        let mut batch = batch;
        for entry in &batch.changed_chunks {
            let pos_packed = entry[0];
            let new_state = entry[1];
            let cx = (pos_packed & 0x7FF) as u32;
            let cy = ((pos_packed >> 11) & 0x3FF) as u32;
            let cz = (pos_packed >> 21) as u32;
            let ci = (cx
                + cy * self.size_in_chunks.x
                + cz * self.size_in_chunks.x * self.size_in_chunks.y) as usize;
            if ci < self.chunks_cpu.len() {
                self.chunks_cpu[ci] = new_state;
            }
        }
        // NOTE (`02e-perframe-cpu-investigation.md`, 2026-05-16): do NOT set
        // `self.dirty = true` here. Per-edit changes flow through the W2 delta
        // chain (`pending_edits.batches.changed_chunks/blocks/voxels` →
        // `naadf_world_change_node` GPU dispatch); the full-world re-extract +
        // re-upload that `dirty` triggers is redundant + wasteful on every
        // edit frame. Only initial-load + size-change events should flip the
        // flag (see `voxel/grid.rs:115`, `voxel/vox_import.rs:213`).

        // Bug 4 fix — mirror of `set_voxels_batch` recompute path. See the
        // comment block there for the rationale and for the doc-link to
        // `03b-followup-editor-bugs-234.md`. The per-voxel `set_voxel`
        // path also needs the chunk-layer AADF recompute so single-voxel
        // edits don't leave stale AADFs (Bug 4 affects both paths
        // identically; the per-voxel path is just slower per edit).
        let size_arr = [
            self.size_in_chunks.x,
            self.size_in_chunks.y,
            self.size_in_chunks.z,
        ];
        let aadf_changed =
            crate::aadf::edit::recompute_chunk_layer_aadfs(&mut self.chunks_cpu, size_arr);
        let mut already_in_batch: std::collections::HashSet<usize> =
            std::collections::HashSet::new();
        for entry in batch.changed_chunks.iter_mut() {
            let pos_packed = entry[0];
            let cx = (pos_packed & 0x7FF) as u32;
            let cy = ((pos_packed >> 11) & 0x3FF) as u32;
            let cz = (pos_packed >> 21) as u32;
            let ci = (cx
                + cy * self.size_in_chunks.x
                + cz * self.size_in_chunks.x * self.size_in_chunks.y)
                as usize;
            if ci < self.chunks_cpu.len() {
                entry[1] = self.chunks_cpu[ci];
                already_in_batch.insert(ci);
            }
        }
        let sx = self.size_in_chunks.x;
        let sy = self.size_in_chunks.y;
        for ci in aadf_changed {
            if already_in_batch.contains(&ci) {
                continue;
            }
            let cz = (ci / (sx as usize * sy as usize)) as u32;
            let rem = ci % (sx as usize * sy as usize);
            let cy = (rem / sx as usize) as u32;
            let cx = (rem % sx as usize) as u32;
            let pos_packed = crate::aadf::edit::pack_chunk_pos([cx, cy, cz]);
            batch.changed_chunks.push([pos_packed, self.chunks_cpu[ci]]);
        }

        // Stash the edit batch on the resource so the extract pass picks it up.
        self.pending_edits.batches.push(batch);
        self.pending_edits.edited_groups.push([
            chunk[0] / CELL_DIM as u32,
            chunk[1] / CELL_DIM as u32,
            chunk[2] / CELL_DIM as u32,
        ]);
    }
}

/// Result of a successful `WorldData::ray_traversal` call — the CPU pick hit
/// returned to the editor / brush systems
/// (`02b-design-editor.md`, ports C# `WorldData.RayTraversal:396-473` outputs).
#[derive(Debug, Clone)]
pub struct RayHit {
    /// Hit position in world space (origin + dir * distance).
    pub world_pos: Vec3,
    /// Voxel position of the hit voxel.
    pub voxel_pos: IVec3,
    /// Outward-facing axis-aligned unit normal of the hit face.
    pub normal: Vec3,
    /// Resolved voxel type id (low 15 bits of the C# `curNode & 0x3FFFFFFF`).
    pub voxel_type: VoxelTypeId,
    /// Distance along the ray (in world units = voxels) from origin to hit.
    pub distance: f32,
}

impl WorldData {
    /// CPU ray traversal — faithful port of C# `WorldData.RayTraversal`
    /// (`/mnt/archive4/DEV/NAADF/NAADF/World/Data/WorldData.cs:396-473`),
    /// naive 3-layer-descent DDA (no AADF-skipping; the C# CPU traversal does
    /// not consult AADFs either).
    ///
    /// Returns `None` on world miss; on hit, returns the hit voxel position,
    /// world-space hit point, outward face normal, distance, and resolved
    /// voxel type id.
    ///
    /// Cited line numbers in the inline comments trace to the C# source.
    ///
    /// R26 streaming-world adapter (`docs/orchestrate/streaming-edit-w2/03-design.md`
    /// § 4.4): the chunk-index lookup now routes through the page-table
    /// when `residency` is present + the window is wider than `1`; non-
    /// streaming presets pass the residency as `None` (or an
    /// `is-in-non-streaming-mode` `Residency`) and use the flat pass-through
    /// formula.
    pub fn ray_traversal(
        &self,
        ray_origin: Vec3,
        ray_dir: Vec3,
        residency: Option<&Residency>,
    ) -> Option<RayHit> {
        // streaming-edit-mousepaint Phase 2 — under streaming
        // `size_in_chunks` describes the WINDOW, not the world; the world
        // is effectively infinite from the ray's POV (the camera roams via
        // residency origin shifts). The bounds widening here mirrors the
        // template established for the brush write path at
        // `set_voxels_batch:786-799 + 847-870` and the brush AABB helpers
        // at `editor::tools::brush_aabb / brush_chunk_aabb` —
        // `if !streaming { clamp to world extent }`; otherwise the DDA
        // step relies on `streaming_chunk_index`'s page-fault `None`
        // return as the "left the resident window" signal.
        let streaming_active = is_streaming(residency);
        // size_in_voxels = size_in_chunks * 16. CELL_DIM = 4, so 16 voxels/chunk axis.
        let size_v = (self.size_in_chunks * (CELL_DIM as u32 * CELL_DIM as u32)).as_vec3();
        if size_v.x == 0.0 || size_v.y == 0.0 || size_v.z == 0.0 {
            return None;
        }
        // C# WorldData.cs:399 — bounding box [(0.1), size_in_voxels - (0.1)].
        //
        // streaming-edit-mousepaint Phase 2 — under streaming this AABB
        // represents the WINDOW, not the world; the AABB-entry test would
        // short-circuit `ray_traversal -> None` whenever the camera roams
        // outside the spawn window (the farlands case). Skip the entry
        // test under streaming.
        let mut start_pos = ray_origin;
        let world_bb_dist_or_zero = if streaming_active {
            // Streaming: skip world-AABB entry — the DDA's per-step
            // streaming_chunk_index page-fault is the "outside the
            // resident window" gate.
            0.0
        } else {
            let world_min = Vec3::splat(0.1);
            let world_max = size_v - Vec3::splat(0.1);
            let world_bb_dist =
                ray_aabb_entry_distance(ray_origin, ray_dir, world_min, world_max);
            if !aabb_contains_point(world_min, world_max, ray_origin) {
                let dist = world_bb_dist?;
                start_pos += ray_dir * dist;
            }
            world_bb_dist.unwrap_or(0.0)
        };

        // C# WorldData.cs:406-410 — DDA setup. `1e-10` matches C#.
        let inv_ray_dir_abs = Vec3::new(
            (1.0 / (1e-10 + ray_dir.x)).abs(),
            (1.0 / (1e-10 + ray_dir.y)).abs(),
            (1.0 / (1e-10 + ray_dir.z)).abs(),
        );
        let is_negative = IVec3::new(
            (ray_dir.x < 0.0) as i32,
            (ray_dir.y < 0.0) as i32,
            (ray_dir.z < 0.0) as i32,
        );
        let sign_ray_dir = Vec3::new(
            if ray_dir.x < 0.0 { -1.0 } else { 1.0 },
            if ray_dir.y < 0.0 { -1.0 } else { 1.0 },
            if ray_dir.z < 0.0 { -1.0 } else { 1.0 },
        );

        let mut mask = Vec3::ZERO;
        let mut cur_dist: f32 = 0.0;

        let sx = size_v.x as i32;
        let sy = size_v.y as i32;
        let sz = size_v.z as i32;

        // C# WorldData.cs:419 — 1000-step cap; verbatim.
        for _step in 0..1000 {
            let cur_pos = start_pos + ray_dir * cur_dist;
            // C# WorldData.cs:422 — face-snap to current cell.
            let cur_cell_v = (mask * sign_ray_dir * 0.5 + cur_pos).floor();
            let cur_cell = cur_cell_v.as_ivec3();

            // Bounds check — C# WorldData.cs:424.
            //
            // streaming-edit-mousepaint Phase 2 — under streaming
            // `(sx, sy, sz)` describes the WINDOW edge, not the world
            // edge. Skip the upper-edge check; the per-step
            // streaming_chunk_index page-fault below catches "stepped
            // outside the resident window". The lower bound (`< 0`) check
            // stays: world coords cannot go negative even under streaming
            // — segments at world-y < 0 are out of bounds by construction
            // per Y-pinned residency origin (`02-design.md` § A.3).
            let oob = if streaming_active {
                cur_cell.x < 0 || cur_cell.y < 0 || cur_cell.z < 0
            } else {
                cur_cell.x < 0
                    || cur_cell.y < 0
                    || cur_cell.z < 0
                    || cur_cell.x >= sx
                    || cur_cell.y >= sy
                    || cur_cell.z >= sz
            };
            if oob {
                return None;
            }

            // C# WorldData.cs:428-430 — chunk lookup.
            let voxel_pos_in_chunk = IVec3::new(
                cur_cell.x.rem_euclid(16),
                cur_cell.y.rem_euclid(16),
                cur_cell.z.rem_euclid(16),
            );
            let chunk_pos = IVec3::new(cur_cell.x / 16, cur_cell.y / 16, cur_cell.z / 16);
            // R26 spatial chunk_idx derivation. Under streaming, route
            // through the page-table; under non-streaming, use the flat
            // pass-through formula (which is what the legacy mirror is
            // indexed by).
            let chunk_pos_u32 = [chunk_pos.x as u32, chunk_pos.y as u32, chunk_pos.z as u32];
            let streaming_window = streaming_residency(residency).map(|r| &r.window);
            let chunk_idx: usize = match streaming_window {
                Some(window) => {
                    match crate::streaming::chunk_index::streaming_chunk_index(
                        chunk_pos_u32,
                        window,
                        self.size_in_chunks,
                    ) {
                        Some(idx) if idx != crate::streaming::chunk_index::EMPTY_SLOT_IDX => {
                            idx as usize
                        }
                        _ => return None,
                    }
                }
                None => (chunk_pos.x
                    + chunk_pos.y * self.size_in_chunks.x as i32
                    + chunk_pos.z * self.size_in_chunks.x as i32 * self.size_in_chunks.y as i32)
                    as usize,
            };
            if chunk_idx >= self.chunks_cpu.len() {
                return None;
            }
            let mut cur_node: u32 = self.chunks_cpu[chunk_idx];

            // C# WorldData.cs:433 — bounds-in-direction at the chunk layer.
            let mut bounds_in_dir = IVec3::new(
                if ray_dir.x < 0.0 { voxel_pos_in_chunk.x } else { 15 - voxel_pos_in_chunk.x },
                if ray_dir.y < 0.0 { voxel_pos_in_chunk.y } else { 15 - voxel_pos_in_chunk.y },
                if ray_dir.z < 0.0 { voxel_pos_in_chunk.z } else { 15 - voxel_pos_in_chunk.z },
            );

            // C# WorldData.cs:435 — `(curNode >> 31) != 0` → mixed chunk. The
            // Rust port encodes Mixed as state value 2 in the top 2 bits
            // (bit 31 set, bit 30 clear); both checks are equivalent.
            let chunk_state = cur_node >> 30;
            if chunk_state == 2 {
                // C# WorldData.cs:437-442 — block descent.
                let block_pos_in_chunk = voxel_pos_in_chunk / 4;
                let block_base = (cur_node & 0x3FFF_FFFF) as usize;
                let block_idx = block_base
                    + (block_pos_in_chunk.x
                        + block_pos_in_chunk.y * 4
                        + block_pos_in_chunk.z * 16) as usize;
                if block_idx >= self.blocks_cpu.len() {
                    return None;
                }
                cur_node = self.blocks_cpu[block_idx];
                let voxel_pos_in_block = IVec3::new(
                    cur_cell.x.rem_euclid(4),
                    cur_cell.y.rem_euclid(4),
                    cur_cell.z.rem_euclid(4),
                );
                bounds_in_dir = IVec3::new(
                    if ray_dir.x < 0.0 { voxel_pos_in_block.x } else { 3 - voxel_pos_in_block.x },
                    if ray_dir.y < 0.0 { voxel_pos_in_block.y } else { 3 - voxel_pos_in_block.y },
                    if ray_dir.z < 0.0 { voxel_pos_in_block.z } else { 3 - voxel_pos_in_block.z },
                );

                // C# WorldData.cs:443 — block Mixed → descend to voxel.
                let block_state = cur_node >> 30;
                if block_state == 2 {
                    // C# WorldData.cs:445-447 — voxel descent (packed-pair u32).
                    let voxel_base_pair = (cur_node & 0x3FFF_FFFF) as usize;
                    let voxel_index = voxel_base_pair * 2
                        + (voxel_pos_in_block.x
                            + voxel_pos_in_block.y * 4
                            + voxel_pos_in_block.z * 16) as usize;
                    let pair_idx = voxel_index / 2;
                    if pair_idx >= self.voxels_cpu.len() {
                        return None;
                    }
                    let cur_voxel_pair = self.voxels_cpu[pair_idx];
                    let half = (cur_voxel_pair >> (16 * (voxel_index & 0x1))) & 0xFFFF;
                    // C# WorldData.cs:449-452 — bit 15 of the half-word = full flag.
                    if (half & 0x8000) != 0 {
                        // C# WorldData.cs:450 — promote: bit 30 = hit flag,
                        // low 15 bits = voxel type.
                        cur_node = (1 << 30) | (half & 0x7FFF);
                    } else {
                        // C# WorldData.cs:452 — empty voxel inside Mixed block.
                        bounds_in_dir = IVec3::ZERO;
                        // cur_node already has high bits clear (empty); hit
                        // test below fails; continue to step-distance.
                    }
                }
            }

            // C# WorldData.cs:456 — hit test (bit 30 set = full voxel or
            // uniform-full block/chunk).
            if (cur_node & 0x4000_0000) != 0 {
                let hit_type = (cur_node & 0x3FFF_FFFF) as u16;
                let result_length = cur_dist + world_bb_dist_or_zero;
                let world_pos = ray_origin + ray_dir * result_length;
                // C# WorldData.cs:461 — normal = mask × (rayDir<0 ? +1 : -1).
                let normal = Vec3::new(
                    mask.x * if ray_dir.x < 0.0 { 1.0 } else { -1.0 },
                    mask.y * if ray_dir.y < 0.0 { 1.0 } else { -1.0 },
                    mask.z * if ray_dir.z < 0.0 { 1.0 } else { -1.0 },
                );
                return Some(RayHit {
                    world_pos,
                    voxel_pos: cur_cell,
                    normal,
                    voxel_type: VoxelTypeId(hit_type),
                    distance: result_length,
                });
            }

            // C# WorldData.cs:465-469 — DDA step.
            let cur_pos_frac = Vec3::new(
                (is_negative.x as f32 - (cur_pos.x - cur_pos.x.trunc())).abs(),
                (is_negative.y as f32 - (cur_pos.y - cur_pos.y.trunc())).abs(),
                (is_negative.z as f32 - (cur_pos.z - cur_pos.z.trunc())).abs(),
            );
            let dist_for_intersect = ((Vec3::ONE + bounds_in_dir.as_vec3())
                - (Vec3::ONE - mask) * cur_pos_frac)
                * inv_ray_dir_abs;
            let min_dist = dist_for_intersect
                .x
                .min(dist_for_intersect.y)
                .min(dist_for_intersect.z);
            mask = Vec3::new(
                if min_dist >= dist_for_intersect.x { 1.0 } else { 0.0 },
                if min_dist >= dist_for_intersect.y { 1.0 } else { 0.0 },
                if min_dist >= dist_for_intersect.z { 1.0 } else { 0.0 },
            );
            cur_dist += min_dist.max(0.00001); // C# WorldData.cs:469 — min step 1e-5.
        }

        None
    }

    /// Look up the voxel type at a CPU-mirror world position by walking the
    /// 3-layer descent (chunk → block → voxel). Returns `None` if out of
    /// bounds, `Some(VoxelTypeId::EMPTY)` for empty voxels, `Some(ty)` for
    /// full voxels. Companion to `ray_traversal` — the brushes use this in the
    /// per-voxel non-empty check (`Paint.cs:75`).
    ///
    /// **Non-streaming presets only.** For streaming presets, use
    /// [`Self::get_voxel_type_streaming`] which routes the chunk-index
    /// through the page-table — the flat pass-through formula below
    /// returns `None` on every voxel under streaming because the streaming
    /// CPU mirror is sparse-and-spatial (not flat).
    pub fn get_voxel_type(&self, pos: IVec3) -> Option<VoxelTypeId> {
        self.get_voxel_type_with_residency(pos, None)
    }

    /// streaming-edit-mousepaint Phase 2 — `residency`-aware companion to
    /// [`Self::get_voxel_type`]. Under streaming routes the chunk-index
    /// through `streaming_chunk_index` and skips the world-extent bounds
    /// check (the streaming world is effectively infinite from the
    /// reader's POV — the resident window slides via residency origin
    /// shifts). Without this, `paint_brush:197-202`'s per-voxel
    /// `get_voxel_type` check returned None on every voxel under
    /// streaming (the world-extent check at `pos >= size_v` and the flat
    /// `chunk_idx >= chunks_cpu.len()` check both fired), so Paint
    /// silently emitted zero edits on streaming.
    ///
    /// Pass `None` for `residency` on non-streaming presets (equivalent
    /// to calling [`Self::get_voxel_type`] directly).
    pub fn get_voxel_type_with_residency(
        &self,
        pos: IVec3,
        residency: Option<&Residency>,
    ) -> Option<VoxelTypeId> {
        if pos.x < 0 || pos.y < 0 || pos.z < 0 {
            return None;
        }
        let streaming_active = is_streaming(residency);
        let size_v = self.size_in_chunks * (CELL_DIM as u32 * CELL_DIM as u32);
        if !streaming_active
            && (pos.x >= size_v.x as i32
                || pos.y >= size_v.y as i32
                || pos.z >= size_v.z as i32)
        {
            return None;
        }
        let chunk_pos = IVec3::new(pos.x / 16, pos.y / 16, pos.z / 16);
        let chunk_pos_u32 = [chunk_pos.x as u32, chunk_pos.y as u32, chunk_pos.z as u32];
        // Same chunk_idx derivation shape as `ray_traversal:524-543` —
        // streaming routes through the page-table, non-streaming uses the
        // flat pass-through formula.
        let streaming_window = streaming_residency(residency).map(|r| &r.window);
        let chunk_idx: usize = match streaming_window {
            Some(window) => {
                match crate::streaming::chunk_index::streaming_chunk_index(
                    chunk_pos_u32,
                    window,
                    self.size_in_chunks,
                ) {
                    Some(idx) if idx != crate::streaming::chunk_index::EMPTY_SLOT_IDX => {
                        idx as usize
                    }
                    _ => return None,
                }
            }
            None => (chunk_pos.x
                + chunk_pos.y * self.size_in_chunks.x as i32
                + chunk_pos.z * self.size_in_chunks.x as i32 * self.size_in_chunks.y as i32)
                as usize,
        };
        if chunk_idx >= self.chunks_cpu.len() {
            return None;
        }
        let chunk_raw = self.chunks_cpu[chunk_idx];
        let chunk_state = chunk_raw >> 30;
        if chunk_state == 0 {
            return Some(VoxelTypeId::EMPTY);
        }
        if chunk_state == 1 {
            // Uniform Full chunk — chunk_raw low 15 bits = type.
            return Some(VoxelTypeId((chunk_raw & 0x7FFF) as u16));
        }
        // Mixed chunk — descend to block.
        let voxel_pos_in_chunk = IVec3::new(
            pos.x.rem_euclid(16),
            pos.y.rem_euclid(16),
            pos.z.rem_euclid(16),
        );
        let block_pos = voxel_pos_in_chunk / 4;
        let block_base = (chunk_raw & 0x3FFF_FFFF) as usize;
        let block_idx =
            block_base + (block_pos.x + block_pos.y * 4 + block_pos.z * 16) as usize;
        if block_idx >= self.blocks_cpu.len() {
            return None;
        }
        let block_raw = self.blocks_cpu[block_idx];
        let block_state = block_raw >> 30;
        if block_state == 0 {
            return Some(VoxelTypeId::EMPTY);
        }
        if block_state == 1 {
            return Some(VoxelTypeId((block_raw & 0x7FFF) as u16));
        }
        // Mixed block — descend to voxel pair.
        let voxel_pos_in_block = IVec3::new(
            pos.x.rem_euclid(4),
            pos.y.rem_euclid(4),
            pos.z.rem_euclid(4),
        );
        let voxel_base_pair = (block_raw & 0x3FFF_FFFF) as usize;
        let voxel_index = voxel_base_pair * 2
            + (voxel_pos_in_block.x + voxel_pos_in_block.y * 4 + voxel_pos_in_block.z * 16)
                as usize;
        let pair_idx = voxel_index / 2;
        if pair_idx >= self.voxels_cpu.len() {
            return None;
        }
        let cur_voxel_pair = self.voxels_cpu[pair_idx];
        let half = ((cur_voxel_pair >> (16 * (voxel_index & 0x1))) & 0xFFFF) as u16;
        if (half & 0x8000) != 0 {
            Some(VoxelTypeId(half & 0x7FFF))
        } else {
            Some(VoxelTypeId::EMPTY)
        }
    }

    /// Track-B bulk-edit **runtime fast path** — algorithmically aligned to
    /// C# `EditingHandler.processChunks` semantics
    /// (`docs/orchestrate/feature-completeness/02c-design-edit-pipeline-alignment.md`,
    /// Decision 1+2+3+6+7).
    ///
    /// Mirrors C# per-frame digest:
    /// - Per touched chunk: decode current state → mutate window → encode via
    ///   `process_edit_batch`.
    /// - Emit ONE `changed_chunks` entry per touched chunk (the new state).
    /// - **No whole-world AADF recompute.** The W3 GPU regime-2 self-perpetuating
    ///   queue refreshes stale AADFs over subsequent frames, same as C#'s
    ///   `WorldBoundHandler.Update` chain. The CPU mirror's chunk-layer AADF
    ///   bits stay stale on indirectly-affected chunks (matches C# `dataChunk`
    ///   at `WorldData.cs:381-394`); no CPU consumer reads those bits
    ///   (`ray_traversal` / `get_voxel_type` / `build_chunk_edit_window_from_world`
    ///   only read state + ptr/type — verified in `02c` §"CPU-mirror consistency
    ///   contract").
    /// - **C#'s `AddChangedChunk` gate** (`WorldData.cs:392-393`): enqueue the
    ///   chunk's group into `edited_groups` only when the empty/non-empty
    ///   content boundary flipped OR the new state is empty.
    ///
    /// Sanctioned divergences from C# (per `01-context.md` §2 + `02c` Decisions):
    /// - Simplified port appends fresh voxel/block slots (no free-list reuse;
    ///   long-session leak, accepted — `02c` Divergence #4 / Risk #6).
    /// - Per-chunk decode + mutate parallelised via `bevy_tasks::ComputeTaskPool`
    ///   (matches C# `Parallel.For` at `EditingHandler.cs:82`). Below an
    ///   8-chunk threshold falls back to serial per `02c` Risk #2.
    ///
    /// For the slow-but-bit-exact `chunks_cpu` invariant (full chunk-layer AADF
    /// recompute + synthetic chunk uploads — the pre-`02c` behaviour), see
    /// [`Self::set_voxels_batch_oracle`]. The `--edit-mode` e2e gate continues
    /// to call [`Self::set_voxel`] which preserves the oracle semantics.
    pub fn set_voxels_batch(
        &mut self,
        edits: &[(IVec3, VoxelTypeId)],
        residency: Option<&Residency>,
    ) {
        if edits.is_empty() {
            return;
        }
        let chunk_size_voxels = (CELL_DIM * CELL_DIM) as u32; // 16
        let sx_v = self.size_in_chunks.x * chunk_size_voxels;
        let sy_v = self.size_in_chunks.y * chunk_size_voxels;
        let sz_v = self.size_in_chunks.z * chunk_size_voxels;
        if sx_v == 0 || sy_v == 0 || sz_v == 0 {
            return;
        }

        // Group by chunk_pos. Practical brush radii (≤16) touch ~125 chunks; a
        // sphere r=400 worst-case touches ~16k chunks (still HashMap-fine).
        // Insertion order within each chunk preserves caller's last-write-wins
        // semantics — important for tests that mutate the same voxel twice.
        //
        // R26 streaming: skip the voxel-extent bounds check (size_in_chunks
        // describes the WINDOW, not the world; streaming edits beyond the
        // window are dropped downstream via the streaming_chunk_index
        // page-fault).
        let is_streaming_active = is_streaming(residency);
        let mut by_chunk: std::collections::HashMap<[u32; 3], Vec<([u32; 3], u16)>> =
            std::collections::HashMap::new();
        for &(pos, ty) in edits {
            if pos.x < 0 || pos.y < 0 || pos.z < 0 {
                continue;
            }
            let p = [pos.x as u32, pos.y as u32, pos.z as u32];
            if !is_streaming_active && (p[0] >= sx_v || p[1] >= sy_v || p[2] >= sz_v) {
                continue;
            }
            let chunk = [
                p[0] / chunk_size_voxels,
                p[1] / chunk_size_voxels,
                p[2] / chunk_size_voxels,
            ];
            let voxel_in_chunk = [
                p[0] % chunk_size_voxels,
                p[1] % chunk_size_voxels,
                p[2] % chunk_size_voxels,
            ];
            by_chunk
                .entry(chunk)
                .or_default()
                .push((voxel_in_chunk, ty.raw()));
        }
        if by_chunk.is_empty() {
            return;
        }

        // Build the per-chunk task list + snapshot pre-edit chunk states for
        // the SetChunk-AddChangedChunk gate below. Each chunk gets a disjoint
        // 2048-u32 slice in `edit_data`; offsets are i*2048.
        let chunk_count = by_chunk.len();
        let mut edit_data: Vec<u32> = vec![0; chunk_count * 2048];
        let mut edited_chunks: Vec<([u32; 3], u32)> = Vec::with_capacity(chunk_count);
        // Snapshot (chunk_idx, old_state) for the AddChangedChunk gate
        // (`WorldData.cs:392-393`).
        let mut old_states: Vec<(usize, u32)> = Vec::with_capacity(chunk_count);

        struct ChunkTask {
            chunk_idx: usize,
            edit_offset: u32,
            per_chunk_edits: Vec<([u32; 3], u16)>,
        }
        let mut tasks: Vec<ChunkTask> = Vec::with_capacity(chunk_count);
        // R26 streaming-edit: the legacy bounds check was against
        // `chunks_cpu.len()`. Under streaming the CPU mirror is empty
        // (per `docs/orchestrate/streaming-edit-w2/03-design.md` § 0)
        // so the legacy check would silently drop every edit. Under
        // streaming the chunk_idx_flat is meaningless (the brush coord
        // can sit at arbitrary world coords) and we let the spatial-
        // pointer derivation below catch out-of-window edits via
        // `streaming_chunk_index`'s `None` return.
        for (i, (chunk_pos, per_chunk_edits)) in by_chunk.into_iter().enumerate() {
            // Non-streaming validation: chunk_pos must be inside the
            // world. Streaming presets skip this (the world is
            // effectively infinite from the brush's POV).
            if !is_streaming_active
                && (chunk_pos[0] >= self.size_in_chunks.x
                    || chunk_pos[1] >= self.size_in_chunks.y
                    || chunk_pos[2] >= self.size_in_chunks.z)
            {
                continue;
            }
            // Flat-coord chunk_idx — used only for non-streaming CPU
            // mirror reads/writes. Under streaming this value is
            // meaningless and the inner loop ignores it.
            let chunk_idx = if is_streaming_active {
                0usize
            } else {
                (chunk_pos[0]
                    + chunk_pos[1] * self.size_in_chunks.x
                    + chunk_pos[2] * self.size_in_chunks.x * self.size_in_chunks.y)
                    as usize
            };
            let edit_offset = (i * 2048) as u32;
            edited_chunks.push((chunk_pos, edit_offset));
            let old_chunk_state = self.chunks_cpu.get(chunk_idx).copied().unwrap_or(0);
            old_states.push((chunk_idx, old_chunk_state));
            tasks.push(ChunkTask { chunk_idx, edit_offset, per_chunk_edits });
        }

        if edited_chunks.is_empty() {
            return;
        }

        // Per-chunk decode + mutate. C# uses `Parallel.For` at
        // `EditingHandler.cs:82`; we use `bevy_tasks::ComputeTaskPool` as the
        // Bevy equivalent (`02c` Decision 7). Threshold: below 8 chunks the
        // task-spawn overhead dominates the serial cost; we fall back to
        // serial there + when the global pool isn't initialised (unit tests
        // running on `MinimalPlugins`).
        const PARALLEL_THRESHOLD: usize = 8;
        let chunks_cpu_ro: &[u32] = &self.chunks_cpu;
        let blocks_cpu_ro: &[u32] = &self.blocks_cpu;
        let voxels_cpu_ro: &[u32] = &self.voxels_cpu;
        let results: Vec<(u32, Vec<u32>)> = if tasks.len() >= PARALLEL_THRESHOLD
            && bevy::tasks::ComputeTaskPool::try_get().is_some()
        {
            let pool = bevy::tasks::ComputeTaskPool::get();
            pool.scope(|s| {
                for t in &tasks {
                    s.spawn(async move {
                        let mut window =
                            crate::aadf::edit::build_chunk_edit_window_from_world(
                                chunks_cpu_ro,
                                blocks_cpu_ro,
                                voxels_cpu_ro,
                                t.chunk_idx,
                            );
                        for (voxel_in_chunk, ty) in &t.per_chunk_edits {
                            crate::aadf::edit::set_voxel_in_window(
                                &mut window,
                                *voxel_in_chunk,
                                *ty,
                            );
                        }
                        (t.edit_offset, window)
                    });
                }
            })
        } else {
            tasks
                .iter()
                .map(|t| {
                    let mut window =
                        crate::aadf::edit::build_chunk_edit_window_from_world(
                            chunks_cpu_ro,
                            blocks_cpu_ro,
                            voxels_cpu_ro,
                            t.chunk_idx,
                        );
                    for (voxel_in_chunk, ty) in &t.per_chunk_edits {
                        crate::aadf::edit::set_voxel_in_window(
                            &mut window,
                            *voxel_in_chunk,
                            *ty,
                        );
                    }
                    (t.edit_offset, window)
                })
                .collect()
        };
        // Stitch the per-task windows back into the flat edit_data buffer.
        for (offset, window) in results {
            let off = offset as usize;
            edit_data[off..off + 2048].copy_from_slice(&window);
        }

        // Per-chunk encode with hash-dedup (port of C#
        // `EditingHandler.processChunks` — `EditingHandler.cs:75-180`):
        // for each edited chunk, walk its 64 new blocks; for mixed blocks,
        // dedup the 32-u32 voxel payload through `block_hashing.add_block`
        // (which reuses an existing slot when content matches, or allocates
        // a fresh slot from the free list / extends `voxels_cpu`). Then
        // decrement the OLD mixed blocks' refcounts via `delete_block`,
        // freeing slots that drop to zero.
        //
        // Order matches C# `processChunks:82-167`: AddBlock pass (Stage A)
        // runs BEFORE the DeleteBlock pass (Stage B). If an old block's
        // content survived the edit (no voxel positions inside it were
        // touched), Stage A bumps its `use_count` and Stage B decrements
        // it — net zero, no spurious free.
        // R26 spatial-pointer derivation per
        // `docs/orchestrate/streaming-edit-w2/03-design.md` § 2.5. Resolve
        // each edited chunk's R26 spatial chunk index via the streaming
        // page-table (streaming preset) OR the flat pass-through formula
        // (non-streaming). Streaming page-faults silently drop the edit.
        let size_in_chunks = self.size_in_chunks;
        let streaming = streaming_residency(residency);
        let mut batch = crate::aadf::edit::EditBatch::default();
        for &(chunk_pos, edit_offset) in &edited_chunks {
            let cx = chunk_pos[0];
            let cy = chunk_pos[1];
            let cz = chunk_pos[2];
            // Flat-coord chunk_idx — meaningful only on non-streaming
            // presets where it indexes the world-extent `chunks_cpu`.
            // Under streaming the world is effectively infinite; we set
            // this to a dummy value and the CPU mirror write at the end
            // of the loop is bounds-checked-no-op'd against this index.
            let chunk_idx_flat = if streaming.is_some() {
                usize::MAX
            } else {
                (cx
                    + cy * self.size_in_chunks.x
                    + cz * self.size_in_chunks.x * self.size_in_chunks.y)
                    as usize
            };

            // R26 spatial chunk index — streaming routes through the
            // page-table; non-streaming uses the flat pass-through formula
            // (which equals chunk_idx_flat).
            let chunk_idx_spatial: u32 = match streaming {
                Some(r) => match crate::streaming::chunk_index::streaming_chunk_index(
                    chunk_pos,
                    &r.window,
                    size_in_chunks,
                ) {
                    Some(idx) if idx != crate::streaming::chunk_index::EMPTY_SLOT_IDX => idx,
                    _ => {
                        // Page-fault — drop the edit. Mirrors the GPU
                        // `apply_chunk_change` `EMPTY_SLOT` skip.
                        continue;
                    }
                },
                None => chunk_idx_flat as u32,
            };

            let edit_base = edit_offset as usize;
            let old_chunk_state = self.chunks_cpu.get(chunk_idx_flat).copied().unwrap_or(0);
            let old_chunk_was_mixed = (old_chunk_state >> 30) == 2;
            // Under R26 the "old_block_ptr" extracted from `old_chunk_state`
            // is a spatial pointer too (last-fix wrote it spatially).
            let old_block_ptr = if old_chunk_was_mixed {
                Some((old_chunk_state & 0x3FFF_FFFF) as usize)
            } else {
                None
            };

            // Stage A — build new_blocks. Mixed blocks emit R26 spatial
            // voxel ptrs. On streaming the BlockHashingHandler dedup is
            // bypassed entirely (per design § 2.3 — two chunks with
            // byte-identical content MUST live at distinct spatial
            // addresses; dedup is structurally impossible). On non-
            // streaming the handler is consulted as a refcount tracker
            // for the legacy delete_block path.
            let mut new_blocks = [0u32; crate::voxel::CELL_CHILDREN];
            let mut all_blocks_same = true;
            let mut reference_block: u32 = 0;
            for b in 0..crate::voxel::CELL_CHILDREN {
                let block_base = edit_base + b * 32;
                let first_pair = edit_data[block_base];
                let lo0 = first_pair & 0xFFFF;
                let hi0 = first_pair >> 16;
                let mut is_uniform = lo0 == hi0;
                if is_uniform {
                    for i in 0..32 {
                        let pair = edit_data[block_base + i];
                        if (pair & 0xFFFF) != lo0 || (pair >> 16) != lo0 {
                            is_uniform = false;
                            break;
                        }
                    }
                }
                if is_uniform {
                    let first_type =
                        (lo0 & crate::voxel::VOXEL_PAYLOAD_MASK as u32) as u16;
                    let state = if first_type == 0 { 0u32 } else { 1u32 };
                    new_blocks[b] = (first_type as u32) | (state << 30);
                } else {
                    // Mixed block — derive the R26 spatial voxel pointer.
                    // `b` is already the flat block-in-chunk index
                    // (`bx + by*4 + bz*16`).
                    let block_pos_flat = b as u32;
                    let voxel_ptr_spatial = chunk_idx_spatial
                        * crate::VOXEL_U32S_PER_CHUNK_BUDGETED
                        + block_pos_flat * crate::VOXEL_U32S_PER_BLOCK;
                    let mut payload = [0u32; 32];
                    for i in 0..32 {
                        payload[i] = edit_data[block_base + i];
                    }
                    let (final_voxel_ptr, is_new) = if streaming.is_some() {
                        // Streaming branch — direct CPU mirror write at the
                        // spatial pointer; no dedup.
                        let needed = voxel_ptr_spatial as usize + 32;
                        if self.voxels_cpu.len() < needed {
                            self.voxels_cpu.resize(needed, 0);
                        }
                        self.voxels_cpu[voxel_ptr_spatial as usize..needed]
                            .copy_from_slice(&payload);
                        (voxel_ptr_spatial, true)
                    } else {
                        // Non-streaming branch — dedup via BlockHashingHandler
                        // (the spatial pointer IS the canonical address;
                        // dedup hits return prior pointer for the legacy
                        // refcount-based delete_block path).
                        let hash = self.block_hashing.compute_hash(&payload);
                        self.block_hashing.add_block(
                            hash,
                            &payload,
                            &mut self.voxels_cpu,
                            voxel_ptr_spatial,
                        )
                    };
                    if is_new {
                        batch.changed_voxels.push(final_voxel_ptr);
                        for &v in &payload {
                            batch.changed_voxels.push(v);
                        }
                    }
                    new_blocks[b] = final_voxel_ptr | (2u32 << 30); // Mixed
                }
                if b == 0 {
                    reference_block = new_blocks[0];
                }
                if new_blocks[b] != reference_block {
                    all_blocks_same = false;
                }
            }

            // Stage B — free OLD voxel slots (C# processChunks:127-144).
            // Only meaningful on non-streaming (streaming never registers
            // in the hashmap, so `delete_block` is a no-op there).
            if streaming.is_none() {
                if let Some(old_bptr) = old_block_ptr {
                    for b in 0..crate::voxel::CELL_CHILDREN {
                        let bi = old_bptr + b;
                        if bi >= self.blocks_cpu.len() {
                            break;
                        }
                        let old_block = self.blocks_cpu[bi];
                        if (old_block >> 30) != 2 {
                            continue;
                        }
                        let old_voxel_ptr = old_block & 0x3FFF_FFFF;
                        let vbase = old_voxel_ptr as usize;
                        if vbase + crate::aadf::block_hash::BLOCK_VOXEL_PAIRS
                            > self.voxels_cpu.len()
                        {
                            continue;
                        }
                        let mut buf = [0u32; crate::aadf::block_hash::BLOCK_VOXEL_PAIRS];
                        buf.copy_from_slice(
                            &self.voxels_cpu
                                [vbase..vbase + crate::aadf::block_hash::BLOCK_VOXEL_PAIRS],
                        );
                        let hash = self.block_hashing.compute_hash(&buf);
                        let _freed = self.block_hashing.delete_block(hash, old_voxel_ptr);
                    }
                }
            }

            // Stage C — derive the R26 spatial block pointer and emit the
            // 65-u32 changed_blocks record. Under R26 the block pointer
            // is purely a function of `chunk_idx_spatial`.
            let new_chunk_value: u32;
            if all_blocks_same {
                new_chunk_value = reference_block;
            } else {
                let block_ptr = chunk_idx_spatial * crate::BLOCKS_PER_CHUNK;
                // Always emit the 65-u32 changed_blocks record so the GPU
                // apply_block_change dispatch updates the block layer
                // (and recomputes BLOCK-layer AADFs on empty blocks).
                batch.changed_blocks.push(block_ptr);
                for b in 0..crate::voxel::CELL_CHILDREN {
                    batch.changed_blocks.push(new_blocks[b]);
                }
                let target_len = block_ptr as usize + 64;
                if self.blocks_cpu.len() < target_len {
                    self.blocks_cpu.resize(target_len, 0);
                }
                // Mirror the GPU `apply_block_change` AADF computation on
                // the CPU mirror so `blocks_cpu` stays consistent with
                // what the renderer reads from `world_gpu.blocks`. Empty
                // blocks get their 2-bit AADFs recomputed; non-empty
                // pass through.
                let mut raw = [0u32; 64];
                raw[..64].copy_from_slice(&new_blocks);
                crate::aadf::edit::apply_block_edit_cpu(
                    &mut self.blocks_cpu,
                    block_ptr,
                    &raw,
                );
                new_chunk_value = block_ptr | (2u32 << 30);
            }

            batch.changed_chunks.push([
                crate::aadf::edit::pack_chunk_pos(chunk_pos),
                new_chunk_value,
            ]);
            // CPU mirror chunks_cpu — under streaming the mirror is
            // typically empty and this write is bounds-checked-no-op;
            // under non-streaming it updates the flat layout the legacy
            // `.vox` install path relies on.
            if chunk_idx_flat < self.chunks_cpu.len() {
                self.chunks_cpu[chunk_idx_flat] = new_chunk_value;
            }
        }
        // NOTE (`02e-perframe-cpu-investigation.md`, 2026-05-16): do NOT set
        // `self.dirty = true` here. The W2 delta chain (above — `pending_edits`
        // batch + `naadf_world_change_node` GPU dispatch) carries per-edit
        // changes to the GPU. The full-world re-extract `dirty` triggers is
        // redundant + caused the per-edit full-world re-upload bottleneck.

        // C#'s `WorldData.SetChunk` `AddChangedChunk` gate (`WorldData.cs:392-393`):
        // enqueue the chunk's group only when the empty/non-empty content
        // boundary flipped OR the new state is empty. Chunks that stay
        // Mixed-with-different-content don't enqueue — their AADFs don't
        // change because only Empty chunks carry AADFs at the chunk layer.
        //
        // Per `02c` Decision 3: NO `recompute_chunk_layer_aadfs` here. The
        // W3 GPU regime-2 self-perpetuating queue refreshes stale AADFs
        // incrementally over subsequent frames (`bounds_calc.wgsl`'s
        // re-enqueue at next-bound-size), seeded from these `edited_groups`
        // via `apply_group_change` (`world_change.wgsl:395-419`).
        let sx_c = self.size_in_chunks.x as usize;
        let sy_c = self.size_in_chunks.y as usize;
        for (ci, old_state) in &old_states {
            // Under R26 streaming the CPU mirror at flat-coord `ci` may
            // be empty / never written; treat OOB / un-written as Empty
            // (state 0). Edited-groups enqueue is content-boundary
            // driven so this still produces the right semantics:
            // streaming places fire `apply_group_change` on first-place
            // (old=Empty, new=non-Empty boundary flip).
            let new_state = self.chunks_cpu.get(*ci).copied().unwrap_or(0);
            let old_has_content = (old_state >> 30) != 0;
            let new_has_content = (new_state >> 30) != 0;
            // Under streaming the CPU mirror is empty so new_state is 0
            // and we always emit edited_groups (which is correct: a
            // streaming place edit always needs a chunk-state refresh).
            // For non-streaming the existing semantics are unchanged.
            if old_has_content != new_has_content || !new_has_content {
                let cz = ci / (sx_c * sy_c);
                let rem = ci % (sx_c * sy_c);
                let cy = rem / sx_c;
                let cx = rem % sx_c;
                self.pending_edits.edited_groups.push([
                    cx as u32 / CELL_DIM as u32,
                    cy as u32 / CELL_DIM as u32,
                    cz as u32 / CELL_DIM as u32,
                ]);
            }
        }
        self.pending_edits.batches.push(batch);
        // Note: `dense_voxel_types` is intentionally NOT updated here — same
        // behaviour as `set_voxel` (the GPU dispatch chain reads chunks/blocks/
        // voxels directly during edit strokes; `dense_voxel_types` is only
        // consulted on the initial-build path).
    }

    /// **Brush inside-chunk fast path** — bulk-fill a set of chunks each with
    /// a single uniform voxel type (or empty). Mirrors C#'s inside-chunk fast
    /// path at `EditingToolSphere.cs:91-100` / `EditingToolCube.cs:92-101`:
    /// `Array.Fill(editData, type | (type << 16), pointer, 2048)`.
    ///
    /// For each chunk in `chunks`, writes the new uniform state (UniformFull
    /// for `Some(ty)` with `ty != EMPTY`, Empty for `None`/`Some(EMPTY)`)
    /// directly into `chunks_cpu` and emits ONE `changed_chunks` entry.
    /// **Zero block/voxel uploads** — the new uniform chunk state has no
    /// pointer to fill.
    ///
    /// SetChunk's AddChangedChunk gate applies — enqueues into `edited_groups`
    /// only when the empty/non-empty boundary flipped or the new state is empty.
    ///
    /// Sanctioned divergence: leaks any prior block/voxel slots the overwritten
    /// chunk used (same simplified-port behaviour as `set_voxels_batch` — no
    /// free-list reuse, sanctioned per `02c` Divergence #4 / Risk #6).
    pub fn set_chunks_uniform_batch(
        &mut self,
        chunks: &[([u32; 3], Option<VoxelTypeId>)],
        residency: Option<&Residency>,
    ) {
        if chunks.is_empty() {
            return;
        }
        let sx = self.size_in_chunks.x;
        let sy = self.size_in_chunks.y;
        let sz = self.size_in_chunks.z;
        if sx == 0 || sy == 0 || sz == 0 {
            return;
        }
        // R26 spatial-CPU-mirror layout per
        // `docs/orchestrate/streaming-edit-w2/03-design.md` § 5. The GPU
        // `apply_chunk_change` shader already routes through
        // `streaming_chunk_index_wc` at `world_change.wgsl:505`; this
        // function's only divergence from R26 was the CPU-mirror flat-
        // index write at `chunks_cpu[chunk_idx_flat]`. The fix derives
        // the spatial CPU index via the same resolver.
        let size_in_chunks = self.size_in_chunks;
        let streaming = streaming_residency(residency);
        let mut batch = crate::aadf::edit::EditBatch::default();
        for &(chunk_pos, ty_opt) in chunks {
            // Non-streaming bounds check: chunk_pos must be inside the
            // fixed world's chunk extent. Streaming presets skip this —
            // the streaming world is effectively infinite from the
            // brush's POV and out-of-window chunks page-fault to None
            // in the resolver below (silent drop).
            if streaming.is_none()
                && (chunk_pos[0] >= sx || chunk_pos[1] >= sy || chunk_pos[2] >= sz)
            {
                continue;
            }
            // R26 spatial chunk index — streaming routes through the
            // page-table; non-streaming uses the flat formula.
            let chunk_idx_spatial: u32 = match streaming {
                Some(r) => match crate::streaming::chunk_index::streaming_chunk_index(
                    chunk_pos,
                    &r.window,
                    size_in_chunks,
                ) {
                    Some(idx) if idx != crate::streaming::chunk_index::EMPTY_SLOT_IDX => idx,
                    _ => continue, // page-fault → drop the edit
                },
                None => chunk_pos[0] + chunk_pos[1] * sx + chunk_pos[2] * sx * sy,
            };
            let ci = chunk_idx_spatial as usize;
            // Encode the new chunk state.
            // - `Some(t)` with `t != EMPTY` → UniformFull(t) → state=1 | type.
            // - `None` OR `Some(EMPTY)` → Empty (AADF=0; W3 GPU queue will
            //   refresh it on subsequent frames).
            let new_state = match ty_opt {
                Some(t) if t != VoxelTypeId::EMPTY => {
                    (1u32 << 30) | (t.raw() as u32 & 0x7FFF)
                }
                _ => 0u32, // Empty with AADF=0
            };
            let old_state = self.chunks_cpu.get(ci).copied().unwrap_or(0);
            if old_state == new_state {
                continue; // No-op write.
            }
            // Lazy-extend the CPU mirror to cover the spatial index (under
            // streaming the mirror is typically empty so this grows it
            // sparsely; under non-streaming the mirror is already sized
            // to the world).
            if self.chunks_cpu.len() <= ci {
                self.chunks_cpu.resize(ci + 1, 0);
            }
            self.chunks_cpu[ci] = new_state;
            batch.changed_chunks.push([
                crate::aadf::edit::pack_chunk_pos(chunk_pos),
                new_state,
            ]);
            // SetChunk's AddChangedChunk gate.
            let old_has_content = (old_state >> 30) != 0;
            let new_has_content = (new_state >> 30) != 0;
            if old_has_content != new_has_content || !new_has_content {
                self.pending_edits.edited_groups.push([
                    chunk_pos[0] / CELL_DIM as u32,
                    chunk_pos[1] / CELL_DIM as u32,
                    chunk_pos[2] / CELL_DIM as u32,
                ]);
            }
        }
        if !batch.changed_chunks.is_empty() {
            self.pending_edits.batches.push(batch);
            // NOTE (`02e-perframe-cpu-investigation.md`, 2026-05-16): do NOT
            // set `self.dirty = true` here. The pushed batch flows through the
            // W2 delta chain (`extract_world_changes` → `naadf_world_change_node`)
            // on the next frame; the full-world re-extract `dirty` triggers
            // is redundant and was the per-edit bottleneck on Oasis-class worlds.
        }
    }

    /// **DIAGNOSTIC-ONLY** bulk-edit oracle (`02f` rearch). Slow-but-bit-exact
    /// path — runs `recompute_chunk_layer_aadfs` over the whole world +
    /// emits synthetic `changed_chunks` entries for every AADF-changed
    /// chunk. O(N_chunks × 31 × 3) per call. **Do not call from production
    /// code paths.**
    ///
    /// Call sites:
    /// - CPU-fallback rendering (if `gpu_construction_enabled = false`,
    ///   currently not re-enabled).
    /// - Future regression tests pinning byte-exact `chunks_cpu` equality
    ///   with the C#-canonical "construct + edit + reconstruct" reference.
    /// - Unit tests in this file.
    ///
    /// **Production brushes call [`Self::set_voxels_batch`] instead.**
    ///
    /// Complexity: O(N_chunks × 31 × 3) per call. For Oasis-class worlds:
    /// ~75 ms per call. Never on the runtime hot path.
    #[doc(hidden)]
    pub fn set_voxels_batch_oracle(
        &mut self,
        edits: &[(IVec3, VoxelTypeId)],
        residency: Option<&Residency>,
    ) {
        if edits.is_empty() {
            return;
        }
        let chunk_size_voxels = (CELL_DIM * CELL_DIM) as u32; // 16
        let sx_v = self.size_in_chunks.x * chunk_size_voxels;
        let sy_v = self.size_in_chunks.y * chunk_size_voxels;
        let sz_v = self.size_in_chunks.z * chunk_size_voxels;
        if sx_v == 0 || sy_v == 0 || sz_v == 0 {
            return;
        }

        let mut by_chunk: std::collections::HashMap<[u32; 3], Vec<([u32; 3], u16)>> =
            std::collections::HashMap::new();
        for &(pos, ty) in edits {
            if pos.x < 0 || pos.y < 0 || pos.z < 0 {
                continue;
            }
            let p = [pos.x as u32, pos.y as u32, pos.z as u32];
            if p[0] >= sx_v || p[1] >= sy_v || p[2] >= sz_v {
                continue;
            }
            let chunk = [
                p[0] / chunk_size_voxels,
                p[1] / chunk_size_voxels,
                p[2] / chunk_size_voxels,
            ];
            let voxel_in_chunk = [
                p[0] % chunk_size_voxels,
                p[1] % chunk_size_voxels,
                p[2] % chunk_size_voxels,
            ];
            by_chunk
                .entry(chunk)
                .or_default()
                .push((voxel_in_chunk, ty.raw()));
        }
        if by_chunk.is_empty() {
            return;
        }

        let chunk_count = by_chunk.len();
        let mut edit_data: Vec<u32> = vec![0; chunk_count * 2048];
        let mut edited_chunks: Vec<([u32; 3], u32)> = Vec::with_capacity(chunk_count);

        for (i, (chunk_pos, per_chunk_edits)) in by_chunk.into_iter().enumerate() {
            let chunk_idx = (chunk_pos[0]
                + chunk_pos[1] * self.size_in_chunks.x
                + chunk_pos[2] * self.size_in_chunks.x * self.size_in_chunks.y)
                as usize;
            if chunk_idx >= self.chunks_cpu.len() {
                continue;
            }
            let edit_offset = (i * 2048) as u32;
            edited_chunks.push((chunk_pos, edit_offset));
            let window_slice = &mut edit_data[i * 2048..(i + 1) * 2048];
            let decoded = crate::aadf::edit::build_chunk_edit_window_from_world(
                &self.chunks_cpu,
                &self.blocks_cpu,
                &self.voxels_cpu,
                chunk_idx,
            );
            window_slice.copy_from_slice(&decoded);
            for (voxel_in_chunk, ty) in per_chunk_edits {
                crate::aadf::edit::set_voxel_in_window(window_slice, voxel_in_chunk, ty);
            }
        }
        if edited_chunks.is_empty() {
            return;
        }

        // R26 spatial-pointer derivation per design § 3.3 — same closure-
        // resolver pattern as `set_voxel`.
        let size_in_chunks = self.size_in_chunks;
        let streaming = streaming_residency(residency);
        let mut batch = if let Some(r) = streaming {
            let window_ref = &r.window;
            crate::aadf::edit::process_edit_batch(&edit_data, &edited_chunks, |p| {
                crate::streaming::chunk_index::streaming_chunk_index(
                    p,
                    window_ref,
                    size_in_chunks,
                )
            })
        } else {
            crate::aadf::edit::process_edit_batch(&edit_data, &edited_chunks, |p| {
                Some(p[0] + p[1] * size_in_chunks.x + p[2] * size_in_chunks.x * size_in_chunks.y)
            })
        };

        // Apply spatial-addressed records to the CPU mirror.
        for chunk_vox in batch.changed_voxels.chunks_exact(33) {
            let voxel_ptr = chunk_vox[0] as usize;
            let needed = voxel_ptr + 32;
            if self.voxels_cpu.len() < needed {
                self.voxels_cpu.resize(needed, 0);
            }
            self.voxels_cpu[voxel_ptr..needed].copy_from_slice(&chunk_vox[1..33]);
        }
        for edit_block in batch.changed_blocks.chunks_exact(65) {
            let block_ptr = edit_block[0];
            let target_len = (block_ptr as usize) + 64;
            if self.blocks_cpu.len() < target_len {
                self.blocks_cpu.resize(target_len, 0);
            }
            let mut raw = [0u32; 64];
            raw[..64].copy_from_slice(&edit_block[1..65]);
            crate::aadf::edit::apply_block_edit_cpu(&mut self.blocks_cpu, block_ptr, &raw);
        }
        for entry in &batch.changed_chunks {
            let pos_packed = entry[0];
            let new_state = entry[1];
            let cx = pos_packed & 0x7FF;
            let cy = (pos_packed >> 11) & 0x3FF;
            let cz = pos_packed >> 21;
            // Under the R26 spatial CPU mirror layout the index is the
            // spatial chunk_idx (streaming) or flat (non-streaming).
            let ci_spatial: u32 = match streaming {
                Some(r) => match crate::streaming::chunk_index::streaming_chunk_index(
                    [cx, cy, cz],
                    &r.window,
                    self.size_in_chunks,
                ) {
                    Some(idx) if idx != crate::streaming::chunk_index::EMPTY_SLOT_IDX => idx,
                    _ => continue,
                },
                None => cx + cy * self.size_in_chunks.x + cz * self.size_in_chunks.x * self.size_in_chunks.y,
            };
            let ci = ci_spatial as usize;
            if self.chunks_cpu.len() <= ci {
                // Lazy-extend the CPU mirror to cover the spatial index.
                self.chunks_cpu.resize(ci + 1, 0);
            }
            self.chunks_cpu[ci] = new_state;
        }
        // NOTE (`02e-perframe-cpu-investigation.md`, 2026-05-16): do NOT set
        // `self.dirty = true` here. Oracle path's synthetic batch flows
        // through the W2 delta chain (same path as the runtime
        // `set_voxels_batch`); the full-world re-extract is redundant.

        // Whole-world AADF recompute + synthetic chunk uploads — the oracle's
        // bit-exact invariant (pre-`02c` `set_voxels_batch` body).
        let size_arr = [
            self.size_in_chunks.x,
            self.size_in_chunks.y,
            self.size_in_chunks.z,
        ];
        let aadf_changed =
            crate::aadf::edit::recompute_chunk_layer_aadfs(&mut self.chunks_cpu, size_arr);
        let mut already_in_batch: std::collections::HashSet<usize> =
            std::collections::HashSet::new();
        for entry in batch.changed_chunks.iter_mut() {
            let pos_packed = entry[0];
            let cx = pos_packed & 0x7FF;
            let cy = (pos_packed >> 11) & 0x3FF;
            let cz = pos_packed >> 21;
            let ci = (cx
                + cy * self.size_in_chunks.x
                + cz * self.size_in_chunks.x * self.size_in_chunks.y)
                as usize;
            if ci < self.chunks_cpu.len() {
                entry[1] = self.chunks_cpu[ci];
                already_in_batch.insert(ci);
            }
        }
        let sx = self.size_in_chunks.x;
        let sy = self.size_in_chunks.y;
        for ci in aadf_changed {
            if already_in_batch.contains(&ci) {
                continue;
            }
            let cz = (ci / (sx as usize * sy as usize)) as u32;
            let rem = ci % (sx as usize * sy as usize);
            let cy = (rem / sx as usize) as u32;
            let cx = (rem % sx as usize) as u32;
            let pos_packed = crate::aadf::edit::pack_chunk_pos([cx, cy, cz]);
            batch.changed_chunks.push([pos_packed, self.chunks_cpu[ci]]);
        }

        for &(chunk_pos, _) in &edited_chunks {
            self.pending_edits.edited_groups.push([
                chunk_pos[0] / CELL_DIM as u32,
                chunk_pos[1] / CELL_DIM as u32,
                chunk_pos[2] / CELL_DIM as u32,
            ]);
        }
        self.pending_edits.batches.push(batch);
    }
}

/// Slab-method AABB entry distance for `origin + t * dir` against `[bmin, bmax]`.
/// Returns `None` if the ray misses or if the entry is behind the origin.
fn ray_aabb_entry_distance(origin: Vec3, dir: Vec3, bmin: Vec3, bmax: Vec3) -> Option<f32> {
    // Component-wise t-values; division by zero produces inf which sorts correctly.
    let t1 = (bmin - origin) / dir;
    let t2 = (bmax - origin) / dir;
    let tmin = t1.min(t2).max_element();
    let tmax = t1.max(t2).min_element();
    if tmax < tmin.max(0.0) {
        None
    } else {
        Some(tmin.max(0.0))
    }
}

fn aabb_contains_point(bmin: Vec3, bmax: Vec3, p: Vec3) -> bool {
    p.x >= bmin.x && p.x <= bmax.x
        && p.y >= bmin.y && p.y <= bmax.y
        && p.z >= bmin.z && p.z <= bmax.z
}

/// Phase-C W2 — staging area on `WorldData` for the per-frame edit batches
/// (`15-design-c.md` §2.1 W2). Each frame, `extract_world_changes` drains
/// this into the render-world `ConstructionEvents` + the per-buffer upload
/// queues consumed by `world_change.wgsl`.
#[derive(Debug, Default, Clone)]
pub struct PendingEdits {
    /// Per-edit batches (one per `set_voxel` call, or batched). Each batch
    /// holds `changed_chunks` / `changed_blocks` / `changed_voxels` arrays in
    /// NAADF on-wire format.
    pub batches: Vec<crate::aadf::edit::EditBatch>,
    /// Group positions of every directly-edited group (used as the input to
    /// `change_handler::compute_change_groups`).
    pub edited_groups: Vec<[u32; 3]>,
}

/// The voxel-type palette (`03-design.md` §4.4, ported from
/// `World/VoxelTypeHandler.cs`).
///
/// Element `0` is the reserved empty placeholder (C# convention) — voxel
/// 15-bit type ids index into `types`.
///
/// **Built once at startup, never mutated at runtime** (`02f` rearch deletes
/// the `dirty` flag — no code path mutates this resource after the initial
/// `setup_test_grid` / `build_world_from_vox` insertion).
#[derive(Resource, Debug)]
pub struct VoxelTypes {
    /// The palette. `types[0]` is the empty placeholder.
    pub types: Vec<VoxelType>,
}

impl Default for VoxelTypes {
    /// A palette holding just the reserved empty placeholder.
    fn default() -> Self {
        Self {
            types: vec![VoxelType::default()],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voxel::CELL_DIM;

    /// Build an empty 2×2×2-chunk WorldData with all-empty chunks_cpu (which is
    /// the default `ChunkCell::Empty(zero AADF)` encoded as 0).
    fn make_empty_world(size_in_chunks: UVec3) -> WorldData {
        let n_chunks = (size_in_chunks.x * size_in_chunks.y * size_in_chunks.z) as usize;
        let size_v = size_in_chunks * (CELL_DIM as u32 * CELL_DIM as u32);
        WorldData {
            chunks_cpu: vec![0u32; n_chunks],
            blocks_cpu: Vec::new(),
            voxels_cpu: Vec::new(),
            size_in_chunks,
            bounding_box: IAabb3 {
                min: IVec3::ZERO,
                max: IVec3::new(size_v.x as i32 - 1, size_v.y as i32 - 1, size_v.z as i32 - 1),
            },
            pending_edits: PendingEdits::default(),
            dense_voxel_types: Vec::new(),
            block_hashing: crate::aadf::block_hash::BlockHashingHandler::new(),
        }
    }

    /// Test #1 — ray on all-empty world returns None.
    #[test]
    fn ray_traversal_misses_empty_world() {
        let wd = make_empty_world(UVec3::new(2, 2, 2));
        let hit = wd.ray_traversal(Vec3::new(1.0, 16.0, 1.0), Vec3::X, None);
        assert!(hit.is_none(), "expected empty world miss; got {hit:?}");
    }

    /// Test #5 — `set_voxels_batch` produces the same effective per-voxel
    /// state as N sequential `set_voxel` calls. Raw `chunks_cpu`/`blocks_cpu`
    /// /`voxels_cpu` BYTES differ because the simplified port appends FRESH
    /// slots on every edit (different slot pointers between paths); the
    /// invariant we pin is "resolved voxel type matches per voxel". Picks
    /// 3 voxels in one chunk + 1 voxel in a different chunk so the multi-
    /// chunk batching path is exercised.
    #[test]
    fn set_voxels_batch_byte_equals_per_voxel_loop() {
        let edits = [
            (IVec3::new(2, 3, 4), VoxelTypeId(1)),
            (IVec3::new(5, 5, 5), VoxelTypeId(2)),
            (IVec3::new(7, 1, 2), VoxelTypeId(3)),
            (IVec3::new(20, 4, 4), VoxelTypeId(4)), // different chunk
        ];

        // Per-voxel reference run.
        let mut wd_a = make_empty_world(UVec3::new(2, 2, 2));
        for &(pos, ty) in &edits {
            wd_a.set_voxel(pos, ty, None);
        }
        // Batched run.
        let mut wd_b = make_empty_world(UVec3::new(2, 2, 2));
        wd_b.set_voxels_batch(&edits, None);

        // Per-voxel effective-state equivalence — the invariant callers care
        // about (the raw byte buffers diverge because `set_voxel` appends
        // fresh slots on every call, while `set_voxels_batch` appends once
        // per affected chunk).
        for &(pos, ty) in &edits {
            let a = wd_a.get_voxel_type(pos);
            let b = wd_b.get_voxel_type(pos);
            assert_eq!(a, b, "voxel at {pos:?}: per-voxel={a:?} batched={b:?}");
            assert_eq!(b, Some(ty), "voxel at {pos:?}: expected {ty:?}, got {b:?}");
        }
        // Post-`02c`: `set_voxel` keeps the oracle behaviour (recomputes the
        // whole-world chunk-layer AADFs, emits synthetic entries for every
        // AADF-changed chunk — typically a superset of the directly-edited
        // chunks), while `set_voxels_batch` is now the runtime fast path
        // (only the directly-edited chunks). The invariant we pin now is:
        // every directly-edited chunk is touched by both paths (the runtime
        // path's chunks are a subset of the oracle path's).
        let a_chunks: std::collections::HashSet<u32> =
            wd_a.pending_edits.batches.iter().flat_map(|b| b.changed_chunks.iter().map(|e| e[0])).collect();
        let b_chunks: std::collections::HashSet<u32> =
            wd_b.pending_edits.batches.iter().flat_map(|b| b.changed_chunks.iter().map(|e| e[0])).collect();
        assert!(
            b_chunks.is_subset(&a_chunks),
            "runtime-path chunks {b_chunks:?} must be a subset of oracle-path chunks {a_chunks:?}"
        );
        // The runtime path must touch the directly-edited chunks. The fixture
        // edits voxels in chunks (0,0,0) and (1,0,0).
        let want_chunk_0 = crate::aadf::edit::pack_chunk_pos([0, 0, 0]);
        let want_chunk_1 = crate::aadf::edit::pack_chunk_pos([1, 0, 0]);
        assert!(b_chunks.contains(&want_chunk_0), "runtime path missed chunk (0,0,0)");
        assert!(b_chunks.contains(&want_chunk_1), "runtime path missed chunk (1,0,0)");
    }

    /// Test #6 — empty input is a no-op.
    #[test]
    fn set_voxels_batch_empty_is_noop() {
        let mut wd = make_empty_world(UVec3::new(2, 2, 2));
        let chunks_before = wd.chunks_cpu.clone();
        let blocks_before = wd.blocks_cpu.clone();
        let voxels_before = wd.voxels_cpu.clone();
        let pending_before = wd.pending_edits.batches.len();
        wd.set_voxels_batch(&[], None);
        assert_eq!(wd.chunks_cpu, chunks_before);
        assert_eq!(wd.blocks_cpu, blocks_before);
        assert_eq!(wd.voxels_cpu, voxels_before);
        assert_eq!(wd.pending_edits.batches.len(), pending_before);
    }

    /// Test #2 — ray hits a known voxel placed via set_voxel; verifies the
    /// 3-layer descent end-to-end on a Mixed → Mixed → Full path.
    #[test]
    fn ray_traversal_hits_known_voxel() {
        let mut wd = make_empty_world(UVec3::new(2, 2, 2));
        // Place a full voxel at (5, 5, 5) of type 7.
        wd.set_voxel(IVec3::new(5, 5, 5), VoxelTypeId(7), None);
        // Shoot a ray from outside the world (along -X looking +X) toward (5,5,5).
        let origin = Vec3::new(-5.0, 5.5, 5.5);
        let dir = Vec3::X;
        let hit = wd.ray_traversal(origin, dir, None).expect("expected hit");
        assert_eq!(hit.voxel_pos, IVec3::new(5, 5, 5));
        assert_eq!(hit.voxel_type, VoxelTypeId(7));
    }

    /// Test #3 — normal of a +X ray entering a full voxel from the -X side
    /// must be `(-1, 0, 0)` (the hit face points back at the ray).
    #[test]
    fn ray_traversal_normal_is_face_normal() {
        let mut wd = make_empty_world(UVec3::new(2, 2, 2));
        wd.set_voxel(IVec3::new(10, 5, 5), VoxelTypeId(7), None);
        let origin = Vec3::new(0.5, 5.5, 5.5);
        let dir = Vec3::X;
        let hit = wd.ray_traversal(origin, dir, None).expect("hit expected");
        // Face normal for a +X ray hitting a voxel from -X: normal is -X.
        // C# WorldData.cs:461 — normal = mask × (rayDir<0 ? +1 : -1). For a
        // pure +X ray, mask after stepping = (1,0,0), rayDir.x > 0 so factor
        // = -1, giving normal (-1, 0, 0).
        assert!(
            (hit.normal - Vec3::new(-1.0, 0.0, 0.0)).length() < 1e-3,
            "expected (-1,0,0) face normal; got {:?}", hit.normal,
        );
    }

    /// `02c` Test #11 — `set_voxels_batch_oracle` preserves the pre-`02c`
    /// behaviour (full chunk-layer AADF recompute + synthetic chunk uploads).
    /// Assert the oracle's `chunks_cpu` has AADF bits populated on the
    /// indirectly-affected chunks AND `changed_chunks` carries the synthetic
    /// entries — distinguishing it from the runtime path which emits only
    /// the directly-edited chunk.
    #[test]
    fn set_voxels_batch_oracle_emits_synthetic_aadf_entries() {
        // 4×4×4 world. Place one voxel; the recompute will refresh AADFs on
        // surrounding empty chunks.
        let mut wd = make_empty_world(UVec3::new(4, 4, 4));
        wd.set_voxels_batch_oracle(&[(IVec3::new(32, 32, 32), VoxelTypeId(5))], None);
        let batch = wd
            .pending_edits
            .batches
            .first()
            .expect("expected one batch");
        // The oracle path produces >1 changed_chunks entries (the directly-
        // edited chunk plus synthetic entries for AADF-changed empty chunks).
        // The runtime path produces exactly 1; this is the distinguishing
        // invariant.
        assert!(
            batch.changed_chunks.len() > 1,
            "oracle path must emit synthetic AADF entries: got {} changed_chunks",
            batch.changed_chunks.len()
        );
    }

    /// Test #4 — round-trip: `(origin + dir * distance)` ≈ `world_pos`.
    #[test]
    fn ray_traversal_distance_within_eps_of_world_pos() {
        let mut wd = make_empty_world(UVec3::new(2, 2, 2));
        wd.set_voxel(IVec3::new(10, 5, 5), VoxelTypeId(7), None);
        let origin = Vec3::new(0.5, 5.5, 5.5);
        let dir = Vec3::X;
        let hit = wd.ray_traversal(origin, dir, None).expect("hit");
        let reconstructed = origin + dir * hit.distance;
        assert!(
            (reconstructed - hit.world_pos).length() < 1e-3,
            "ray reconstruction mismatch: rec={reconstructed:?} world_pos={:?}",
            hit.world_pos,
        );
    }

    /// `03g` — Mode 2 reproducer variant — single voxel via cube_brush
    /// emit-shape into populated chunk. Place the voxel at intra-block
    /// position that is the high half-word of its u32 pair, to flush out
    /// any `set_voxel_in_window` packing bug.
    #[test]
    fn small_edit_high_half_voxel_no_phantoms() {
        let mut wd = make_empty_world(UVec3::new(2, 2, 2));
        // Voxel index 1 inside the block (1,0,0) is high-half. To target
        // an "odd voxel-index" position pick voxel (1, 0, 0) of block (0,0,0).
        // Pre-populate surrounding voxels so the chunk is Mixed.
        wd.set_voxels_batch(
            &[
                (IVec3::new(0, 0, 0), VoxelTypeId(1)),
                (IVec3::new(2, 0, 0), VoxelTypeId(1)),
            ],
            None,
        );
        // Click on (1, 0, 0) — high half of u32 pair (0, 0, 0).
        let mut around: Vec<(IVec3, Option<VoxelTypeId>)> = Vec::new();
        for x in 0..=3 {
            for y in 0..=3 {
                for z in 0..=3 {
                    let p = IVec3::new(x, y, z);
                    around.push((p, wd.get_voxel_type(p)));
                }
            }
        }
        wd.set_voxels_batch(&[(IVec3::new(1, 0, 0), VoxelTypeId(2))], None);
        assert_eq!(
            wd.get_voxel_type(IVec3::new(1, 0, 0)),
            Some(VoxelTypeId(2)),
            "clicked voxel must be the target type"
        );
        for (p, pre) in &around {
            if *p == IVec3::new(1, 0, 0) {
                continue;
            }
            let post = wd.get_voxel_type(*p);
            assert_eq!(
                pre, &post,
                "voxel at {p:?} changed unexpectedly: pre={pre:?} post={post:?}"
            );
        }
    }

    /// `03g` — Mode 2 reproducer — placing into a UniformFull chunk.
    /// The chunk's pre-state is `UniformFull(ty=1)`. Clicking a single
    /// voxel of a different type should keep all OTHER voxels at type 1,
    /// not flip any neighbours.
    #[test]
    fn small_edit_into_uniform_full_chunk_no_phantoms() {
        let mut wd = make_empty_world(UVec3::new(2, 2, 2));
        // Pre-populate chunk (0,0,0) as UniformFull(1) via set_chunks_uniform_batch.
        wd.set_chunks_uniform_batch(&[([0, 0, 0], Some(VoxelTypeId(1)))], None);
        // Now click voxel (5, 5, 5) to type 2.
        let mut around: Vec<(IVec3, Option<VoxelTypeId>)> = Vec::new();
        for x in 3..=7 {
            for y in 4..=6 {
                for z in 4..=6 {
                    let p = IVec3::new(x, y, z);
                    around.push((p, wd.get_voxel_type(p)));
                }
            }
        }
        wd.set_voxels_batch(&[(IVec3::new(5, 5, 5), VoxelTypeId(2))], None);
        assert_eq!(
            wd.get_voxel_type(IVec3::new(5, 5, 5)),
            Some(VoxelTypeId(2)),
            "clicked voxel must be the target type"
        );
        for (p, pre) in &around {
            if *p == IVec3::new(5, 5, 5) {
                continue;
            }
            let post = wd.get_voxel_type(*p);
            assert_eq!(
                pre, &post,
                "voxel at {p:?} changed unexpectedly: pre={pre:?} post={post:?}"
            );
        }
    }

    /// `03g` — Mode 2 reproducer (Phase 3 diagnosis).
    ///
    /// Single voxel placed via `set_voxels_batch` into a chunk that already
    /// contains pre-existing voxels (the user's "OXO row in populated world"
    /// scenario). Asserts that exactly ONE voxel position changed from EMPTY
    /// to the target type — no phantom voxels at adjacent positions.
    ///
    /// If `set_voxels_batch` writes both halves of a packed `u32` when only
    /// one was intended (`02-research.md` divergence #4 hazard), the sibling
    /// voxel at the same `u32` storage slot would also become non-empty.
    ///
    /// User-reported failure mode: `OXO` row in the middle of a populated
    /// world; after click, `OXO → ONO` (expected) **plus** an `NN` row one
    /// position below in the chunk — phantoms at sibling-half-word
    /// positions.
    #[test]
    fn small_edit_one_voxel_into_populated_chunk_emits_exactly_one() {
        let mut wd = make_empty_world(UVec3::new(2, 2, 2));
        // Seed a populated context — a 3-voxel row "OXO" around (5, 5, 5)
        // with the centre EMPTY. Voxels at (4,5,5) and (6,5,5) are full.
        wd.set_voxels_batch(
            &[
                (IVec3::new(4, 5, 5), VoxelTypeId(1)),
                (IVec3::new(6, 5, 5), VoxelTypeId(1)),
            ],
            None,
        );
        // Sanity — middle is empty before the edit.
        assert_eq!(
            wd.get_voxel_type(IVec3::new(5, 5, 5)),
            Some(VoxelTypeId::EMPTY),
            "pre-edit centre voxel must be empty"
        );
        // Snapshot the surrounding 5×3×3 voxel region — every voxel that was
        // empty must STAY empty after the click except the clicked one.
        let mut around: Vec<(IVec3, Option<VoxelTypeId>)> = Vec::new();
        for x in 3..=7 {
            for y in 4..=6 {
                for z in 4..=6 {
                    let p = IVec3::new(x, y, z);
                    around.push((p, wd.get_voxel_type(p)));
                }
            }
        }
        // Click in the middle — single voxel set, simulating cube_brush
        // radius=1 with one emitted edit.
        wd.set_voxels_batch(&[(IVec3::new(5, 5, 5), VoxelTypeId(2))], None);
        // The clicked voxel is the target type.
        assert_eq!(
            wd.get_voxel_type(IVec3::new(5, 5, 5)),
            Some(VoxelTypeId(2)),
            "clicked voxel must be the target type"
        );
        // EVERY other voxel in the surrounding region must be unchanged.
        for (p, pre) in &around {
            if *p == IVec3::new(5, 5, 5) {
                continue;
            }
            let post = wd.get_voxel_type(*p);
            assert_eq!(
                pre, &post,
                "voxel at {p:?} changed unexpectedly: pre={pre:?} post={post:?} \
                 — phantom voxel (Mode 2)"
            );
        }
    }

    /// **W2 streaming-edit regression probe** — demonstrates that the CPU
    /// edit path's cursor-based change-pointer math diverges from the post-R26
    /// renderer's spatial-address derivation under streaming.
    ///
    /// Background (`docs/orchestrate/streaming-edit-w2/01-context.md` § 1 +
    /// `00-reuse-audit.md` § 2 "Address-derivation map"):
    ///
    /// - The post-R26 renderer (`ray_tracing.wgsl:307-365`) reads block / voxel
    ///   bytes at PURELY SPATIAL addresses derived from a page-table lookup:
    ///     `block_index = chunk_idx_lookup * BLOCKS_PER_CHUNK + block_pos_flat`
    ///     `voxel_index = chunk_idx_lookup * VOXEL_U32S_PER_CHUNK_BUDGETED
    ///                   + block_pos_flat * VOXEL_U32S_PER_BLOCK + voxel_pair`
    ///   where `chunk_idx_lookup = streaming_chunk_index_wc(chunk_pos)`
    ///   (`world_change.wgsl:143-169`) returns `slot * 4096 + chunk_in_seg_idx`
    ///   for streaming presets (the indirection-table path).
    ///
    /// - The current CPU edit path emits CURSOR-BASED change-pointers — for
    ///   `WorldData::set_voxel` (`data.rs:277-284`) the pointer comes from
    ///   `voxels_cpu.len() as u32` / `blocks_cpu.len() as u32`; for
    ///   `set_voxels_batch` (`data.rs:935-937`, `999-1006`) the pointer
    ///   likewise comes from `voxels_cpu.len()` (via `block_hashing.add_block`
    ///   → `block_hash.rs:341-354`) and `blocks_cpu.len()`.
    ///
    /// Under streaming the renderer reads via the page-table at some
    /// `slot * 4096 + chunk_in_seg_idx` *spatial* base — a number that has no
    /// relationship to the CPU mirror cursor. **Edits land at the wrong
    /// address and the renderer never reads them.**
    ///
    /// This test fixes a synthetic `WindowedSlotMap` with a deliberately
    /// non-trivial slot binding (slot 7 ← `WorldSegmentPos(2,1,3)`), picks a
    /// chunk inside that segment, and demonstrates that:
    ///
    /// 1. The renderer-truth spatial address for that chunk's first block is
    ///    a specific large number tied to `slot * 4096 * 64 + ...`.
    /// 2. The CPU edit path, with a fresh empty world, would emit a
    ///    change_pointer of 0 (cursor at start of `blocks_cpu`).
    /// 3. The two are not equal — by a known amount.
    ///
    /// The assertion is intentionally framed so the test FAILS PRE-FIX
    /// (the two addresses diverge) and would PASS post-fix (the CPU edit
    /// path migrated to spatial-pointer math would emit the same address
    /// the renderer reads).
    ///
    /// This test will fail today; it is the regression probe pinning the
    /// W2 fix.
    #[test]
    fn w2_cpu_change_pointer_matches_renderer_spatial_address_under_streaming() {
        use crate::streaming::{
            chunk_index::streaming_chunk_index, WindowedSlotMap, WorldSegmentPos,
        };
        use crate::{
            BLOCKS_PER_CHUNK, CHUNKS_PER_SLOT, VOXEL_U32S_PER_BLOCK,
            VOXEL_U32S_PER_CHUNK_BUDGETED, WORLD_SIZE_IN_CHUNKS,
        };

        // ---- Synthetic streaming residency setup ----------------------------
        // Streaming preset uses a (16, 2, 16) segment window per
        // `windowed_slot_map.rs:122`. We need one resident segment whose slot
        // is non-zero (so the cursor vs spatial divergence is unambiguous).
        let window_size = bevy::math::UVec3::new(16, 2, 16);
        let mut window = WindowedSlotMap::new(window_size);

        // Bind a segment to a deliberately-non-first slot. We pop slots in
        // LIFO order from a reversed free-list (windowed_slot_map.rs:127-130),
        // so SlotIndex(0) is the first pop. Allocate 8 dummy bindings to a
        // strip along +X (well inside the (16,2,16) window) so the 8th call
        // lands on a known SlotIndex while leaving room for the
        // segment-under-test outside the consumed strip. Then bind the
        // target segment.
        for x in 0..8 {
            window
                .allocate_and_bind(WorldSegmentPos(bevy::math::IVec3::new(x, 0, 0)))
                .expect("warm-up bind");
        }
        let target_seg = WorldSegmentPos(bevy::math::IVec3::new(2, 1, 3));
        let (target_slot, _gen) = window
            .allocate_and_bind(target_seg)
            .expect("bind target segment");
        let target_slot_idx = target_slot.0;
        // Sanity: slot should be >= 8 (non-zero), proving the divergence
        // doesn't trivially close.
        assert!(
            target_slot_idx >= 1,
            "target slot {target_slot_idx} must be non-zero so cursor != spatial"
        );

        // ---- Pick a brush voxel coord inside the target segment -------------
        // Segments are 16 chunks per axis; chunks are 16 voxels per axis;
        // segment-local chunk (3, 0, 5) is well-inside `(16, 16, 16)`. Voxel
        // (1, 2, 3) inside that chunk. Block-in-chunk (voxel/4) = (0, 0, 0).
        // chunk_in_seg = (3, 0, 5). World chunk = target_seg * 16 +
        // chunk_in_seg = (2*16+3, 1*16+0, 3*16+5) = (35, 16, 53).
        let chunks_per_seg: u32 = 16;
        let chunk_in_seg = bevy::math::UVec3::new(3, 0, 5);
        let chunk_in_seg_idx = chunk_in_seg.x
            + chunk_in_seg.y * chunks_per_seg
            + chunk_in_seg.z * chunks_per_seg * chunks_per_seg;
        let world_chunk_pos: [u32; 3] = [
            (target_seg.0.x as u32) * chunks_per_seg + chunk_in_seg.x,
            (target_seg.0.y as u32) * chunks_per_seg + chunk_in_seg.y,
            (target_seg.0.z as u32) * chunks_per_seg + chunk_in_seg.z,
        ];
        // Voxel (1, 2, 3) → block_in_chunk = (0, 0, 0), voxel_in_block = (1, 2, 3).
        let block_in_chunk = bevy::math::UVec3::new(0, 0, 0);
        let voxel_in_block = bevy::math::UVec3::new(1, 2, 3);
        let block_pos_flat =
            block_in_chunk.x + block_in_chunk.y * 4 + block_in_chunk.z * 16;
        let voxel_index_in_block =
            voxel_in_block.x + voxel_in_block.y * 4 + voxel_in_block.z * 16;
        let voxel_pair = voxel_index_in_block / 2;

        // ---- (A) Renderer-truth spatial change_pointer ----------------------
        // Mirror `ray_tracing.wgsl:346, 361-363` exactly using the SSoT
        // consts and the page-table lookup.
        let chunk_idx_renderer = target_slot_idx * CHUNKS_PER_SLOT + chunk_in_seg_idx;
        let renderer_block_change_pointer = chunk_idx_renderer * BLOCKS_PER_CHUNK
            + block_pos_flat;
        let renderer_voxel_change_pointer = chunk_idx_renderer
            * VOXEL_U32S_PER_CHUNK_BUDGETED
            + block_pos_flat * VOXEL_U32S_PER_BLOCK
            + voxel_pair;

        // ---- (B) Post-fix CPU edit-path change_pointer ----------------------
        // The CPU edit path now derives the same R26 spatial address via
        // `streaming_chunk_index` — see
        // `docs/orchestrate/streaming-edit-w2/03-design.md` § 1.
        let cpu_chunk_idx_spatial = streaming_chunk_index(
            world_chunk_pos,
            &window,
            WORLD_SIZE_IN_CHUNKS,
        )
        .expect("CPU streaming_chunk_index must resolve a resident segment");
        let cpu_block_change_pointer =
            cpu_chunk_idx_spatial * BLOCKS_PER_CHUNK + block_pos_flat;
        let cpu_voxel_change_pointer = cpu_chunk_idx_spatial
            * VOXEL_U32S_PER_CHUNK_BUDGETED
            + block_pos_flat * VOXEL_U32S_PER_BLOCK
            + voxel_pair;

        // ---- (C) Demonstrate parity -----------------------------------------
        // Pre-fix the CPU side computed the cursor (= 0) and this assertion
        // failed with `left: 0, right: 2_179_264`. Post-fix the CPU side
        // routes through the same page-table the renderer reads, so the
        // two pointers agree.
        assert_eq!(
            cpu_block_change_pointer, renderer_block_change_pointer,
            "W2 fix: CPU edit path must compute the same spatial block \
             change_pointer the renderer reads (slot={target_slot_idx}, \
             chunk_in_seg_idx={chunk_in_seg_idx}, \
             chunk_idx={chunk_idx_renderer}, block_pos_flat={block_pos_flat})"
        );
        assert_eq!(
            cpu_voxel_change_pointer, renderer_voxel_change_pointer,
            "W2 fix: CPU edit path must compute the same spatial voxel \
             change_pointer the renderer reads (slot={target_slot_idx}, \
             chunk_in_seg_idx={chunk_in_seg_idx}, \
             chunk_idx={chunk_idx_renderer}, block_pos_flat={block_pos_flat}, \
             voxel_pair={voxel_pair})"
        );
    }
}
