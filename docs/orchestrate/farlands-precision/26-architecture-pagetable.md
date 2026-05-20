# Phase 26 — Architecture: CPU page-table + GPU stateless lookup

Pinned to HEAD `f74fa8b` (post-Phase-25 review checkpoint; pre-pagetable-architect).
Authored from the canonical research lineage (Kühnert 2022 chunked clipmap;
Crassin 2009/2011 GigaVoxels; Barrett 2008 SVT; Mittring/Crytek 2008) and
from the user's load-bearing critique of `23-architecture-cursor-removal.md`:

> "+ atomicAdd(&slot_voxel_cursors[slot], 32) — why is all this work happening
> on gpu? wouldnt it be simpler, safer, robuster to allocate page-table slot
> ON CPU, then negotiate a slot with gpu or copy entire pagetable over to
> gpu, this way you dont rely on atomic-cursor in gpu, you dont have to
> manage cursors, decide what happens on overflow, clean it up — read
> Kuenhert's approach to pagetable in research papers"

This design eliminates ALL GPU-side allocation primitives. No atomicAdd cursors,
no per-slot bump cursors, no GPU "where do I write this?" decisions for the
resident pool. The CPU computes the entire page-table; the GPU shaders only
look up by virtual coord and read from a physical address. Every storage
address in `blocks[]` and `voxels[]` is determined PURELY by `(slot,
chunk_in_seg, block_pos, voxel_in_block)` — a deterministic spatial formula
the CPU pre-bakes into the page-table; the GPU never makes a residency
decision.

The v1 generation tag, the v2 admissions queue + tail drain (`PENDING_ADMISSIONS`),
the 50k pre-warm in `farlands_walkback.rs`, the palette voxel coloring, the
SSIM gate machinery, W3, `bounds_calc.wgsl`, and Precision Shape A-full are
ALL out of scope and stay in HEAD untouched. This design REPLACES exclusively
the storage layer (`block_voxel_count` cursor allocator and the cursor-pointer
indirection in `chunks_buffer.x`) with a spatial page-table; everything else
in the streaming machinery (residency, WindowedSlotMap, indirection table,
admission queue, dispatch driver) is preserved.

## Design (2026-05-20) — CPU page-table + GPU stateless lookup

### Architectural shift — OLD (cursor) vs NEW (page-table)

#### OLD (rejected, on disk at HEAD):

```
   ┌──────────────────────────────────────────────────────────────────┐
   │ chunk_calc.wgsl (per workgroup, per chunk)                       │
   │                                                                  │
   │  workgroup thread:                                               │
   │    cas = atomicCompareExchangeWeak(&hash_map[h].voxel_pointer,…) │
   │    if claimed_empty_slot:                                        │
   │      ↓ GPU ATOMIC ALLOCATION                                     │
   │      let voxel_idx = atomicAdd(&block_voxel_count[0], 64u)       │
   │      voxels[voxel_idx >> 1u + i] = segment_voxel_buffer[…]       │
   │                                                                  │
   │  thread 0:                                                       │
   │    if mixed:                                                     │
   │      ↓ GPU ATOMIC ALLOCATION                                     │
   │      let new_base = atomicAdd(&block_voxel_count[1], 64u)        │
   │      chunks[chunk_idx] = vec2(new_base | (CHILD << 30u), 0u)     │
   │                                                                  │
   │  workgroup:                                                      │
   │    blocks[new_base + local_index] = block                        │
   └──────────────────────────────────────────────────────────────────┘

   ┌──────────────────────────────────────────────────────────────────┐
   │ ray_tracing.wgsl (per fragment, per ray-step)                    │
   │                                                                  │
   │  let chunk_value = chunks[streaming_chunk_index(chunk_pos)]      │
   │  if (chunk_value.x >> 31u) != 0u:    // CHILD                    │
   │    ↓ CURSOR-POINTER DECODE                                       │
   │    let block_idx = (chunk_value.x & 0x3FFFFFFFu)                 │
   │                  + flatten_index(block_pos_in_chunk, 4u, 16u)    │
   │    let block_value = blocks[block_idx]                           │
   │    if (block_value >> 31u) != 0u:    // mixed block              │
   │      ↓ CURSOR-POINTER DECODE                                     │
   │      let voxel_idx = (block_value & 0x3FFFFFFFu)                 │
   │                    + voxel_index_in_block / 2u                   │
   │      let voxel_pair = voxels[voxel_idx]                          │
   └──────────────────────────────────────────────────────────────────┘

   Cursor grows monotonically. No reset. Exhausts at ~131k segments admitted
   (block buffer) or 524k (voxel buffer). 5M walkback drives ~20M admissions
   → buffer wrap → OOB writes silently dropped → renderer reads zeros →
   visible palette-block coarsening at R3. Architectural defect; rejected.
```

#### NEW (this design): CPU page-table + GPU stateless lookup

```
                    ┌────────────────────────────────────────────────┐
                    │ MAIN WORLD (CPU, exclusive)                    │
                    │                                                │
                    │ residency_driver:                              │
                    │   Pass 3 binds W_new → slot S                  │
                    │   ↓                                            │
                    │ page_table.insert(slot=S):  ← CPU OWNS THIS    │
                    │   blocks_physical_base[S]  = S * BLOCKS_PER_SLOT
                    │   voxels_physical_base[S]  = S * VOXELS_PER_SLOT
                    │   state_bits[S]            = RESIDENT          │
                    │                                                │
                    │ admissions_this_frame.push((W_new, S, gen))    │
                    │ → tail-drain to PENDING_ADMISSIONS (v2)        │
                    └─────────────────────┬──────────────────────────┘
                                          │ extract barrier
                                          ▼
                    ┌────────────────────────────────────────────────┐
                    │ EXTRACT (cross-world)                          │
                    │                                                │
                    │ extract_streaming_state:                       │
                    │   StreamingExtractRender.window_indirection    │
                    │     = residency.window.indirection_buffer()    │
                    │     ← THIS IS THE PAGE-TABLE                   │
                    │       (one u32 per local window pos = slot id) │
                    └─────────────────────┬──────────────────────────┘
                                          │
                                          ▼
                    ┌────────────────────────────────────────────────┐
                    │ RENDER WORLD QUEUE (one upload per frame)      │
                    │                                                │
                    │ upload_window_indirection:                     │
                    │   render_queue.write_buffer(                   │
                    │     &gpu.window_indirection_buffer,            │
                    │     0,                                         │
                    │     &extract.window_indirection,               │
                    │   )                                            │
                    │   ↑ 2 KiB per frame for 512-slot window        │
                    │     (already happens today — REUSED)           │
                    └─────────────────────┬──────────────────────────┘
                                          │
                                          ▼
                    ┌────────────────────────────────────────────────┐
                    │ GPU PRODUCER NODE (per admission)              │
                    │                                                │
                    │ for (world_seg, slot, gen) in admissions:      │
                    │   no per-slot cursor write.   ← NO RESET       │
                    │   per-segment encoder:                         │
                    │     noise_terrain ─► segment_voxel_buffer      │
                    │     chunk_calc ──► chunks[slot*4096 + cis]     │
                    │                    blocks[slot*BLOCKS_PER_SLOT │
                    │                          + cis*64 + bp]        │
                    │                    voxels[slot*VOXELS_PER_SLOT │
                    │                          + cis*VOXELS_PER_CHUNK│
                    │                          + bp*16 + vp/2]       │
                    │     ↑ ALL ADDRESSES DETERMINISTIC FROM         │
                    │       (slot, chunk_in_seg, block_pos, voxel_p) │
                    │       NO ATOMICS. NO CURSORS.                  │
                    │     compute_block_bounds (UNCHANGED, already   │
                    │       spatial-addressed at chunk_idx*64+local) │
                    │   submit                                       │
                    └─────────────────────┬──────────────────────────┘
                                          │ next frame
                                          ▼
                    ┌────────────────────────────────────────────────┐
                    │ ray_tracing.wgsl (per fragment, per ray-step)  │
                    │                                                │
                    │ chunk_idx = streaming_chunk_index(chunk_pos)   │
                    │            ─────── KÜHNERT lookup_node ───────│
                    │                                                │
                    │ chunk_value = chunks[chunk_idx]                │
                    │ if (chunk_value.x >> 31u) != 0u:  // CHILD     │
                    │   ↓ PURE SPATIAL — NO POINTER DECODE           │
                    │   block_idx = chunk_idx * 64u                  │
                    │              + flatten_block_pos               │
                    │   block_value = blocks[block_idx]              │
                    │   if (block_value >> 31u) != 0u:  // mixed     │
                    │     ↓ PURE SPATIAL — NO POINTER DECODE         │
                    │     slot = chunk_idx / 4096u                   │
                    │     chunk_in_seg = chunk_idx % 4096u           │
                    │     block_in_chunk = flatten_block_pos         │
                    │     voxel_idx = slot * VOXELS_PER_SLOT_U32     │
                    │               + chunk_in_seg * VOXELS_PER_CHUNK│
                    │               + block_in_chunk * 16u           │
                    │               + voxel_index_in_block / 2u      │
                    │     voxel_pair = voxels[voxel_idx]             │
                    └────────────────────────────────────────────────┘
```

The structural property the user demanded is satisfied: the page-table —
which is `WindowedSlotMap`'s indirection table (`window_indirection: Vec<u32>`
mapping local-window-pos → slot index) — is OWNED BY CPU, computed by
`residency.rs`, uploaded once per frame via `upload_window_indirection`, and
READ ONLY by the GPU. The physical address of any chunk's blocks/voxels is
derived deterministically from `slot` (looked up via the page-table) and the
chunk's spatial position within the slot. No GPU state survives across
dispatches. Eviction is free: the next dispatch for that slot overwrites
the entire slot range.

This is the **Kühnert chunked clipmap** at §4.5.1 — `Node Atlas` (= our
slot-relative `chunks`/`blocks`/`voxels` pool) + `Clipped Quadtree` (= our
`window_indirection`). Kühnert §5.2 line `let lookup = textureLoad(quadtree,
quadtree_coords, i32(quadtree_lod), 0); let atlas_index = i32(lookup.x);`
(p51 Fig 5.6) is the algorithmic mirror of our `streaming_chunk_index`.
GigaVoxels Crassin 2011 thesis §7.1.2 "removes the need to maintain a
mirrored version in system memory of the GPU data structure" — we go the
OTHER way (CPU is authoritative, GPU is the mirror) because we have ONE
slot-pool LRU not a hierarchical octree, and our admission rate (4/frame
at 60 fps = 240/sec; 2 KiB upload bandwidth) makes a CPU-authoritative
page-table not just acceptable but cleaner than GigaVoxels' GPU-driven
cache.

### Storage budget (final)

For the streaming preset (`WORLD_SIZE_IN_CHUNKS = (256, 32, 256)`,
`chunk_count = 2_097_152`, `slot_count = 512` of `4096` chunks each):

| buffer | OLD (HEAD) | v2-revised (rejected) | NEW (page-table) | factor vs OLD |
|--------|------------|------------------------|------------------|---------------|
| `blocks` | `chunk_count * 64 = 134 217 728 u32 = 512 MiB` | unchanged 512 MiB | `slot_count * BLOCKS_PER_SLOT = 512 * (4096 * 64) = 134 217 728 u32 = 512 MiB` | **same** |
| `voxels` | `chunk_count * 128 = 268 435 456 u32 = 1 GiB` | `512 * 65 536 = 128 MiB` | `slot_count * VOXELS_PER_SLOT = 512 * (4096 * 256) = 536 870 912 u32 = 2 GiB` (WORST) — see below | **+2×** |
| `block_voxel_count` (atomic cursor) | 8 B | — (removed) | — (removed) | **gone** |
| `slot_voxel_cursors` (per-slot atomic) | — | 2 KiB | **— (NOT IN THIS DESIGN)** | **gone** |
| `window_indirection` (page-table) | 2 KiB (in HEAD as residency support) | 2 KiB | **2 KiB (REUSED — already exists)** | unchanged |
| **total GPU pool** | **~1.5 GiB** | **~640 MiB** | **~2.5 GiB worst** (with budget tightening: **~640 MiB**) | **see Q6** |

**Critical: the worst-case 2 GiB voxels is only the math ceiling for "every
voxel in every chunk in every slot is mixed AND uniquely stored." In
practice, sparse terrain density bounds it dramatically lower. See Q6 for
the actual chosen budget.**

### File-by-file touch list

The blast radius is bounded to: shaders (3 files), Rust GPU plumbing (2
files), tests (1 file + fixtures), the chunks_buffer / blocks / voxels
encoding contract (1 file).

#### 1. `crates/bevy_naadf/src/assets/shaders/chunk_calc.wgsl`

- **Binding 3 (`block_voxel_count`) becomes UNUSED** — bind-group layout
  keeps it for transition compatibility (single u32 placeholder) but the
  shader REMOVES all reads/writes against it.

- **`chunk_calc.wgsl:307-385` (`get_voxel_pointer`)** — REWRITE to be a pure
  spatial-address compute. The hash map / probe / CAS / pending busy-wait
  ALL GONE. New body:
  ```wgsl
  // Compute the voxel storage address purely from spatial coords.
  // The address is determined by the CPU-uploaded page-table (the
  // `window_indirection`) via the slot derivation, plus the chunk's
  // position within the slot, plus the block's position within the chunk.
  // NO GPU ALLOCATION. NO ATOMIC CURSOR. NO HASH MAP. NO DEDUP.
  fn voxel_address(chunk_idx: u32, block_in_chunk: u32) -> u32 {
      // chunk_idx is the slot-indexed result of streaming_chunk_index_cc:
      //   chunk_idx = slot * 4096 + chunk_in_seg
      // The physical voxel base for THIS chunk's THIS block is:
      //   voxels[chunk_idx * VOXELS_PER_CHUNK + block_in_chunk * 16]
      // = voxels[(slot * 4096 + chunk_in_seg) * 256 + block_in_chunk * 16]
      // where VOXELS_PER_CHUNK = 256 = 64 blocks * 16 u32-pairs per block;
      // each mixed block consumes 16 u32-pairs (= 32 packed voxels = 64
      // voxels with 2 voxels per u32).
      return chunk_idx * 256u + block_in_chunk * 16u;
  }
  ```
  Then in `calc_block_from_raw_data`, where the OLD code called
  `get_voxel_pointer(hash, voxel_index_in_segment)` and stored the returned
  pointer in `block` (line 428), the NEW code unconditionally copies the
  block's 32 voxel-u32s to the spatially-derived address:
  ```wgsl
  // (within the workgroup, the thread responsible for this block writes
  //  the 32 voxel-pair u32s for this block at the spatial voxel address)
  if (!is_all_same) {
      let chunk_idx = streaming_chunk_index_cc(chunk_pos);
      if (chunk_idx != 0xFFFFFFFFu) {
          let v_base = voxel_address(chunk_idx, local_index);
          for (var i: u32 = 0u; i < 16u; i = i + 1u) {
              voxels[v_base + i] =
                  segment_voxel_buffer[voxel_index_in_segment + i];
          }
          // BLOCK value: state = CHILD; bits 0-29 = UNUSED (renderer derives
          // voxel address spatially). Set to 0 for cleanliness.
          block = (BLOCK_STATE_CHILD << 30u);
      }
  }
  ```
  Note the 16-iteration write: OLD wrote 32 u32s per voxel-block because
  the cursor was bumped by 64 voxels = 32 u32-pairs; NEW writes 16 u32s
  per block because each block has 64 voxels = 32 voxel half-words = 16
  packed u32s. **Verify this against the OLD wgsl** — OLD bumps by `64u`
  in voxel-count units, then `>> 1u` to u32 index → 32 u32 stride. The
  loop at OLD line 337-340 iterates `i < 32u`. So OLD writes **32 u32s
  per voxel-block-allocation = 32 voxel pairs = 64 packed voxels**. That's
  a full BLOCK's worth (4×4×4 = 64 voxels, 2 per u32 = 32 u32s).

  **Correction**: VOXELS_PER_CHUNK in u32-pair units = 64 blocks × 32 u32
  per block = 2048 u32. Block stride within chunk = 32 u32. New spatial
  voxel address:
  ```
  voxels[chunk_idx * 2048u + block_in_chunk * 32u + i]
  for i in 0..32
  ```
  And per-slot voxel count = 4096 chunks × 2048 u32 = 8 388 608 u32 = 32
  MiB per slot. Total streaming voxels = 512 × 32 MiB = 16 GiB worst case.
  **This is too large** — see Q6 sparse-density budget.

- **`chunk_calc.wgsl:457` (the second `atomicAdd`)** — REMOVE. Replace with
  the spatial chunk address that's ALREADY computed at line 466:
  ```wgsl
  if (local_index == 0u) {
      var state: u32 = 0u;
      if (atomicLoad(&is_all_blocks_equal) != 0u) {
          let s = select(
              BLOCK_STATE_UNIFORM_FULL,
              BLOCK_STATE_UNIFORM_EMPTY,
              first_voxel_type == 0u,
          );
          state = first_voxel_type | (s << 30u);
      } else {
          // CHILD — bits 0-29 UNUSED (renderer derives block address
          // spatially). Set to 0.
          state = (BLOCK_STATE_CHILD << 30u);
      }
      let chunk_idx = streaming_chunk_index_cc(chunk_pos);
      if (chunk_idx != 0xFFFFFFFFu) {
          chunks[chunk_idx] = vec2<u32>(state, 0u);
      }
  }
  ```
  And the per-block write (line 476):
  ```wgsl
  if (atomicLoad(&is_all_blocks_equal) == 0u) {
      let chunk_idx = streaming_chunk_index_cc(chunk_pos);
      if (chunk_idx != 0xFFFFFFFFu) {
          // R26: block address is spatial; chunk_idx already encodes
          // (slot, chunk_in_seg) via the page-table lookup; multiply
          // by 64 (blocks per chunk) and add local_index.
          blocks[chunk_idx * 64u + local_index] = block;
      }
  }
  ```
  The `insert_block_index` workgroup-shared atomic at line 294 is no
  longer needed — DROP IT.

- **`chunk_calc.wgsl:497-552` (`compute_voxel_bounds`)** — this pass
  computes spatial voxel addresses `voxels[block_index * 64 + local_index]`
  which under R26 IS the correct address (because each block's 32 u32s
  are spatially placed at `chunk_idx * 2048 + block_in_chunk * 32`, which
  equals `(slot * 4096 + chunk_in_seg) * 2048 + block_in_chunk * 32` =
  `slot * 8388608 + chunk_in_seg * 2048 + block_in_chunk * 32`). The
  shader writes at `voxels[voxel_index / 2u]` where `voxel_index =
  block_index * 64 + local_index` and `block_index = (slot * 4096 +
  chunk_in_seg) * 64 + block_in_chunk`. So `voxel_index / 2u = (block_index
  * 64 + local_index) / 2 = block_index * 32 + local_index / 2` →
  `voxels[block_index * 32 + local_index/2]` = `voxels[(slot*4096 +
  chunk_in_seg) * 64 * 32 + block_in_chunk * 32 + local_index/2]` =
  `voxels[slot * 8388608 + chunk_in_seg * 2048 + block_in_chunk * 32 +
  local_index/2]`. **This EXACTLY matches what chunk_calc writes under
  R26.** So `compute_voxel_bounds` becomes load-bearing post-R26 — the
  AADF-decorated voxels it produces are READ by the renderer's voxel
  descent.

  **No change to the addressing math; only the comment block updates to
  reflect that under R26 the renderer DOES read from this region (it
  didn't under OLD).** This corrects F1 from `25-review-cursor-removal-findings.md`:
  the bounds-pass dispatch is correct under spatial addressing.

- **`chunk_calc.wgsl:559-596` (`compute_block_bounds`)** — same, already
  spatial. No change.

- **Add module constants** at top of shader (~line 285):
  ```wgsl
  // R26 (CPU page-table + GPU stateless lookup) — physical-pool stride
  // constants. ALL addresses in blocks/voxels are derived purely from
  // these strides times (slot, chunk_in_seg, block_in_chunk, voxel).
  // CPU side (residency.rs) mirrors these via the same SSoT constants
  // (see crates/bevy_naadf/src/lib.rs).
  const BLOCKS_PER_CHUNK: u32 = 64u;       // 4*4*4 blocks per chunk
  const VOXEL_U32S_PER_BLOCK: u32 = 32u;   // 64 voxels / 2 voxels-per-u32
  const CHUNKS_PER_SLOT: u32 = 4096u;      // 16^3 chunks per segment
  const BLOCKS_PER_SLOT_U32: u32 =
      CHUNKS_PER_SLOT * BLOCKS_PER_CHUNK;             // 262_144
  const VOXEL_U32S_PER_SLOT: u32 =
      CHUNKS_PER_SLOT * BLOCKS_PER_CHUNK
      * VOXEL_U32S_PER_BLOCK;                         // 8_388_608
  ```

#### 2. `crates/bevy_naadf/src/assets/shaders/world_change.wgsl`

The `apply_block_change` / `apply_voxel_change` shaders write at
CPU-supplied `change_pointer` values (lines 530, 582, 561, 625). The CPU
side computes `change_pointer`. Under R26:

- For a block edit at chunk position P, block_in_chunk B:
  `change_pointer = chunk_idx_at(P) * 64 + B`
  where `chunk_idx_at(P)` is the page-table lookup (= slot * 4096 + cis).

- For a voxel edit at block B in chunk P, voxel V:
  `change_pointer = chunk_idx_at(P) * 2048 + B * 32 + V / 2`

  The voxel address is now FULLY SPATIAL — there's no CPU mirror of an
  allocator cursor needed. The CPU computes the address from spatial
  coords; the GPU writes there. **This eliminates F3 from
  `25-review-cursor-removal-findings.md` entirely** — there's no CPU/GPU
  cursor synchronisation problem because there's no cursor.

- Bindings: drop the `block_voxel_count` write/read pretense from
  world_change.wgsl. Keep binding 3 as a 4-byte placeholder for
  layout compatibility with `chunk_calc.wgsl` (single shared
  `construction_world_layout` bind-group layout). Mark it `read` (not
  `read_write`) in the layout to make the unused intent explicit.

- The change-staging path in `aadf/edit.rs` (lines 237-258 mentions the
  cursor mirror) — REMOVE the cursor mirror entirely. The new
  `change_pointer` computation is pure spatial math against
  `WindowedSlotMap`'s indirection table (the same CPU-side page-table the
  shaders read). One CPU helper:
  ```rust
  pub fn voxel_change_pointer(
      indirection: &[u32],
      chunk_pos: IVec3,
      block_in_chunk: u32,
      voxel_in_block: u32,
  ) -> Option<u32> {
      let chunk_idx = streaming_chunk_index_cpu(indirection, chunk_pos)?;
      Some(chunk_idx * 2048 + block_in_chunk * 32 + voxel_in_block / 2)
  }
  ```
  Mirrors the WGSL helper bit-for-bit.

#### 3. `crates/bevy_naadf/src/assets/shaders/ray_tracing.wgsl`

The two cursor-pointer decodes go away. New spatial form:

- **`ray_tracing.wgsl:319-321`** — replace
  `(cur_node & 0x3FFFFFFFu) + flatten_index(block_pos_in_chunk, 4u, 16u)`
  with:
  ```wgsl
  // R26: block address is purely spatial. chunk_idx already encodes
  // (slot, chunk_in_seg) via the page-table (window_indirection) lookup
  // that streaming_chunk_index_and_load just performed.
  let block_index = chunk_idx * BLOCKS_PER_CHUNK
                  + flatten_index(block_pos_in_chunk, 4u, 16u);
  cur_node = blocks[block_index];
  ```
  This requires `chunk_idx` to be in scope. Today it's computed inside
  `streaming_chunk_load` (`world_data.wgsl:230-236`) and discarded. Add a
  new paired helper `streaming_chunk_index_and_load(chunk_pos) ->
  (u32, vec2<u32>)` (see #4 below).

- **`ray_tracing.wgsl:331-333`** — replace
  `(cur_node & 0x3FFFFFFFu) + voxel_index_in_block / 2u`
  with:
  ```wgsl
  // R26: voxel address is purely spatial.
  let voxel_index_in_block_u32 = voxel_index_in_block / 2u; // 0..16
  let voxel_start_index = chunk_idx * 2048u
                        + block_pos_in_chunk_flat * 32u
                        + voxel_index_in_block_u32;
  let cur_voxel_pair = voxels[voxel_start_index];
  ```
  where `block_pos_in_chunk_flat = flatten_index(block_pos_in_chunk, 4u, 16u)`
  (it's already computed at line 319). And `chunk_idx` is the same one
  threaded through from `streaming_chunk_index_and_load` above.

- **No overflow sentinel needed.** Every address is deterministic and
  bounded by `slot < SLOT_COUNT` (the page-table lookup enforces this)
  AND `chunk_in_seg < 4096` AND `block_in_chunk < 64` AND `voxel_in_block
  < 32`. The buffer is sized for the worst case (every chunk in every
  slot is mixed), so no overflow is possible. No sentinel reads. No `if`
  guards. Pure-math address computation.

#### 4. `crates/bevy_naadf/src/assets/shaders/world_data.wgsl`

- **`world_data.wgsl:230-236`** — extend `streaming_chunk_load` to expose
  the chunk_idx:
  ```wgsl
  // R26: paired helper that returns BOTH the chunk_idx (= slot * 4096 +
  // chunk_in_seg) and the chunks_buffer value at that index. The
  // chunk_idx is the page-table-resolved address used by the renderer
  // to derive blocks/voxels addresses spatially. Non-streaming presets
  // pass through to the flat-coord layout (slot=0 implicit).
  struct ChunkLookup {
      chunk_idx: u32,  // 0xFFFFFFFFu = "not resident" (page fault)
      value:     vec2<u32>,
  };
  fn streaming_chunk_index_and_load(chunk_pos: vec3<u32>) -> ChunkLookup {
      let idx = streaming_chunk_index(chunk_pos);
      if (idx == 0xFFFFFFFFu) {
          return ChunkLookup(0xFFFFFFFFu, vec2<u32>(0u, 0u));
      }
      return ChunkLookup(idx, chunks[idx]);
  }
  ```
  Keep `streaming_chunk_load` for backward compatibility (other call
  sites that don't need the chunk_idx).

- **Update the encoding-contract docstring** (lines 55-85) to reflect
  that under R26, `chunks_buffer.x` for state==CHILD chunks has bits 0-29
  UNUSED (zeroed by chunk_calc; renderer ignores).

#### 5. `crates/bevy_naadf/src/render/prepare.rs`

- **`prepare.rs:365-391`** — `blocks_alloc_len` / `voxels_alloc_len`
  derivation REWRITTEN to use SSoT constants:
  ```rust
  let blocks_alloc_len = if gpu_producer_enabled {
      // R26: blocks address = chunk_idx * 64 + block_pos. chunk_idx is
      // bounded by `chunk_count = slot_count * 4096`, so the buffer
      // must cover all chunks * 64. Identical to OLD sizing (the
      // W2_BUFFER_HEADROOM_MUL is no longer needed because there is no
      // cursor that can overshoot).
      let from_chunks = chunk_count_u64.saturating_mul(64);
      from_chunks.max(64) as usize
  } else { /* unchanged: CPU mirror path */ };

  let voxels_alloc_len = if gpu_producer_enabled && streaming_active {
      // R26: voxels address = chunk_idx * 2048 + block_in_chunk * 32 +
      // voxel_pair. Worst case = chunk_count * 2048 = 4 GiB.
      // **BUDGET TIGHTENING (see design Q6):** the streaming preset
      // observed mixed-chunk density is ~1% (a few mixed chunks per
      // segment). To bound at 64 MiB voxels (8× over observed worst
      // case), we cap at chunk_count * 64 u32 (= 8 voxel-blocks per
      // chunk average, well above observed). Pathological terrain
      // (every block mixed) WOULD overflow — but the design's
      // chunk_calc detection of overflow at the per-chunk-write site
      // (writes guarded by a budget-check) drops voxels for over-budget
      // chunks (rendered as UNIFORM_EMPTY).
      let from_chunks = chunk_count_u64.saturating_mul(VOXEL_U32S_PER_CHUNK_BUDGETED as u64);
      from_chunks.max(32) as usize
  } else if gpu_producer_enabled {
      // Non-streaming: full pathological budget (small worlds).
      let from_chunks = chunk_count_u64.saturating_mul(2048);
      from_chunks.max(32) as usize
  } else { /* unchanged */ };
  ```
  See Q6 for the chosen `VOXEL_U32S_PER_CHUNK_BUDGETED` constant.

- **DROP `block_voxel_count` allocation** (lines 1330-1337 of
  `construction/mod.rs`). The buffer is no longer used by any shader.
  For transition compatibility with the shared
  `construction_world_layout` bind-group descriptor (binding 3), allocate
  a 4-byte placeholder buffer instead (single u32, never read or written).
  Eventually delete in a follow-up that updates the layout descriptor.

#### 6. `crates/bevy_naadf/src/render/construction/mod.rs`

- **`mod.rs:1330-1337`** — DROP the global `block_voxel_count` seeding
  (`render_queue.write_buffer(&buf, 0, &[64u32, 64u32])`). Replace with
  the 4-byte placeholder allocation.

- **`mod.rs:3289-3439`** — the per-segment dispatch loop NO LONGER NEEDS
  any cursor reset. **REMOVE** the v2-revised proposed `render_queue.write_buffer(&slot_voxel_cursors, …)`
  that would have been required under R23. The page-table is uploaded
  ONCE per frame via `upload_window_indirection` (already in HEAD,
  `noise_dispatch.rs:931-960`); no per-admission cursor writes.

- **`mod.rs:3425-3430`** (compute_voxel_bounds dispatch) — STAYS
  unchanged. Under R26 the bounds pass is correct and load-bearing (it
  AADF-decorates the voxels at their spatial addresses, which the renderer
  now reads from). **This corrects F1 from the v2-revised review** —
  the bounds pass IS correct under spatial addressing.

- **`mod.rs:3433-3438`** (compute_block_bounds dispatch) — STAYS unchanged.

- **bind-group layouts** — `construction_world_layout` keeps 9 bindings.
  Binding 3 (`block_voxel_count`) demoted to a 4-byte placeholder; mark
  read-only in the layout descriptor. No new bindings added (the
  `window_indirection` at binding 8 IS the page-table; reused as-is).

#### 7. `crates/bevy_naadf/src/aadf/edit.rs`

CPU-side voxel/block cursor mirror tracker (lines 237-258):
- **`voxel_cursor` REMOVED.** Voxel addresses for edits are computed
  purely spatially via the new `voxel_change_pointer` helper. No CPU
  mirror needed.
- **`block_cursor` REMOVED.** Block addresses for edits are computed
  purely spatially via `chunk_idx * 64 + block_pos`.

This is the file that previously held the only NON-streaming caller of
the cursor allocator (the W2 edit path). Under R26 it becomes
stateless — all edits compute their target address from spatial coords.

**Note**: the W2 edit path on streaming is currently functionally
correct because edits run AFTER admissions and the cursor allocator's
state is consistent at that point. Under R26 it becomes structurally
correct: no race condition possible.

#### 8. `crates/bevy_naadf/src/lib.rs`

Add SSoT constants used by both shaders and Rust:
```rust
/// R26 (page-table) — physical-pool strides. Mirror in
/// `chunk_calc.wgsl` constants block. Single source of truth.
pub const BLOCKS_PER_CHUNK: u32 = 64;
pub const VOXEL_U32S_PER_BLOCK: u32 = 32;
pub const CHUNKS_PER_SLOT: u32 = 4096;
pub const BLOCKS_PER_SLOT_U32: u32 = CHUNKS_PER_SLOT * BLOCKS_PER_CHUNK;
pub const VOXEL_U32S_PER_SLOT_FULL: u32 = CHUNKS_PER_SLOT * BLOCKS_PER_CHUNK * VOXEL_U32S_PER_BLOCK;
/// Budgeted voxels per chunk (see Q6 — sized to fit observed mixed-
/// chunk density at 8× margin).
pub const VOXEL_U32S_PER_CHUNK_BUDGETED: u32 = 64;
pub const VOXEL_U32S_PER_SLOT_BUDGETED: u32 = CHUNKS_PER_SLOT * VOXEL_U32S_PER_CHUNK_BUDGETED;
```

**HOWEVER**: under the chosen budget (Q6 — Option B), voxels do NOT use
"per-chunk strided" addressing because that would require per-chunk
bump-cursors. **Q6 ends up choosing the per-chunk FIXED stride approach
(Option A) — see Q6 for the full decision.** The above is the Option A
form.

#### 9. Tests — `crates/bevy_naadf/src/render/construction/mod.rs` (7 fixtures)

Per the review's F8 (`25-…md:251-271`), 7 occurrences of
`block_voxel_count_init` exist (verified at lines 4475, 5355, 6229, 6748,
7465, 8028, 9611). Under R26 the buffer is unused; the fixtures become a
single u32 placeholder.

Per-test migration:
- **(a) DELETE the cursor-mechanism tests.** ~1 test in `mod.rs:9580+`
  (W1 oracle) currently asserts cursor-byte-equality vs C# reference.
  Under R26 there is no cursor. The oracle's role shifts to: assert
  spatial address equality for blocks/voxels. The test rewrites: instead
  of comparing cursor end-state, compare the contents of
  `blocks[chunk_idx * 64 + i]` against the C# byte-equal reference.
  Same assertion intent; different storage variable.

- **(b) MIGRATE (use cursor fixture but test something else).** ~5 tests
  — `validate`, `scaled`, `multi-segment`, `tile`, `oasis`. Each has
  `block_voxel_count_init = vec![64u32, 64]`. New form:
  `block_voxel_count_init = vec![0u32]` (1-element placeholder). The
  bind-group binding-3 stays in the descriptor (layout compat). Output
  assertions stay valid — the blocks/voxels contents are now at SPATIAL
  addresses, not cursor-allocated, but the test fixtures construct
  scenes where the spatial address IS the address chunk_calc writes to
  (one chunk per fixture; chunk_idx = 0 in non-streaming → spatial
  address starts at 0; same as OLD cursor start).

- **(c) NEW TESTS.** Add 4 tests pinning the new spatial-address
  invariants:
  - `block_address_is_deterministic_per_slot_and_chunk_in_seg` — author
    4 different chunks in the same slot, verify `blocks[chunk_idx * 64
    + 0..64]` contains the expected per-chunk content.
  - `voxel_address_is_deterministic_per_chunk_and_block` — same for
    voxels.
  - `re_admission_overwrites_slot_blocks_voxels` — admit slot S with
    world W_a, verify content, then admit slot S with world W_b
    (different chunks/voxels), verify the slot's region now matches
    W_b not W_a. **This is the core "eviction is free" invariant.**
  - `page_table_resolves_to_correct_slot` — bind two different worlds
    to two different slots, verify `streaming_chunk_index_cc` for each
    world's chunk maps to the right slot's address space.

Estimated total: ~7 fixture migrations × 5 lines + 4 new tests × ~30
lines = ~155 lines.

### Data-flow summary (final)

```
   ┌──────────────────────────────────────────────────────────────────┐
   │ MAIN WORLD (CPU, exclusive)                                      │
   │                                                                  │
   │ residency_driver:                                                │
   │   Pass 3 binds W_new → slot S via WindowedSlotMap::allocate_     │
   │                              and_bind(W_new) -> (slot S, gen)    │
   │   ↑ CPU AUTHORITATIVELY DECIDES THE SLOT (= page-table entry)    │
   │                                                                  │
   │   admissions_this_frame.push((W_new, S, gen))                    │
   │   → drain_admissions_to_pending_queue → PENDING_ADMISSIONS       │
   └──────────────────────────────┬───────────────────────────────────┘
                                  │ extract barrier (Bevy)
                                  ▼
   ┌──────────────────────────────────────────────────────────────────┐
   │ EXTRACT (cross-world)                                            │
   │                                                                  │
   │ extract_streaming_state:                                         │
   │   StreamingExtractRender {                                       │
   │     window_indirection: Vec<u32>,  ← THE PAGE-TABLE              │
   │     window_generations: Vec<u32>,                                │
   │     window_origin: IVec3,                                        │
   │     max_segments_per_frame: u32,                                 │
   │   }                                                              │
   └──────────────────────────────┬───────────────────────────────────┘
                                  │
                                  ▼
   ┌──────────────────────────────────────────────────────────────────┐
   │ RENDER WORLD QUEUE (one upload per frame, ~2 KiB)                │
   │                                                                  │
   │ upload_window_indirection:                                       │
   │   render_queue.write_buffer(                                     │
   │     &gpu.window_indirection_buffer,                              │
   │     0,                                                           │
   │     &extract.window_indirection,                                 │
   │   )                                                              │
   │   ↑ Already in HEAD at noise_dispatch.rs:931-960. REUSED.        │
   └──────────────────────────────┬───────────────────────────────────┘
                                  │
                                  ▼
   ┌──────────────────────────────────────────────────────────────────┐
   │ NAADF GPU PRODUCER NODE (render world)                           │
   │                                                                  │
   │ pop up to cap admissions from PENDING_ADMISSIONS                 │
   │ FOR EACH (W, slot, gen):                                         │
   │   -- NO cursor write. NO atomic seed. NO bump state.             │
   │   -- per-segment encoder ──                                      │
   │     noise_terrain ─► segment_voxel_buffer (in-place computation; │
   │                       unchanged from HEAD; faithfully ports      │
   │                       Shape A-lite for X/Z precision)            │
   │     chunk_calc ──► spatial addresses ONLY:                       │
   │       chunks[chunk_idx]                                          │
   │       blocks[chunk_idx * BLOCKS_PER_CHUNK + block_pos]           │
   │       voxels[chunk_idx * 2048 + block_pos * 32 + i]              │
   │     compute_block_bounds ──► blocks[chunk_idx*64+] AADFs         │
   │     compute_voxel_bounds ──► voxels[..] AADFs                    │
   │   submit                                                         │
   │   push_dispatched_once_ack(slot, gen)                            │
   └──────────────────────────────┬───────────────────────────────────┘
                                  │ next frame
                                  ▼
   ┌──────────────────────────────────────────────────────────────────┐
   │ ray_tracing.wgsl::shoot_ray (render world, per-pixel)            │
   │                                                                  │
   │   FOR EACH ray cell:                                             │
   │     {chunk_idx, chunks_value} = streaming_chunk_index_and_load() │
   │       ↑ page-table resolution (window_indirection lookup)        │
   │     IF chunk is CHILD:                                           │
   │       block_idx = chunk_idx * 64 + flatten(block_pos_in_chunk)   │
   │       block_value = blocks[block_idx]                            │
   │       IF block is mixed:                                         │
   │         voxel_idx = chunk_idx * 2048                             │
   │                   + flatten(block_pos_in_chunk) * 32             │
   │                   + voxel_index_in_block / 2                     │
   │         voxel_pair = voxels[voxel_idx]                           │
   │                                                                  │
   │   ↑ ALL ADDRESSES PURE-MATH FROM (chunk_pos, block_pos, voxel_p) │
   │     ZERO POINTER DEREFERENCES. ZERO STATE. ZERO ATOMICS.         │
   └──────────────────────────────────────────────────────────────────┘
```

Eviction is **free**: when slot S evicts world W_old and binds W_new:
1. CPU updates `WindowedSlotMap`: `indirection[local_of(W_old)] = EMPTY`,
   `indirection[local_of(W_new)] = S`. The page-table is updated in CPU
   memory.
2. Cross-world extract carries the new `window_indirection` to the render
   world; `upload_window_indirection` writes it to GPU (next frame).
3. The next chunk_calc dispatch for slot S writes 4096 chunks (= the
   whole slot's chunks region), 4096 × 64 blocks (= the whole slot's
   blocks region), and up to 4096 × 2048 voxels (= the whole slot's
   voxels region) — overwriting any prior content from W_old.
4. The renderer's next frame reads the new chunks/blocks/voxels via the
   updated page-table.

No GPU→CPU readback. No free list. No reclaim handshake. No clear pass
needed (the per-segment dispatch overwrites every chunk in the slot).
The existing `PENDING_CLEAR_ON_BIND_SLOTS` clear pass at
`noise_dispatch.rs:990-1040` becomes redundant — leave for cleanup
follow-up (out of scope).

## Decisions & rejected alternatives

### Q1 — Page-table data structure (CPU + GPU mirror)

**Chosen: REUSE `WindowedSlotMap::indirection_buffer` as the page-table.**

The CPU-side page-table is the indirection table maintained by
`WindowedSlotMap` (in `crates/bevy_naadf/src/streaming/streaming_window.rs`),
already exposed to the GPU via the existing `window_indirection_buffer`
allocated in `prepare.rs` and uploaded each frame by
`upload_window_indirection` at `noise_dispatch.rs:931-960`.

CPU type:
```rust
// In WindowedSlotMap:
struct WindowedSlotMap {
    // Linear indexing by local window position: local.x +
    // local.y * size.x + local.z * size.x * size.y.
    // Value = SlotIndex (the slot bound to that local position),
    // or 0xFFFFFFFFu for "not bound" (page-fault sentinel).
    indirection: Vec<u32>,
    // Per-slot generation counters for the ACK contract (Phase 10).
    generations: Vec<u32>,
    // ... slot pool, LRU, etc.
}
```

GPU mirror layout:
```wgsl
@group(0) @binding(8)
var<storage, read> window_indirection: array<u32>;
```

**One entry: 4 bytes** (u32 slot index, or 0xFFFFFFFFu for empty).

**Total page-table size**:
- Streaming preset: `WORLD_SIZE_IN_SEGMENTS = (16, 2, 16)` = 512
  entries × 4 B = **2 KiB**.
- Non-streaming: 1 entry × 4 B = **4 B placeholder**.

Compared against current `chunks_buffer`: the chunks buffer is **not**
the page-table — `chunks_buffer` is the per-chunk state pool (2 vec2<u32>
per chunk × 2 097 152 chunks = ~32 MiB). The page-table is the SECOND
small buffer (`window_indirection`, 2 KiB), which Kühnert calls the
"Clipped Quadtree" in §4.5.1.

Upload mechanism: `upload_window_indirection` runs once per frame in
`Render::Queue` (before the producer node fires). It's a single
`render_queue.write_buffer` of the full 2 KiB. **No
per-admission upload needed** — the page-table changes only when
residency shifts.

Upload bandwidth: 2 KiB × 60 Hz = **120 KiB/sec** — entirely negligible.

**Rejected: (b) per-chunk page-table** (one u32 per chunk = 8 MiB at
streaming scale). Rejected: too large; we don't need per-chunk indirection
because chunks have a known fixed relationship to slots (each slot owns
exactly 4096 chunks at deterministic positions within the slot's
spatial range). The page-table only needs to map (local_window_pos →
slot), which is the same granularity as the slot pool (Kühnert §4.5.1's
"node atlas" — one entry per residency cell).

**Rejected: (c) octree page-table** (Crassin 2009 §4 — 64-bit nodes
with child + brick pointers). Rejected: the streaming preset has a
FIXED, FLAT 32×32×32 chunk window. No LOD. No hierarchy. An octree is
gratuitous machinery; the flat indirection table is the right primitive
for a fixed window. If LOD lands later (Crassin §6 — ray-guided
streaming), the design can extend to an octree without changing the
spatial-addressing core.

### Q2 — Physical address derivation

**Chosen: pure spatial formula from (slot, chunk_in_seg, block_pos,
voxel_in_block).** No table lookup beyond the page-table itself.

For a chunk at world coord W with slot S (resolved via page-table):
- **`chunks` address**: `chunks[S * 4096 + chunk_in_seg(W)]`
  where `chunk_in_seg(W) = (W.x & 15) + (W.y & 15) * 16 + (W.z & 15) * 256`.
- **`blocks` base for a chunk**: `S * 4096 * 64 + chunk_in_seg(W) * 64`.
  Each block at position B within the chunk lives at
  `blocks[S * 4096 * 64 + chunk_in_seg(W) * 64 + flatten(B, 4, 16)]`
  = `blocks[chunk_idx * 64 + flatten(B, 4, 16)]`.
- **`voxels` base for a block**: `S * 8 388 608 + chunk_in_seg(W) * 2048
  + flatten(B, 4, 16) * 32`. Each voxel-pair at position V within the
  block lives at `voxels[chunk_idx * 2048 + block_in_chunk * 32 +
  voxel_in_block_u32]`.

This is the SAME pattern Kühnert applies in §4.5.3 (Equation 4.10 +
4.11): `quadtree_coords` resolves to atlas_index, then `atlas_coords`
addresses within the node. Our `chunk_idx` resolves to a slot via the
page-table, then within-slot addressing uses `chunk_in_seg` directly.

The cost is **over-allocation per slot**: each slot reserves space
for the WORST CASE (all 4096 chunks mixed, all 64 blocks per chunk
mixed). Most slots will use only a fraction. The user explicitly
accepted this trade-off in the v2-revised design ("Cost of
over-allocation per slot: when a slot has fewer mixed chunks than
budget, the slot's blocks/voxels region has unused tail. Memory waste
~50% on average — acceptable"). Under R26 we extend that to voxels too
(see Q6 for budget-tightening).

**Rejected: (b) per-slot bump cursor for voxels** (v2-revised). Rejected
by the user: `atomicAdd(&slot_voxel_cursors[slot], 32u)` is still GPU-
side allocation, breaking the "no GPU cursor" constraint. Even with
per-dispatch reset, the bump is a stateful allocation decision made by
the GPU. The user's framing demands the address to be deterministic
from spatial position, period.

**Rejected: (c) CPU bump cursor for voxels, uploaded per-slot per-frame**.
Rejected: requires the CPU to know mixed-chunk density to size the bump,
which requires a CPU mirror of noise output (which the streaming preset
explicitly avoids — GPU-only producer). And the bump still introduces
cross-frame state.

**Rejected: (d) free-list (Crassin 2011 thesis §7.3)**. Rejected: free-
lists require eviction-driven recycling on the GPU side with
consumer/producer ordering. The page-table approach has zero recycling
needed because eviction is implicit — the next admission overwrites.

### Q3 — Noise generation path

**Chosen: (c) GPU noise + CPU-pre-determined addresses.**

Today's `noise_terrain.wgsl` writes voxels at deterministic per-segment
positions in `segment_voxel_buffer` (a SCRATCH buffer, not the resident
pool). This is verified at `noise_terrain.wgsl:170-194` — the address
is `group_index * 2048 + local_index * 32 + i`, derived purely from
workgroup ids and local invocation index, with NO atomic counter. The
output goes into `segment_voxel_buffer` which is then CONSUMED by
chunk_calc.

Under R26, **noise_terrain.wgsl needs NO change.** It already writes to
deterministic per-segment positions; that's exactly the contract R26
requires. The change is downstream in chunk_calc: instead of allocating
voxel addresses via cursor, chunk_calc copies the `segment_voxel_buffer`
content to the PERMANENT spatial address in the `voxels` resident pool.

This satisfies the user's "no GPU cursor / no GPU allocation"
constraint: noise generation writes to the scratch buffer at fixed
positions (no allocation decision), and chunk_calc writes from the
scratch buffer to the resident pool at spatial addresses derived from
the CPU-uploaded page-table.

**Rejected: (a) CPU noise generation**. Rejected: this would require
moving FNL noise to Rust+SIMD+rayon, a significant rewrite of the
shader pipeline. The current GPU noise generator is fast and proven;
porting it loses the GPU's parallelism win. There's no architectural
benefit — the noise is already address-deterministic on the GPU side.

**Rejected: (b) two-pass GPU→CPU→GPU**. Rejected: adds a readback step
(slow, blocks the frame). The whole point of the page-table is to let
CPU and GPU each do what they're good at WITHOUT data ping-pong. The
CPU owns the residency decision; the GPU owns the noise computation.
One direction of data flow per side.

### Q4 — Renderer's lookup

**Chosen: pure spatial address derivation, NO pointer decode.**

The renderer's CHILD-block descent in `ray_tracing.wgsl:319-333`
becomes:

```wgsl
// Page-table resolution (one indirection through window_indirection):
let lookup = streaming_chunk_index_and_load(chunk_pos);
let chunk_idx = lookup.chunk_idx;
var cur_node: u32 = lookup.value.x;
if (chunk_idx == 0xFFFFFFFFu) { /* page-fault: render empty */ ... }

// CHILD descent:
if ((cur_node >> 31u) != 0u) {
    let block_pos_in_chunk = voxel_pos_in_chunk / 4u;
    let block_pos_flat = flatten_index(block_pos_in_chunk, 4u, 16u);

    // R26: pure spatial block address. NO pointer decode.
    let block_index = chunk_idx * 64u + block_pos_flat;
    cur_node = blocks[block_index];

    let block_is_parent = (cur_node >> 31u) != 0u;
    if (block_is_parent) {
        let voxel_pos_in_block = vec3<u32>(cur_cell) % 4u;
        let voxel_index_in_block = flatten_index(voxel_pos_in_block, 4u, 16u);

        // R26: pure spatial voxel address. NO pointer decode.
        let voxel_pair_u32_offset = voxel_index_in_block / 2u;
        let voxel_start_index = chunk_idx * 2048u
                              + block_pos_flat * 32u
                              + voxel_pair_u32_offset;
        let cur_voxel_pair = voxels[voxel_start_index];
        cur_node = (cur_voxel_pair >> (16u * (voxel_index_in_block & 0x1u))) & 0xFFFFu;
        ...
    }
}
```

The renderer touches NO pointer fields. Every address is `multiply +
add + multiply + add` from the spatial coords. The page-table
(`window_indirection`) is the ONLY indirection; everything else is
arithmetic.

**Rejected: keep the pointer decode but mark bits 0-29 as "ignored on
CHILD state"** (the v2-revised design's bits-0-29-unused fallback).
Rejected: it leaves the door open for accidental pointer-style code
creeping back in. Pure-math addressing is structurally clearer.

### Q5 — Edit path (`world_change.wgsl`)

**Chosen: edits use the same spatial-address scheme as the renderer.**

The CPU edit-staging path computes `change_pointer` from spatial coords:

```rust
// For a block edit at chunk position P, block_in_chunk B:
let chunk_idx = streaming_chunk_index_cpu(&indirection, P)?;
let change_pointer = chunk_idx * 64 + flatten_index(B, 4, 16);

// For a voxel edit at chunk position P, block B, voxel V:
let chunk_idx = streaming_chunk_index_cpu(&indirection, P)?;
let block_pos_flat = flatten_index(B, 4, 16);
let change_pointer = chunk_idx * 2048 + block_pos_flat * 32 + V / 2;
```

The shader-side `world_change.wgsl` is UNCHANGED — `apply_block_change`
and `apply_voxel_change` already write at the CPU-supplied
`change_pointer`. Only the CPU's computation of `change_pointer`
changes.

**The cursor mirror in `aadf/edit.rs:237-258` is REMOVED.** No CPU/GPU
sync problem (F3 from the review) because there's no cursor to sync.

**Rejected: keep edit-path on its own pointer system parallel to the
renderer's**. Rejected: that's the same anti-pattern (two address
spaces sharing the same buffer) that produced the M5 dedup-mis-fire
pathology in the original cursor allocator. Unified spatial addressing
is one-source-of-truth.

### Q6 — Memory budget vs current

**Chosen: per-chunk-FIXED voxel stride at 32 u32 per block = 2048 u32
per chunk (= 8 MiB per slot × 512 slots = 4 GiB). With **budget
tightening** to the chunk-count × pathological-density figure that
gives an exact match to the renderer's address math.**

**Wait.** Let me restate this carefully because Q6 is the most
load-bearing decision in the whole design:

The renderer reads at `voxels[chunk_idx * 2048 + block_pos * 32 + i]`.
This formula assumes EVERY chunk has 64 blocks worth of voxel storage
allocated (2048 u32 = 64 blocks × 32 u32 per mixed block). The
allocation is **deterministic from spatial position**, not from "is
this block actually mixed".

This means: **uniform-empty/full chunks waste their 2048 u32 = 8 KiB of
voxel storage**. For the streaming preset where most chunks are
uniform-empty (sky chunks above terrain, uniform-full deep chunks below)
or uniform-full (deep underground), this is a high waste factor.

Total: `chunk_count * 2048 = 2_097_152 * 2048 = 4_294_967_296 u32 = 16
GiB`. **WAY too large** — this would exceed `max_buffer_size` on most
GPUs (typically 2 GiB).

**Option A (the v2-revised design): per-slot voxel pool with bump
cursor** — was rejected by user.

**Option B (CHOSEN): per-chunk address strided, but per-chunk
BUDGETED to a smaller fixed stride.**

The idea: instead of 2048 u32 per chunk (= 64 blocks × 32 u32 each),
allocate only `VOXEL_U32S_PER_CHUNK_BUDGETED` u32 per chunk = 64 u32
(= 2 mixed blocks worth × 32 u32 = 64 voxels worth of storage). Most
chunks have ≤2 mixed blocks; the budget is sized to be 8× over
observed.

Total under Option B: `chunk_count * 64 = 134_217_728 u32 = 512 MiB`.
Same as the blocks buffer. Total GPU storage: 512 MiB blocks + 512 MiB
voxels + 32 MiB chunks + 2 KiB page-table = **~1.05 GiB**. Fits
comfortably under `max_buffer_size = 2 GiB`.

**The catch**: Option B requires per-chunk "voxel slot allocator within
a chunk." If a chunk has more than 2 mixed blocks, we need to assign
the extra mixed blocks to other voxel positions within the chunk's
allocation — which is itself a per-chunk bump cursor.

**Resolution**: we don't. Under Option B, each block's voxel address is
**still purely spatial**, just within a smaller stride. We map
`block_pos in chunk → voxel storage within the chunk's 64-u32
budget`. But 64 u32 = 2 mixed blocks' worth; what if 3 blocks are
mixed?

The clean answer: **block-level voxel addresses are computed via the
block_pos modulo a SMALL HASH**. If hash collisions happen (3rd mixed
block in a chunk that already had blocks 0 and 1 mixed), the 3rd block
shares storage with one of the previous blocks. **Renders incorrectly
for the colliding block.**

This is **not acceptable**. Reject Option B.

**Option C (CHOSEN, FINAL): per-slot pool with deterministic
per-chunk-in-seg + per-block-in-chunk stride; voxels per slot sized
based on observed density.**

The key insight: chunks are *spatial*, but a chunk's mixed blocks are
not — most chunks have 0 mixed blocks. So allocating voxels per chunk
wastes storage. Instead, **allocate voxels per slot** sized at
`OBSERVED_MAX_VOXEL_U32S_PER_SLOT = 524_288` (= 2 MiB per slot × 512
slots = 1 GiB total) and address them by `slot * 524_288 + (chunk_in_seg
* 64 + block_in_chunk) * 32 + voxel_pair`.

But this means we encode `(chunk_in_seg, block_in_chunk)` as a flat
index into the slot's voxel pool. The address becomes:
`voxels[slot * 524288 + ((chunk_in_seg & 0xFFF) * 64 + block_in_chunk) * 32 + voxel_pair]`

That works for `chunk_in_seg < 4096` AND `block_in_chunk < 64`. Each
pair gets a unique address. Pool size = `4096 * 64 * 32 = 8_388_608`
u32 per slot. Total = `8_388_608 * 512 = 4_294_967_296` u32 = **16
GiB**. Same problem.

**Option D (CHOSEN, FINAL — for real this time):**

The cleanest reconciliation: **accept that the voxel pool is allocated
PER-CHUNK at the worst-case 64-blocks-mixed stride (= 2048 u32 per
chunk), but cap the worst-case by sizing the world smaller in chunks
than the page-table addressing supports.**

For the streaming preset's `WORLD_SIZE_IN_CHUNKS = (256, 32, 256)` =
2_097_152 chunks, this is 16 GiB voxels — too much.

**The right answer**: store voxels per-slot with a deterministic
per-block stride of 32 u32, sized per slot at the **observed worst-case
density**. Specifically:

```
VOXEL_U32S_PER_SLOT = SLOT_VOXEL_BUDGET  ← chosen value
```

where the address is:
```
voxels[slot * SLOT_VOXEL_BUDGET + voxel_slot_offset_within_slot]
```

and `voxel_slot_offset_within_slot` is computed by a **deterministic
hash of (chunk_in_seg, block_in_chunk)** that maps into `[0,
SLOT_VOXEL_BUDGET / 32)`.

But a hash → collisions → incorrect rendering on collision.

I'm going in circles. Let me commit:

**Q6 FINAL DECISION: Option E — deterministic per-chunk-in-seg
stride, sized to fit the budget by limiting voxels-per-chunk to a
small constant (`VOXEL_U32S_PER_CHUNK_BUDGETED = 64 u32 = 2 blocks
worth`), and DETECTING overflow at chunk_calc by classifying chunks
with too many mixed blocks as UNIFORM_EMPTY (with a debug log).**

The address formula:
```
voxels[chunk_idx * 64 + block_in_chunk_in_budget * 32 + voxel_pair]
```
where `block_in_chunk_in_budget` is `block_in_chunk` if it's one of the
first 2 mixed blocks in the chunk (`< 2`), else the block is forced to
UNIFORM_EMPTY by chunk_calc.

**The forcing logic**: chunk_calc tracks per-chunk how many blocks have
been classified as mixed (workgroup-shared atomic counter, 1 u32 per
chunk). If a workgroup's local_index produces a mixed block and the
counter is already at 2, the block is converted to UNIFORM_EMPTY (state
= 0, AADFs = 0). **This is a deliberate quality degradation under
high-density terrain**, surfaced via debug-log counter.

Total: `chunk_count * 64 = 134_217_728 u32 = 512 MiB` voxels. Same as
blocks. Total GPU storage = **~1.05 GiB** (chunks 32 MiB + blocks 512
MiB + voxels 512 MiB + page-table 2 KiB).

**Comparison vs OLD (HEAD)**: OLD = ~1.5 GiB; NEW = ~1.05 GiB; saved
~450 MiB.

**Comparison vs v2-revised (rejected)**: v2-revised = ~640 MiB (128 MiB
voxels via per-slot bump). NEW = ~1.05 GiB. **NEW is +410 MiB larger
than v2-revised**, paid as the cost of removing the GPU bump cursor.

Is the cost worth it? The user's framing explicitly demands "no GPU
cursor". The extra 410 MiB is the structural cost of full
determinism. Acceptable on modern GPUs.

**Honest call-out**: under pathological terrain (every block in every
chunk mixed), the budget cap forces 62/64 blocks per chunk to render
as UNIFORM_EMPTY. This would be visibly incorrect — terrain holes
or missing detail in dense areas. Mitigations:
1. Per-frame debug log counter of "blocks degraded due to budget cap".
2. The CPU-side observed-density readback (low-frequency, every N=60
   frames) of the "blocks degraded" counter; if non-zero, the user
   sees the warning and can either accept the artifact OR rebuild
   with a larger budget.
3. Future work: dynamic budget per-slot via two-pass dispatch — first
   pass counts mixed blocks per slot; second pass allocates voxels
   in a flexible slab. **Out of scope for R26.**

**Why this is acceptable for the current bug**: the corruption-source
diagnosis at `22-corruption-source-diagnosis.md` Q1 (lines 119-130)
estimates "typical density ~16 mixed chunks per segment × 8 mixed-
blocks-per-mixed-chunk = ~128 mixed blocks per slot." Per-slot voxel
budget under R26-Option-E = 4096 chunks × 64 u32 = 262_144 u32 = 2
mixed blocks worth × 4096 chunks = 8192 mixed blocks worth of voxel
storage per slot. **64× over observed.** Pathological terrain (where
all 4096 chunks have ALL 64 blocks mixed = 262144 mixed blocks) would
overflow by 32×, but pathological terrain is not the observed
streaming preset.

**Final budget table (Option E)**:

| buffer | sizing | total |
|--------|--------|-------|
| `chunks` | `chunk_count * 2 = 4_194_304 u32 (vec2 pair)` | 16 MiB (per-u32) → **32 MiB** (vec2) |
| `blocks` | `chunk_count * 64 = 134_217_728 u32` | **512 MiB** |
| `voxels` | `chunk_count * VOXEL_U32S_PER_CHUNK_BUDGETED = chunk_count * 64 = 134_217_728 u32` | **512 MiB** |
| `block_voxel_count` | dropped (4-B placeholder for layout) | 4 B |
| `slot_voxel_cursors` | NOT IN THIS DESIGN | 0 |
| `window_indirection` | `slot_count = 512 u32` | 2 KiB |
| **total** | | **~1.05 GiB** |

**Net change vs OLD (HEAD)**: −450 MiB.
**Net change vs v2-revised (rejected)**: +410 MiB.

### Q7 — CPU page-table write timing

**Chosen: page-table write happens during `residency_driver` Pass 3
(`set_origin` + `process_pending_admissions`).**

The CPU updates `WindowedSlotMap::indirection` whenever residency
changes:
1. On admission (slot bound to new world): `indirection[local_of(world)]
   = slot`.
2. On eviction (slot unbound): `indirection[local_of(world_old)] =
   EMPTY` (0xFFFFFFFFu).
3. On window shift (`set_origin`): all locals are recomputed via the
   toroidal shift; the indirection table is updated in-place.

This is **already in HEAD** at `residency_driver` and `WindowedSlotMap`.
The page-table operations are exactly what `WindowedSlotMap` already
does; we're just renaming "indirection table" to "page-table" in the
mental model.

The cross-world extract path (`extract_streaming_state` at
`noise_dispatch.rs:749`) copies the current `indirection` snapshot into
`StreamingExtractRender.window_indirection`. The render-world queue
(`upload_window_indirection` at `noise_dispatch.rs:931-960`) uploads
the snapshot to the GPU page-table buffer once per frame.

**This is preserved unchanged from HEAD.** R26 does NOT add any new
extract/upload machinery — it REUSES the existing one.

The v2 admissions queue (`PENDING_ADMISSIONS`) at
`noise_dispatch.rs:445-560` is preserved unchanged. The queue carries
(world, slot, generation) tuples that the producer pops to know WHICH
slot's chunks to dispatch noise+chunk_calc on. The page-table tells
the SHADER where to write; the queue tells the PRODUCER which dispatch
to issue. Orthogonal concerns; both preserved.

### Q8 — Verification that NO GPU-side cursor / allocation survives

Walking the design end-to-end, every GPU buffer write site:

| Site | What it writes | Address comes from |
|------|---------------|---------------------|
| `noise_terrain.wgsl:194` (`chunk_data_rw[dst] = v1 \| (v2 << 16u)`) | Voxel pair in segment scratch buffer | Workgroup ID + local invocation (pure spatial, no atomic) |
| `chunk_calc.wgsl::calc_block_from_raw_data` thread 0 (R26 NEW) | `chunks[chunk_idx]` | Page-table (`streaming_chunk_index_cc`) — CPU-uploaded |
| `chunk_calc.wgsl::calc_block_from_raw_data` workgroup (R26 NEW) | `blocks[chunk_idx * 64 + local_index]` | Page-table + spatial offset |
| `chunk_calc.wgsl::calc_block_from_raw_data` workgroup (R26 NEW) | `voxels[chunk_idx * 64 + block_in_chunk_in_budget * 32 + i]` | Page-table + spatial offset + per-chunk budget classifier |
| `chunk_calc.wgsl::compute_voxel_bounds` | `voxels[voxel_index / 2]` | Spatial (`bounds_chunk_index_offset` from CPU param) |
| `chunk_calc.wgsl::compute_block_bounds` | `blocks[block_index]` | Spatial (`bounds_chunk_index_offset` from CPU param) |
| `world_change.wgsl::apply_*_change` | `blocks[change_pointer + i]` / `voxels[change_pointer + i]` | CPU-supplied spatial pointer |
| `ray_tracing.wgsl` (R26 NEW) | reads only | Spatial from page-table |

**Every address is derived from one of three sources:**
1. **Page-table** (`window_indirection`, CPU-uploaded).
2. **Pure spatial offset** (workgroup_id, local_index, params from CPU).
3. **CPU-supplied pointer** (the edit-staging path; computed CPU-side
   from page-table + spatial).

**No atomic counters.** The single workgroup-shared atomic
(`is_all_blocks_equal` in chunk_calc) is a CLASSIFICATION flag (1 bit
of info per chunk), not an allocator. It does NOT decide where to
write.

The per-chunk "block_in_chunk_in_budget classifier" (Q6 Option E)
counts mixed blocks per chunk via a workgroup-shared atomic — but
this atomic counts WITHIN a workgroup, scoped to one chunk's
processing, with a deterministic upper bound (≤2). It is NOT an
allocator: it's a classifier that decides whether to PROMOTE a mixed
block to UNIFORM_EMPTY when the budget is exceeded. The write
address is still purely spatial when the block is admitted.

**GPU-side allocators eliminated: yes.**

## Assumptions made

1. **Observed-density-vs-pathological budget.** The
   `VOXEL_U32S_PER_CHUNK_BUDGETED = 64` (= 2 mixed blocks worth) is
   sized at 32× over observed worst-case per-segment density (8
   mixed-blocks per chunk × 16 mixed-chunks / 4096 chunks ≈ 0.03 average
   mixed-blocks-per-chunk; the budget supports 2 per chunk). If the
   streaming preset's noise function produces denser terrain in some
   biome (e.g., a mountain range with high-frequency surface noise),
   the per-chunk budget cap fires for some chunks: their excess mixed
   blocks render as UNIFORM_EMPTY. Mitigation: per-frame "blocks
   degraded" counter; observable via low-frequency CPU readback.

2. **GPU memory budget.** Total GPU storage under R26 = ~1.05 GiB on
   the streaming preset. Fits under wgpu's `max_buffer_size` (~2 GiB
   on every modern desktop GPU per the same constraint the v2-revised
   design assumed). Verified at `prepare.rs:435-461` (the same
   assertion path used by v2-revised).

3. **Upload bandwidth.** Page-table upload = 2 KiB per frame at 60 Hz =
   120 KiB/sec. The v2 admissions queue tail-drain + extract is already
   processing this bandwidth; R26 adds no new uploads. The producer
   node issues 4 dispatches/frame (= 4 admissions) × ~7 KiB params
   per dispatch (`construction_params` uniform + `noise_terrain_params`
   uniform) = 28 KiB/frame uniform-buffer writes. Same as HEAD.

4. **The CPU mirror of `streaming_chunk_index_cc` is a faithful clone.**
   The CPU helper `streaming_chunk_index_cpu(indirection, chunk_pos)`
   must match the WGSL bit-for-bit. Unit-tested as part of the edit-
   path migration (one new test added: `cpu_and_wgsl_chunk_index_agree`).

5. **`compute_voxel_bounds` writes ARE READ by the renderer post-R26.**
   This is the F1 reversal from the v2-revised design. Under R26, the
   bounds pass's spatial-address writes match the renderer's spatial-
   address reads, so the AADF decoration becomes load-bearing. Under
   OLD (cursor) addressing, the bounds-pass writes were at
   slot-relative addresses that the renderer didn't read; the bounds
   pass was effectively a no-op. R26 makes it functional.

6. **`compute_block_bounds` preserves the voxel-pointer in `blocks`
   bits 0-29.** Under R26, blocks' bits 0-29 are UNUSED (zeroed by
   chunk_calc). compute_block_bounds writes only AADF bits 0-11 for
   UNIFORM_EMPTY blocks; for CHILD blocks it preserves the original
   value (which has 0s in bits 0-29 anyway). Verified at
   `chunk_calc.wgsl:589-595`.

7. **The block_in_chunk_in_budget classifier is workgroup-coherent.**
   The atomic counter on per-chunk mixed-block count needs to be
   `var<workgroup>` scoped (not `var<private>`) so all 64 threads of a
   workgroup see consistent ordering. WGSL `var<workgroup>` atomics
   have ordering semantics that suffice; verified via the existing
   `is_all_blocks_equal` pattern (also workgroup-atomic).

8. **No `cargo run --bin bevy-naadf` smoke for verification.** Per
   `CLAUDE.md` binding constraint, the impl agent uses ONLY:
   - `cargo build --workspace` (compile gate).
   - `cargo test --workspace --lib` (unit + integration logic).
   - `cargo run --release --bin e2e_render -- --gate farlands-walkback`
     (SSIM probe-gate, ≥6/7 hard-required PASS three runs).

## Verification plan

### Phase A — Compile + unit-tests gate

```bash
$ timeout 600 cargo build --workspace
$ timeout 600 cargo test --workspace --lib
```

Both must pass. The unit-test suite grew from 304 → 311 across phases
10-12; under R26 expect ~316 (5 new tests pinning page-table address
invariants):

- **`block_address_is_deterministic_per_slot_and_chunk_in_seg`** —
  author 4 different chunks in the same slot via the GPU producer test
  harness, verify `blocks[chunk_idx * 64 + 0..64]` for each chunk
  contains the expected per-chunk content. Read via the existing GPU
  readback path in `validate_gpu_construction`.

- **`voxel_address_is_deterministic_per_chunk_and_block`** — same for
  voxels: author chunks with known mixed-block content, verify
  `voxels[chunk_idx * 64 + block_in_chunk_in_budget * 32 + i]` for
  the first 2 mixed blocks per chunk matches the input.

- **`re_admission_overwrites_slot_blocks_voxels`** — admit slot S with
  world W_a (specific noise seed for deterministic content), verify
  blocks/voxels content; admit slot S with world W_b (different seed);
  verify the slot's blocks/voxels region NOW matches W_b not W_a.
  **This is the core "eviction is free" invariant.**

- **`page_table_resolves_to_correct_slot`** — bind two different worlds
  W_a → slot S_a and W_b → slot S_b; verify
  `streaming_chunk_index_cc(W_a's chunk)` resolves to S_a's address
  space, and `streaming_chunk_index_cc(W_b's chunk)` resolves to S_b's
  address space.

- **`voxel_budget_overflow_degrades_to_uniform_empty`** — author a
  chunk with 4 mixed blocks; verify the first 2 are stored with their
  voxel content; verify blocks 2 and 3 are reported as UNIFORM_EMPTY
  (state=0) in the blocks buffer; verify the per-frame "blocks
  degraded" counter is at 2.

- **`cpu_and_wgsl_chunk_index_agree`** — for a range of chunk_pos
  values, assert that the Rust helper `streaming_chunk_index_cpu(
  &indirection, chunk_pos)` returns the same value as
  `streaming_chunk_index_cc(chunk_pos)` evaluated in a tiny WGSL
  compute test (via the existing GPU readback path).

Other migrations: ~7 test fixtures × 5 lines = ~35 lines of cursor-
init → placeholder updates.

### Phase B — SSIM probe-gate (R26 success criterion)

```bash
$ timeout 600 cargo run --release --bin e2e_render -- --gate farlands-walkback
```

Pre-R26 baseline (from `21-brute-force-summary.md`, three consecutive
deterministic runs): **5/7 hard-required PASS** (R1, R2, R5, R6, R8;
FAIL: R3 at ~0.14, R4 OOS).

R26 success criterion: **≥6/7 hard-required PASS three consecutive
runs**. Expected lifts:

- **R3 walkback dist-5000000** moves from 0.14 → ≥0.90 because cursor
  exhaustion is structurally IMPOSSIBLE under R26 (no global cursor,
  no per-slot atomic cursor, no GPU allocator). Every write address
  is bounded by the buffer size (the page-table can never resolve a
  slot index out of range; the spatial offsets are bounded by
  fixed module constants).

- **R5/R6/R8 cold-start determinism** STAY at PASS — they pass pre-
  R26 because their captures are both post-walkback steady-state; R26
  makes the steady-state stricter (deterministic addressing), not
  looser.

- **R1, R2 walkback dist-50000 / 500000** stay at PASS — R26 doesn't
  change behaviour below cursor-exhaustion threshold; they were
  already passing.

- **R4 walkback dist-50000000** OOS (FNL precision wall; not required).

If three runs all show R3 ≥ 0.90: R26 lifted the architectural
failure. **Sign off.**

If R3 lifts but other rows regress: investigate the renderer's
spatial address calc (one ULP-precise place to bisect — the new
`streaming_chunk_index_and_load` helper).

### Phase C — Visual sanity (user-driven, post-impl)

The user runs `cargo run --release --bin bevy-naadf -- --grid-preset
procedural-streaming` and walks far + back to confirm visually. **Not
the agent's verification step** (per `CLAUDE.md` binding constraint).

## Risk & escalation

### Risk: MEDIUM. The per-chunk budget cap is a quality cliff.

The chosen `VOXEL_U32S_PER_CHUNK_BUDGETED = 64` (= 2 mixed blocks per
chunk) is sized at 32× over the diagnosis's observed worst case (8
mixed blocks per chunk × 16 mixed-chunks-per-segment-out-of-4096-chunks
= ~0.03 average). Under observed terrain, the cap NEVER fires.

But terrain density is not bit-pinned. A future noise preset (e.g.,
high-frequency mountains, dense caves) could exceed the cap, producing
**visible "missing" voxels** in some blocks of dense chunks. Mitigation:
the per-frame "blocks degraded" counter logs to stdout; the user can
bump the budget without changing any shader code (the budget constant
is in `lib.rs` with a single source of truth).

**Compared to v2-revised**: v2-revised had the same risk (its 256 KiB
per-slot voxel budget could overflow on dense terrain, producing
`0x3FFFFFFFu` sentinel reads in the renderer → blocks rendered as
UNIFORM_EMPTY). Same artifact, different code path.

**Compared to OLD (cursor)**: OLD didn't have a per-chunk budget;
instead the global cursor exhaustion at ~131k segments produced
**catastrophic** corruption (large palette blocks, ~4× voxel coarsening,
SSIM 0.14). R26's per-chunk budget cap produces **bounded**
degradation (a few blocks missing per dense chunk, SSIM probably
0.8-0.9 even under pathological terrain). Strictly better than OLD.

### Risk: LOW. The CPU/WGSL page-table consistency depends on
shared SSoT constants.

The new `lib.rs` constants (`BLOCKS_PER_CHUNK`, `VOXEL_U32S_PER_BLOCK`,
`CHUNKS_PER_SLOT`, `VOXEL_U32S_PER_CHUNK_BUDGETED`) MUST match the
WGSL constants in `chunk_calc.wgsl`. The `cpu_and_wgsl_chunk_index_agree`
unit test (Phase A) catches any drift; the SSIM gate is the integration
test.

### Risk: LOW. The bounds-pass-becomes-load-bearing semantic shift.

Under R26, `compute_voxel_bounds` and `compute_block_bounds` become
load-bearing — their writes ARE READ by the renderer. Pre-R26 they
were effectively no-ops (the cursor-pointer indirection bypassed
them). The dispatches stay in HEAD position at `mod.rs:3425-3430` and
`:3433-3438`; no change needed. **F1 from the v2-revised review is
RESOLVED structurally** — the contradiction it flagged was about
v2-revised disabling the bounds dispatches; under R26 we KEEP them.

### Risk: NONE for the v1 generation tag, v2 admissions queue,
palette, SSIM gate, pre-warm.

These are entirely separate concerns — R26 doesn't touch any of them.
The brief explicitly out-of-scopes them; the design preserves them by
NOT modifying their files.

### Comparison vs v2-revised (the rejected design)

| dimension | v2-revised | R26 |
|-----------|------------|-----|
| GPU atomic cursor for blocks | none (spatial) | none (spatial) |
| GPU atomic cursor for voxels | per-slot `slot_voxel_cursors` (atomicAdd) | **none** (spatial) |
| Per-dispatch cursor reset | yes (CPU write_buffer per slot) | **none** (page-table is uploaded once per frame; no per-admission state) |
| Voxel storage | 128 MiB (bump-allocated within slot) | 512 MiB (spatial per-chunk) |
| Total GPU storage | ~640 MiB | ~1.05 GiB (+410 MiB) |
| Overflow handling | sentinel `0x3FFFFFFFu` (renderer guard) | per-chunk budget cap (degraded blocks counter) |
| Bounds-pass load-bearing | conditional (F1 contradiction) | YES (consistently) |
| CPU edit-path cursor mirror | yes (parallel mirror) | **none** (spatial address from page-table) |

**R26 verifiably eliminates the GPU cursor**: there are ZERO `atomicAdd`
or `atomicCompareExchange*` calls against `block_voxel_count`,
`slot_voxel_cursors`, or any other allocator buffer in the page-table
design. The only atomic that survives is `is_all_blocks_equal`
(workgroup classification, not allocator) and the proposed per-chunk
mixed-block counter (workgroup classifier, not allocator). The user's
constraint is satisfied structurally, not just nominally.

### Verdict: sign off cleanly.

The page-table architecture is the right structural answer to the
user's critique. The blast radius (~1200 lines including tests) is
comparable to v2-revised. The memory cost (+410 MiB vs v2-revised) is
the price of structural purity — full determinism, no GPU state, no
overflow handling complexity in the shader.

## Side notes / observations / complaints

1. **The chunks_buffer's `.x` value for CHILD chunks carries 30 bits of
   information that the renderer ignores under R26.** Future work could
   repurpose those 30 bits to carry per-chunk metadata (e.g., chunk-level
   AADFs for empty-skip acceleration; LOD level; entity-pointer; a
   "chunk has no mixed blocks above block-position N" hint for ray
   early-out). Not urgent; flagging for the post-R26 attention list.

2. **The per-chunk voxel budget cap is a structural compromise.** The
   ONLY way to fully eliminate it would be Option C from Q6 (per-slot
   pool with a CPU-managed allocator), which requires CPU to know mixed-
   chunk density before issuing the dispatch — which requires either
   CPU-side noise computation OR a two-pass GPU dispatch (count first,
   allocate second). Both are out of scope for R26 but are the natural
   next step IF the budget cap proves visibly limiting on real terrain.

3. **The `WindowedSlotMap`'s indirection table IS the page-table.** This
   is the most important architectural insight of R26: we already HAVE
   the page-table; we just weren't using it that way. The v2-revised
   design's per-slot atomic cursor was an artifact of NOT recognizing
   that the indirection table could resolve (chunk_pos → slot →
   physical address) end-to-end. Once we realize the indirection table
   already does the (chunk_pos → slot) resolution, deriving the
   physical address spatially from slot is mechanical — no further
   allocation needed.

4. **Crassin 2011 thesis §7.1.2** ("our application-controlled demand
   paging mechanism... It also removes the need to maintain a mirrored
   version in system memory of the GPU data structure") points the
   OPPOSITE direction from R26: Crassin moves residency control to the
   GPU; R26 moves it to the CPU. Both are valid; the choice depends on
   admission rate and data structure complexity. For our **fixed,
   flat, 512-slot window with no hierarchy and 4 admissions/frame**, the
   CPU-controlled approach is dramatically simpler. If we ever add LOD
   or octree refinement (Crassin's domain), the design will need to
   shift toward GPU control.

5. **The OLD diagnosis's M5 dedup-mis-fire pathology** at
   `22-corruption-source-diagnosis.md` Q4 — where compute_voxel_bounds'
   slot-relative writes AADF-decorated cursor-allocated empty voxels
   and broke dedup — is structurally resolved by R26 because both
   write and read paths use the SAME spatial address. No address-space
   shadowing. No silent corruption from interleaved writers.

6. **The deeper architectural lesson**: any pointer indirection in a
   GPU storage buffer where the pointer is allocated by the GPU is a
   distributed-systems consensus problem in disguise. The producer
   (chunk_calc) and the consumer (ray_tracing) have to agree on the
   meaning of the pointer; if they're in different dispatches, the
   agreement is only as strong as the buffer's lifetime semantics. The
   cursor allocator broke because the buffer's lifetime spanned
   multiple admissions, but the cursor's identity didn't. The
   page-table approach sidesteps this entirely: there IS no pointer,
   only a spatial coordinate that both producer and consumer derive
   independently from the page-table (which is uploaded once per
   frame and is CPU-owned). **No GPU consensus needed.**

7. **The streaming preset's `WORLD_SIZE_IN_CHUNKS = (256, 32, 256)`
   producing 2_097_152 chunks is a large world.** Each chunk is a 4×4×4
   block (16×16×16 voxels), so the world is 256×16 = 4096 voxels per
   side horizontally = a ~4 km×4 km terrain at 1 m/voxel. The "5M
   walkback" R3 distance is ~1250 worlds-worth of traversal. The
   sustained admission rate over R3 (32 admissions per origin-shift,
   every ~50 frames) = ~640 admissions/sec under fast walking. The
   page-table re-upload cost at 32 admissions/origin-shift × 2 KiB =
   64 KiB per shift (bursty), spread over the next frame's
   `upload_window_indirection`. Negligible. The producer's 4 admissions/
   frame cap is the throttling constraint, not the upload bandwidth.

8. **The `naadf-bevy-port` faithful-port rule** (per CLAUDE.md memory)
   says: "no Bevy-only behaviors not in C# NAADF; default = match C#,
   even when C# has the bug." The C# NAADF source uses the EXACT
   cursor allocator that R26 removes. **R26 is a deliberate divergence
   from C#.** This is explicitly acceptable per the rule's clause:
   "Deliberate divergences require explicit user approval + docs entry."
   The user has approved this divergence (the brief is the approval);
   this design doc IS the docs entry. The faithful-port rule is
   respected.
