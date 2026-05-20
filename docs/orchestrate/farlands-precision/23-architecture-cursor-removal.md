# Phase 23 — Architectural restructure: cursor removal + slot-relative addressing

Pinned to HEAD `2f5e63f` (pre-architect checkpoint after the brute-force
escape-hatch fired at 5/7 hard-required PASS with R3 stuck at 0.14). Authored
from the corruption-source diagnosis in `22-corruption-source-diagnosis.md`
and the user's architectural framing: chunk generation should be fire-and-
forget per slot, with the GPU pool resource decoupled from the coordinate
system.

The v1 generation tag, the v2 admissions queue + tail drain, the 50k pre-warm,
the palette voxel coloring, the SSIM gate machinery, W3, `bounds_calc.wgsl`,
and Precision Shape A-full are ALL out of scope and stay in HEAD untouched.
This design REPLACES exclusively the cursor allocator
(`block_voxel_count[0..2]` atomic-bump cursors in
`chunk_calc.wgsl:330,457`) with slot-relative addressing and a per-slot
voxel bump-cursor that resets on every dispatch.

## Design (2026-05-20)

### Architectural shift — OLD vs NEW addressing

OLD (cross-dispatch cursor allocator):
```
                CPU sets nothing per dispatch
                       │
chunk_calc dispatch ──►│  reads/writes:
  (per slot, 4096      │    blocks_buffer[atomicAdd(&block_voxel_count[1], 64)
   chunks × 64 blocks) │                  + flatten_block_pos] = block_value
                       │    voxels_buffer[(atomicAdd(&block_voxel_count[0], 64)
                       │                  >> 1) + i] = voxel_value
                       │    chunks_buffer[slot_relative_idx].x =
                       │      state_bits | new_base   ← pointer into blocks buffer
                       │
                       ▼
   block_voxel_count grows MONOTONICALLY across every per-segment dispatch
   the streaming branch issues. No reset path. 5M walkback exhausts the
   buffer; OOB writes silently dropped; renderer reads zeros; visible
   precision-wall-style coarsening at /03 capture. R3 SSIM = 0.14.
```

NEW (slot-relative + per-slot bump for voxels-only):
```
                CPU sets per-segment dispatch:
                  slot_voxel_cursors[slot] = 0
                       │
chunk_calc dispatch ──►│  reads/writes:
  (per slot, 4096      │    blocks_buffer[chunk_idx * 64 + block_pos] = block_value
   chunks × 64 blocks) │                                                ▲
                       │                                                │
                       │    chunk_idx = streaming_chunk_index(chunk_pos)
                       │              = slot * 4096 + chunk_in_seg_idx
                       │
                       │    voxels_buffer[slot * VOX_BUDGET_PER_SLOT
                       │                  + atomicAdd(&slot_voxel_cursors[slot], 32)
                       │                  + i] = voxel_value
                       │    chunks_buffer[chunk_idx].x =
                       │      state_bits | first_voxel_type_or_aadf_bits
                       │       ← NO pointer; ONLY state + AADF/first-type
                       │       (for CHILD state the low bits 0-29 are
                       │       UNUSED; renderer ignores them)
                       │
                       ▼
   blocks address is PURE SPATIAL — chunk_idx * 64 + block_pos.
   voxels address uses a PER-SLOT bump cursor that is RESET BEFORE EACH
   dispatch. Cursor is bounded by VOXEL_BUDGET_PER_SLOT_U32 = 65 536
   (256 KiB / slot, 32× safety over observed density).
   No cross-dispatch state. Eviction is free: next bind overwrites.
```

The structural property the diagnosis demanded — "each per-segment dispatch
writes its own slot's blocks/voxels region with NO cross-dispatch dependency"
— is satisfied. The voxel bump-cursor exists only WITHIN a single dispatch
(reset to 0 before, bounded by 65 536 during, never read across dispatches).

### Storage budget

For the streaming preset (`WORLD_SIZE_IN_CHUNKS = (256, 32, 256)`,
`chunk_count = 2_097_152`, `slot_count = 512` of `4096` chunks each):

| buffer | OLD sizing | NEW sizing | factor |
|--------|------------|------------|--------|
| `blocks` | `chunk_count * 64 = 134 217 728 u32 = 512 MiB` | `chunk_count * 64 = 134 217 728 u32 = 512 MiB` | **unchanged** |
| `voxels` | `chunk_count * 128 = 268 435 456 u32 = 1 GiB` | `512 * 65 536 = 33 554 432 u32 = 128 MiB` | **÷8** |
| `block_voxel_count` (global cursor) | 8 B (2 u32 atomics) | **removed** | — |
| `slot_voxel_cursors` (new, per-slot) | — | `512 * 4 = 2 KiB` | new |
| **total** | **1.5 GiB** | **640 MiB** | **÷2.4** |

For non-streaming presets (vox / procedural-static / default — `chunk_count`
small, e.g. 32 for tests):
- Use the SAME slot-relative scheme treating the whole world as `slot=0`.
- `slot_voxel_cursors` is a 1-element atomic buffer.
- `voxels` is sized `1 * VOXEL_BUDGET_PER_WHOLE_WORLD_U32 = max(chunk_count *
  worst-case-per-chunk, 2_097_152)` u32 — the validate/oracle paths' per-test
  scaffolding keeps providing the buffer explicitly sized to its test scene.

### File-by-file touch list

The blast radius is contained: shaders (3 files), Rust GPU plumbing (3 files),
tests (1 file with 6 fixtures), the chunks_buffer encoding accessor (1 file).

#### 1. `crates/bevy_naadf/src/assets/shaders/chunk_calc.wgsl`

Add new binding-9 `slot_voxel_cursors: array<atomic<u32>>` (length = 512 for
streaming, 1 for non-streaming).

Remove the cursor encode from `calc_block_from_raw_data` and rewrite
`get_voxel_pointer`:

- **`chunk_calc.wgsl:330`** — `let original_index = atomicAdd(&block_voxel_count[0], 64u);`
  becomes (inside the new `get_voxel_pointer` body, see below):
  ```
  // R1 — per-slot bump cursor; reset to 0 on every per-segment dispatch.
  // `slot_idx` is derived from the chunk_calc dispatch's slot binding.
  let slot_idx = current_slot();
  let local_offset = atomicAdd(&slot_voxel_cursors[slot_idx], 32u);
  let voxel_u32_start = slot_idx * VOXEL_BUDGET_PER_SLOT_U32 + local_offset;
  ```
  Where `current_slot()` is derived from the workgroup's chunk position via
  `streaming_chunk_index_cc(chunk_pos) / 4096u` for streaming, `0u` for
  non-streaming (single-element cursor array).

- **`chunk_calc.wgsl:307-385`** — `get_voxel_pointer` simplifies dramatically.
  Drop the entire hash-map dedup path (Q3 below justifies). New body:
  ```
  fn get_voxel_pointer(slot_idx: u32, voxel_raw_start: u32) -> u32 {
      let local_offset = atomicAdd(&slot_voxel_cursors[slot_idx], 32u);
      // Overflow detection: 0x3FFFFFFFu sentinel ("no voxel storage").
      if (local_offset + 32u > VOXEL_BUDGET_PER_SLOT_U32) {
          return 0x3FFFFFFFu;
      }
      let voxel_u32_start = slot_idx * VOXEL_BUDGET_PER_SLOT_U32 + local_offset;
      for (var i: u32 = 0u; i < 32u; i = i + 1u) {
          voxels[voxel_u32_start + i] = segment_voxel_buffer[voxel_raw_start + i];
      }
      return voxel_u32_start;
  }
  ```
  Hash map / probe / CAS / pending busy-wait all GONE. The function shrinks
  from ~80 lines to ~12.

- **`chunk_calc.wgsl:447-477`** — the per-chunk block-cursor `atomicAdd(
  &block_voxel_count[1], 64u)` REMOVED. Replace with spatial derivation:
  ```
  if (local_index == 0u) {
      var state: u32;
      if (atomicLoad(&is_all_blocks_equal) != 0u) {
          // UNIFORM_EMPTY / UNIFORM_FULL — bits 30-31 carry state code.
          // Bits 0-14 carry first_voxel_type; bits 15-29 = 0 (W3-grown
          // AADFs go here if streaming W3 is ever enabled; today they
          // stay 0).
          let s = select(BLOCK_STATE_UNIFORM_FULL, BLOCK_STATE_UNIFORM_EMPTY,
                         first_voxel_type == 0u);
          state = first_voxel_type | (s << 30u);
      } else {
          // CHILD — bits 30-31 carry the state code; bits 0-29 are UNUSED
          // under R1 (the renderer computes block address from chunk_pos
          // directly). Zero them for cleanliness.
          state = BLOCK_STATE_CHILD << 30u;
      }
      let chunk_idx = streaming_chunk_index_cc(chunk_pos);
      if (chunk_idx != 0xFFFFFFFFu) {
          chunks[chunk_idx] = vec2<u32>(state, 0u);
      }
      // For CHILD chunks, the block-base address is now spatial.
      atomicStore(&insert_block_index, chunk_idx_or_zero(chunk_idx));
  }
  ```
  The `blocks[base + local_index] = block` write at line 476 becomes:
  ```
  if (atomicLoad(&is_all_blocks_equal) == 0u) {
      let chunk_idx = streaming_chunk_index_cc(chunk_pos);
      if (chunk_idx != 0xFFFFFFFFu) {
          blocks[chunk_idx * 64u + local_index] = block;
      }
  }
  ```
  The `insert_block_index` workgroup-shared atomic could now be DROPPED
  entirely — every thread that needs the block-base recomputes it directly.

- **Add binding-9 declaration** at top of bindings section (line ~138):
  ```
  @group(0) @binding(9)
  var<storage, read_write> slot_voxel_cursors: array<atomic<u32>>;
  ```

- **Add module constant** for the per-slot voxel budget (line ~286):
  ```
  const VOXEL_BUDGET_PER_SLOT_U32: u32 = 65536u; // 256 KiB / slot
  ```

- **`chunk_calc.wgsl:497-552`** (`compute_voxel_bounds`) — already operates
  at slot-relative addresses (`bounds_chunk_index_offset = slot * 4096`).
  Under R1 this becomes the canonical read path (Q5). No change to the
  addressing math; only the comment block updates to reflect that the
  block_index it computes (`block_base + ...`) is now the SAME address
  the renderer reads at, not a "dead memory" overwrite.

- **`chunk_calc.wgsl:559-596`** (`compute_block_bounds`) — same: already
  slot-relative. No change.

#### 2. `crates/bevy_naadf/src/assets/shaders/world_change.wgsl`

The `apply_block_change` / `apply_voxel_change` shaders write at
`change_pointer + local_index` where `change_pointer` is CPU-supplied. The
CPU side computes `change_pointer` today by reading the chunks_buffer
cursor pointer (`cur_node & 0x3FFFFFFFu`). Under R1:

- The CPU's edit-staging path (`crates/bevy_naadf/src/aadf/edit.rs` —
  the `voxel_cursor` / `block_cursor` tracker — already mentioned at
  `edit.rs:237-249`) must be rewritten to compute `change_pointer` as
  `chunk_idx * 64 + block_pos` (blocks) or `slot * VOXEL_BUDGET_PER_SLOT_U32
  + slot_voxel_cursors[slot]`-as-staged (voxels).
- The voxel-edit case is the interesting one: an edit to a previously-CHILD
  block needs a voxel slot. Under the cursor allocator the CPU bumped its
  own mirror of `block_voxel_count[0]` to choose an address. Under R1 the
  CPU mirror of `slot_voxel_cursors[slot]` plays the same role — bumped on
  every voxel-changing edit, reset on slot eviction.
- This is the same shape today, just with one cursor per slot instead of
  one global cursor. The change is mechanical.

- **Remove binding-3 `block_voxel_count` from `world_change.wgsl:122`** (or
  keep as a 1-u32 placeholder for layout compatibility — see Q6 transition).
- **Add binding-9 `slot_voxel_cursors`** at `world_change.wgsl:138` to mirror
  the chunk_calc binding. NOT read by world_change shaders directly; the
  CPU side reads it via readback when staging edits.

#### 3. `crates/bevy_naadf/src/assets/shaders/ray_tracing.wgsl`

Two ULP-precise changes:

- **`ray_tracing.wgsl:319-321`** — replace `(cur_node & 0x3FFFFFFFu) +
  flatten_index(block_pos_in_chunk, 4u, 16u)` with the spatial computation:
  ```
  // R1: block address is deterministic from chunk position. The chunk_idx
  // is the slot-indexed index we just read chunks_buffer.x from.
  let chunk_idx = streaming_chunk_index(chunk_pos);
  let block_index = chunk_idx * 64u + flatten_index(block_pos_in_chunk, 4u, 16u);
  ```
  Note: `chunk_idx` was computed inside `streaming_chunk_load` and dropped;
  add a paired helper `streaming_chunk_index_and_load(chunk_pos) ->
  (u32, vec2<u32>)` that returns BOTH the index and the loaded value in
  one call. This avoids the lookup-then-recompute pattern.

- **`ray_tracing.wgsl:331-333`** — replace `(cur_node & 0x3FFFFFFFu) +
  voxel_index_in_block / 2u` (cur_node is the BLOCK value here) with:
  ```
  // R1: voxel address is per-slot bump-cursor-allocated, encoded in
  // bits 0-29 of the BLOCK value (unchanged from today's encoding).
  // The block value still carries the voxel_u32_start; only the chunks_buffer
  // pointer encoding changed.
  let voxel_start_index = (cur_node & 0x3FFFFFFFu) + voxel_index_in_block / 2u;
  ```
  **This line stays identical.** The chunks_buffer pointer encoding (line
  320 above) was removed; the BLOCKS pointer encoding (line 332 here) STAYS.
  The reason: blocks-to-voxels encoding is still pointer-based because the
  voxel allocation is bump-cursor-allocated per slot (not deterministic
  spatial), so the BLOCK value must still tell the renderer "your voxel
  payload starts at u32 index X" where X is the per-slot-bump-cursor result
  encoded into the block at chunk_calc time. The renderer just reads it.

  **Critically:** the encoded `voxel_u32_start` is NOT the cursor — it's an
  ABSOLUTE address into the `voxels` buffer at `slot * VOXEL_BUDGET_PER_SLOT_U32
  + bump_offset`. Under 128 MiB voxels = 33 554 432 u32 = 2^25, this fits in
  25 bits; 30 bits is plenty.

  **Sentinel handling**: a voxel pointer of `0x3FFFFFFFu` means "overflow"
  (the dispatch's bump cursor exceeded the slot's voxel budget). The
  renderer must NOT dereference at that address. Add a guard:
  ```
  if ((cur_node & 0x3FFFFFFFu) == 0x3FFFFFFFu) {
      // Overflow sentinel — treat as uniform-empty. The renderer's
      // existing zero-AADF fallback steps one voxel per loop.
      cur_node = 0u; // state == 0, no bits set
  } else {
      let voxel_start_index = (cur_node & 0x3FFFFFFFu) + voxel_index_in_block / 2u;
      ...
  }
  ```
  In practice with `VOXEL_BUDGET_PER_SLOT_U32 = 65 536` and typical density
  ~4 KiB voxels per slot, the sentinel never fires.

#### 4. `crates/bevy_naadf/src/assets/shaders/world_data.wgsl`

- **`world_data.wgsl:230-236`** — extend `streaming_chunk_load` to a
  paired helper that also exposes the chunk_idx (used by the new spatial
  block-address compute in ray_tracing.wgsl):
  ```
  fn streaming_chunk_index_and_load(chunk_pos: vec3<u32>) -> vec2<u32> {
      // Returns (chunk_idx, packed_chunk_value).
      let idx = streaming_chunk_index(chunk_pos);
      if (idx == 0xFFFFFFFFu) {
          return vec2<u32>(0xFFFFFFFFu, 0u);
      }
      return vec2<u32>(idx, chunks[idx].x);  // .y unused at this load site
  }
  ```
  Alternative shape: have `streaming_chunk_load` return a `vec3<u32>` of
  `(idx, chunks_x, chunks_y)`. Pick the cleaner.

- **Update the encoding-contract docstring** (`world_data.wgsl:55-85`) to
  reflect that `chunks_buffer.x` for state==CHILD chunks no longer carries
  a pointer; the block address is derived spatially from `chunk_idx`.

#### 5. `crates/bevy_naadf/src/render/prepare.rs`

- **`prepare.rs:365-391`** — `blocks_alloc_len` / `voxels_alloc_len`
  derivation REWRITTEN:
  ```rust
  let blocks_alloc_len = if gpu_producer_enabled {
      // R1 (Phase 23): deterministic per-chunk addressing — every chunk
      // gets a fixed 64-u32 slot. Total = chunk_count * 64. Identical to
      // pre-R1 sizing (the W2_BUFFER_HEADROOM_MUL is no longer needed
      // because there is no cursor that can overshoot).
      let from_chunks = chunk_count_u64.saturating_mul(64);
      from_chunks.max(64) as usize
  } else { /* unchanged: CPU mirror path */ };

  let voxels_alloc_len = if gpu_producer_enabled && streaming_active {
      // R1 (Phase 23): per-slot bump-cursor — 256 KiB / slot * 512 slots
      // = 128 MiB total. Was 1 GiB pre-R1.
      let voxel_budget_per_slot: u64 = 65536; // u32 elements = 256 KiB
      let slot_count: u64 = (slots_x * slots_y * slots_z) as u64;  // 512
      (voxel_budget_per_slot * slot_count) as usize
  } else if gpu_producer_enabled {
      // Non-streaming: treat the whole world as slot=0; per-world budget.
      let from_chunks = chunk_count_u64.saturating_mul(128);
      from_chunks.max(32) as usize
  } else { /* unchanged */ };
  ```

- **Add `slot_voxel_cursors_alloc_len`**: 512 u32 for streaming, 1 for
  non-streaming. Allocate `gpu.slot_voxel_cursors: Option<Buffer>` parallel
  to today's `gpu.block_voxel_count: Option<Buffer>`.

#### 6. `crates/bevy_naadf/src/render/construction/mod.rs`

- **`mod.rs:1330-1337`** — DROP the global `block_voxel_count` seeding
  (`render_queue.write_buffer(&buf, 0, &[64u32, 64u32])`). Keep the buffer
  as a 4-byte placeholder if the shader-layout still references binding-3
  (transition phase, Q6) — eventually delete.

- **Add `slot_voxel_cursors` allocation + per-dispatch reset**: in the
  producer's per-segment loop at `mod.rs:3289-3439`, BEFORE the per-segment
  encoder is created, write `0u32` to `slot_voxel_cursors[slot.0]` via
  `render_queue.write_buffer`. One CPU-to-GPU 4-byte write per slot per
  dispatch (~4 slots/frame = 16 B/frame — negligible).

- **`mod.rs:2280-2290`** (W2 placeholder allocation) — same: drop the
  global `block_voxel_count` seed; the W2 path doesn't need it. Add
  per-slot cursors if W2 also uses the new bump allocator (Q7).

- **bind-group layouts** — extend the `construction_world_layout` (8
  bindings → 9 bindings) to add `slot_voxel_cursors` at binding 9. Mirrors
  the existing `window_indirection` binding at slot 8.

#### 7. `crates/bevy_naadf/src/aadf/edit.rs`

CPU-side voxel/block cursor mirror tracker (lines 237-249 comment):
- `voxel_cursor: u32` becomes `slot_voxel_cursors: Vec<u32>` indexed by
  `slot.0`. Per-slot bump, reset on slot eviction. Read by the
  edit-staging path to compute `change_pointer` for `apply_voxel_change`.
- `block_cursor: u32` is REMOVED (block addresses are deterministic now).
- The edit-staging path's `change_pointer` for blocks = `chunk_idx * 64 +
  block_pos`. The CPU computes `chunk_idx` from the edit's world-coord via
  the same indirection-table lookup the shader does.

This is the file that previously held the only NON-streaming caller of the
cursor allocator (the W2 edit path). It needs the same per-slot refactor
as the streaming path because the world_change.wgsl shader ALSO follows
the slot-relative layout.

#### 8. Tests — `crates/bevy_naadf/src/render/construction/mod.rs` (6 fixtures)

Per the diagnosis (line 482), ~6 test fixtures × ~10 lines each = ~60 lines
of test fixtures plus the actual test bodies that assert against the
cursor. Categorisation:

- **(a) Delete entirely (test the cursor mechanism)**: ~1 test —
  `validate_gpu_construction`'s cursor-byte-equality assertion (line 4475:
  `block_voxel_count_init = vec![64u32, 64]` + the post-dispatch readback
  + compare). The cursor doesn't exist; the test is meaningless.
  **Counter-proposal**: rewrite the assertion to compare `slot_voxel_cursors[0]`
  against a known-good cursor value derived from the test scene's
  mixed-block count. Easier than deletion.

- **(b) Migrate (use cursor fixture but test something else)**: ~5 tests
  — `validate`, `scaled`, `multi-segment`, `tile`, `oasis`, `w1` —
  these provide `block_voxel_count_init = vec![64u32, 64]` to bind the
  shader's layout slot, then verify chunk_calc's OUTPUT (blocks contents,
  voxels contents, chunks_buffer state). Migration: replace the
  `block_voxel_count_init` allocation with `slot_voxel_cursors_init =
  vec![0u32; 1]` (or whatever slot count the test uses). The shader-
  bind-group descriptor's binding-3 entry changes to binding-9. The
  output assertions stay valid (the blocks/voxels contents are the same;
  only the cursor variable is gone).

- **(c) Unaffected**: most W2 / W3 / bounds tests don't touch
  `block_voxel_count` directly. The shader-layout change for
  `chunk_calc.wgsl` rebinds binding-3 to a placeholder OR removes it; W2
  tests that bind the placeholder need a single-line update.

Estimated total test-migration line count: 6 fixtures × ~10 lines + 6
bind-group descriptor updates × ~5 lines = ~90 lines. NOT the diagnosis's
~500-line worst case — most of the cursor allocator's complexity lived
in the shader and the producer's per-dispatch invocation, not in test
fixtures.

### Data-flow summary

```
   ┌──────────────────────────────────────────────────────────────────┐
   │ residency_driver (main world, exclusive)                         │
   │   Pass 3 binds W_new → slot_S (windowed_slot_map)                │
   │   Pass 4 pushes (W_new, slot_S, gen) to admissions_this_frame    │
   │   Tail-drain pushes to PENDING_ADMISSIONS (v2)                   │
   └──────────────────────────────┬───────────────────────────────────┘
                                  │ extract barrier (Bevy)
                                  ▼
   ┌──────────────────────────────────────────────────────────────────┐
   │ naadf_gpu_producer_node (render world)                           │
   │   pops up to cap admissions (with 3-layer validation)            │
   │   FOR EACH (W, slot, gen):                                       │
   │     -- R1 NEW: reset the per-slot voxel bump-cursor.             │
   │     render_queue.write_buffer(&slot_voxel_cursors, slot * 4, 0u) │
   │                                                                  │
   │     -- existing: build noise_terrain_params (with seg_origin)    │
   │     -- existing: build construction_params (bounds_chunk_offset) │
   │     -- existing: per-segment encoder ──                          │
   │       noise_terrain ──► segment_voxel_buffer                     │
   │       chunk_calc ────► chunks[chunk_idx], blocks[chunk_idx*64+], │
   │                         voxels[slot*BUDGET + bump_cursor + i]    │
   │       compute_voxel_bounds ──► blocks[chunk_idx*64+] (AADFs)     │
   │       compute_block_bounds ──► chunks[chunk_idx] (AADFs)         │
   │       submit                                                     │
   │     push_dispatched_once_ack(slot, gen)                          │
   └──────────────────────────────┬───────────────────────────────────┘
                                  │ next frame
                                  ▼
   ┌──────────────────────────────────────────────────────────────────┐
   │ ray_tracing.wgsl::shoot_ray (render world, per-pixel)            │
   │   FOR EACH ray cell:                                             │
   │     chunk_idx = streaming_chunk_index(chunk_pos)                 │
   │     chunk_texel = chunks[chunk_idx]                              │
   │     IF CHILD chunk:                                              │
   │       -- R1 NEW: spatial block address                           │
   │       block_idx = chunk_idx * 64 + flatten_block_pos             │
   │       block_value = blocks[block_idx]                            │
   │       IF block is mixed:                                         │
   │         -- UNCHANGED: voxel pointer in block_value bits 0-29     │
   │         voxel_idx = (block_value & 0x3FFFFFFFu) + voxel_in_block/2│
   │         voxel = voxels[voxel_idx]                                │
   └──────────────────────────────────────────────────────────────────┘
```

Eviction is **free**: when slot_S evicts world W_old and binds W_new, the
next chunk_calc dispatch for slot_S:
1. Resets `slot_voxel_cursors[slot_S] = 0` (CPU pre-write).
2. Writes 4096 chunks (the whole slot's chunks region) — overwriting any
   prior content. Every chunk's `.x` is freshly authored.
3. Writes mixed blocks to `blocks[chunk_idx*64 + ...]` — same slot's
   blocks region — overwriting prior content.
4. Writes mixed voxels to `voxels[slot_S*BUDGET + 0..bump]` — same slot's
   voxels region, starting at 0 — overwriting prior content.

No GPU→CPU readback. No free list. No reclaim handshake. No clear pass
needed (chunk_calc itself is the canonical writer). The pre-existing
`PENDING_CLEAR_ON_BIND_SLOTS` clear pass (`noise_dispatch.rs:990-1040`)
becomes REDUNDANT and could be dropped in a follow-up (out of scope for
this dispatch; the design preserves it).

## Decisions & rejected alternatives

### Q1 — `chunks_buffer.x` new encoding

**Chosen: (a) state_bits + (state-dependent low-bit content)**.

- For `UNIFORM_EMPTY` (state=0, bits 30-31 = 0): bits 0-29 carry the
  chunk-level 5-bit AADFs along 6 directions (= 30 bits) — IDENTICAL to
  today's encoding. W3 fills these (W3 disabled on streaming today, so
  they stay 0; design preserves the slot for future enable).
- For `UNIFORM_FULL` (state=1, bit 30 set): bits 0-14 carry
  `first_voxel_type` (15 bits) — IDENTICAL to today's encoding. Bits
  15-29 are unused (formerly part of the cursor pointer; now 0).
- For `CHILD` (state=2, bit 31 set): bits 0-29 are UNUSED. The renderer
  derives the block address spatially from `chunk_idx`. Set to 0 by
  chunk_calc for cleanliness.

**Rejected:**

- **(b) `state_bits | child_block_index_within_chunk`** — encode where
  the descent starts. Rejected: the DDA descent doesn't have a "start
  index" — every block-within-chunk position is potentially visited.
  Useless encoding.
- **(c) `state_bits | dedup_hash_for_local_compression`** — keep a dedup
  signal per slot. Rejected: dedup adds the same cross-block sharing
  pathology the cursor allocator had, just at a smaller scale. The user's
  framing explicitly demands fire-and-forget per slot — no cross-block
  state. The bandwidth cost of losing dedup is bounded (Q3) and well
  within budget.

**Rationale**: (a) preserves the renderer's existing UNIFORM_EMPTY (AADF)
and UNIFORM_FULL (first_voxel_type) decode paths bit-for-bit. The only
change is that for CHILD chunks, the renderer IGNORES bits 0-29 instead of
treating them as a pointer — that's one ULP-precise diff at
`ray_tracing.wgsl:320`. The encoding contract is then "the bits 0-29 mean
different things per state code, and CHILD-state explicitly has them
unused".

### Q2 — Per-slot blocks/voxels budget

**Chosen:**
- Per-slot blocks budget: `4096 chunks × 64 u32 = 262 144 u32 = 1 MiB` —
  **fully deterministic**, no allocator. Total streaming: 512 MiB.
  UNCHANGED from today's allocation; just no longer wasted on cursor-
  pointer indirection.
- Per-slot voxels budget: `VOXEL_BUDGET_PER_SLOT_U32 = 65 536 u32 = 256
  KiB` — **bump-cursor-allocated**, reset per dispatch. Total streaming:
  128 MiB. **8× smaller than today's 1 GiB**.

**Justification against observed density**:

Per the diagnosis line 437-440, observed typical mixed-chunk density is
"~16 mixed chunks per segment × 8 mixed-block voxel allocations per chunk
× 32 u32 each = 4096 u32 = 16 KiB voxels per slot". The chosen 256 KiB
budget is **16× over typical density**.

Pathological density (all 4096 chunks mixed AND all 64 blocks per chunk
mixed) = 4096 × 64 × 32 = 8 MiB / slot worst case. The chosen 256 KiB is
**32× below worst case**. This is the over-budget risk: if some terrain
configuration produces >32× normal density, voxels overflow and the
overflow sentinel kicks in (rendered as uniform-empty for those blocks —
visible artefact but bounded).

**Over-budget handling — chosen: log + drop via sentinel**:

When `atomicAdd(...) + 32 > VOXEL_BUDGET_PER_SLOT_U32` the block's
encoded voxel pointer is set to `0x3FFFFFFFu` (overflow sentinel). The
renderer detects this at `ray_tracing.wgsl:332` via the new guard and
treats the block as uniform-empty for that voxel descent.

CPU-side overflow detection: a periodic readback of
`slot_voxel_cursors[*]` (low-frequency, every N=60 frames) logs a warning
if any slot's high-water-mark approaches the budget. The W1
`block_voxel_count` readback path at `mod.rs:1026` already exists; trivial
to adapt to read the slot cursor array.

**Rejected:**

- **Panic on overflow** — too brittle; the streaming preset's density is
  not bit-pinned, future terrain variants could legitimately exceed any
  fixed budget. A sentinel + warning surfaces the issue without crashing.
- **Dynamic per-slot growth (resize voxels buffer mid-frame)** — wgpu's
  buffer resizing is a heavyweight operation; can't be done in the render
  graph. Pre-allocation with safety margin is simpler.
- **Smaller budget (16 KiB / slot = 8 MiB total)** — too tight; the
  diagnosis's "typical" density may be observation bias from a single
  walkback. 256 KiB / slot leaves headroom for terrain that's 16× denser
  than the diagnosed typical.

### Q3 — Dedup loss handling

**Chosen: drop dedup entirely. No per-slot-local dedup.**

The cursor allocator's `get_voxel_pointer` hash-dedup
(`chunk_calc.wgsl:307-385`) lets multiple blocks (even across chunks)
share a single 32-u32 voxel allocation when their content hashes equal AND
their voxels compare equal. Under R1 we lose this — every mixed block
gets its own 32-u32 voxel allocation in the per-slot bump region.

**Bandwidth cost**:

Per the diagnosis line 462-464: "For terrain with high spatial coherence,
the bandwidth increase is 4-8×". The realistic figure: typical streaming-
preset terrain has ~50-80% dedup-share rate (the diagnosis line 304-308),
so removing dedup multiplies the per-segment voxel-write bandwidth by
~2-5×.

Per-segment voxel-write bandwidth at observed density (8 mixed-blocks per
chunk × 16 mixed-chunks per slot × 32 u32 × 4 bytes = 16 KiB per segment).
Per-frame at 4 segments/frame admission rate: 16 KiB × 4 = **64 KiB/frame**.

Multiplied by the 5× no-dedup factor: **320 KiB/frame voxel writes**.

Compared against a typical desktop GPU memory bandwidth budget (~300-500
GB/s on modern discrete GPUs, with WGPU/Vulkan storage-buffer write
realistic throughput ~10-50 GB/s), this is **NEGLIGIBLE** — well under
0.01% of the available bandwidth.

**Decision: drop dedup entirely. The bandwidth cost is acceptable.**

**Rejected:**

- **Per-slot-local dedup** — would require the hash_map binding to be
  per-slot or a per-slot reset of the global hash_map. Either way it
  reintroduces per-dispatch state with the same fire-and-forget breakage
  pattern. The user's framing forbids this. And per-slot bandwidth is
  small enough that dedup isn't worth the complexity.
- **Hash dedup with a hash_map that's RESET-per-dispatch** — possible but
  requires a clear pass before chunk_calc (zero out the hash_map). Adds
  ~1 MiB of clear writes per dispatch (hash_map_size = 256 slots × 16 B =
  4 KiB — actually tiny; clearable in one workgroup). But it adds
  complexity for marginal gain when bandwidth is already trivial.

### Q4 — Tests migration shape

**Categorisation:**

- **(a) Delete (test the cursor mechanism directly)**: ~1 test in
  `mod.rs:9580+` (W1 oracle) explicitly asserts cursor-byte-equality vs
  the C# reference (`block_voxel_count_init = vec![64, 64]` post-state).
  Migration: REWRITE to assert `slot_voxel_cursors[0]` (single non-
  streaming "slot") matches the expected mixed-block count × 32. Same
  diagnostic intent; different storage variable. Not deletion.

- **(b) Migrate (use cursor fixture but test something else)**: ~5 tests
  — `validate`, `scaled`, `multi-segment`, `tile`, `oasis`. Each has
  `block_voxel_count_init = vec![64u32, 64]` allocation + binding. New
  shape: `slot_voxel_cursors_init = vec![0u32; 1]` allocation + binding-9.
  ~5-10 lines change per test.

- **(c) Unaffected**: every test that doesn't touch
  `block_voxel_count` directly. Streaming-window tests, residency tests,
  composition tests, SSIM checks, gate tests — all untouched (they don't
  bind `block_voxel_count` and don't depend on its semantics).

**Estimated total**: ~6 fixtures × 5-10 lines + 1 W1 oracle test rewrite
(~30 lines) + 6 bind-group descriptor updates (~5 lines each) = **~90-120
lines**.

The diagnosis's ~500-line worst case was conservative — most cursor
complexity is in chunk_calc.wgsl, not test fixtures.

### Q5 — Per-segment `compute_voxel_bounds` / `compute_block_bounds` rehabilitation

The existing bounds-dispatch passes (`chunk_calc.wgsl:511-516`,
`:569-573`) already write at slot-relative addresses:

- `compute_block_bounds` (line 569-573):
  ```
  let chunk_index = params.bounds_chunk_index_offset
      + group_id.x + ... ;  // bounds_chunk_index_offset = slot * 4096
  let block_index = chunk_index * 64u + local_index;  // = slot*4096*64 + ...
  blocks[block_index] = cached_cell[local_index];
  ```
- `compute_voxel_bounds` (line 511-516):
  ```
  let block_base: u32 = params.bounds_chunk_index_offset * 64u;
  let block_index = block_base + group_id.x + ... ;
  let voxel_index = block_index * 64u + local_index;
  let cur_voxel_pair = voxels[voxel_index / 2u];
  ```

**Verdict: these writes are EXACTLY what the renderer needs to read
post-R1.** The diagnosis's Q2 v3-doc-claim ("compute_*_bounds writes to a
slot-relative region the renderer doesn't read") was right about the
ADDRESS SPACE (slot-relative) but wrong about the consequence. Under R1
the renderer DOES read from this region (the new spatial block address =
`chunk_idx * 64 + block_pos` = `(slot*4096 + chunk_in_seg)*64 + block_pos`
= `slot*4096*64 + chunk_in_seg*64 + block_pos` — exactly what
`compute_block_bounds` writes at).

**No refactoring needed for the bounds passes.** They become the
canonical AADF writers (W3 chain re-enables them once the streaming
generation rate is reliable). For Phase 23 this means **the bounds passes
are PRESERVED unchanged — they're already in HEAD doing the right thing,
they were just being SHADOWED by the cursor allocator's pointer redirect**.

The one comment to update: the per-segment dispatch site at
`mod.rs:3420-3438` mentions in its comment block that the bounds passes
write "to that slot's contiguous range" — that comment is now LITERALLY
load-bearing (post-R1 the renderer reads from that range). Add a note to
the comment block that Phase 23 made these passes load-bearing.

The voxel bounds case is slightly more subtle: `compute_voxel_bounds`
reads/writes `voxels[voxel_index / 2u]` where `voxel_index = (slot * 4096
+ chunk_in_seg) * 64 + local_index`. This is a SPATIAL address per chunk
per block per voxel. But the actual voxel storage is per-slot bump-
allocated, NOT spatial. **So `compute_voxel_bounds` as written would read
from the wrong addresses post-R1.**

Three resolution options:

- **(i)** Disable `compute_voxel_bounds` on streaming (W3 is already
  disabled). The voxel-level AADFs are unused; the renderer's ray DDA
  steps one-voxel-per-loop through CHILD blocks. Cost: ~10% perf loss on
  dense terrain. Cleanest.
- **(ii)** Rewrite `compute_voxel_bounds` to walk via the
  block-encoded voxel pointer (read `blocks[chunk_idx*64+block_pos]` to
  get the voxel pointer, then read `voxels[voxel_pointer + local_index]`).
  Cost: bandwidth + complexity.
- **(iii)** Keep `compute_voxel_bounds` writing at spatial addresses; make
  the renderer read from BOTH the spatial voxel address AND the cursor-
  pointer-encoded address, falling back as needed. Cost: address ambiguity;
  rejected on correctness grounds.

**Chosen: (i) — disable `compute_voxel_bounds` on streaming. The voxel-
level AADFs are already not propagated to the renderer post-cursor-
removal; explicit disable on streaming aligns with the W3-streaming-disable
already in HEAD.**

The `compute_block_bounds` pass writes the BLOCK-level AADFs (5-bit
fields in the BLOCK u32) — these ARE used by the renderer's block-descent
branch at `ray_tracing.wgsl:341-346`. Block-level AADFs are read from
`blocks[block_index]` directly — and the spatial block address `chunk_idx
* 64 + block_pos` matches what `compute_block_bounds` writes. **So
`compute_block_bounds` STAYS enabled and load-bearing post-R1.**

### Q6 — Transition strategy

**Chosen: (a) single big-bang change in one impl dispatch.**

The change is invasive (~700 lines in shaders + ~200 lines in Rust) but
internally coherent: the cursor allocator's removal + the slot-relative
encoding + the per-slot bump are one unified design. Staging them would
require:

- An intermediate state with BOTH writes (cursor + slot-relative). The
  cursor's M5 dedup-mis-fire pathology (diagnosis Q4) is driven by writes
  at slot-relative addresses CORRUPTING cursor-allocated reads in the
  SHARED address space — so an intermediate state actually MAKES this
  worse, not better.
- The renderer reading from both encodings, picking the right one.
  Doubles complexity at the hottest code path in the shader.

The big-bang is also short — the unit-test suite (311 tests, ~5s) will
catch any encoding-mismatch in milliseconds. The SSIM gate (~600s) is
the integration test; one full run after the impl tells us R1's verdict.

**Rejected: (b) staged**. Doubles bandwidth temporarily AND makes the
M5 pathology worse during the dual-write phase. The cost of safety is
negative.

### Q7 — `world_change.wgsl` path

The edit shaders (`apply_block_change`, `apply_voxel_change`) write at
CPU-supplied `change_pointer` values. CPU staging:

- For a block edit at chunk position P: `change_pointer = chunk_idx_at(P)
  * 64 + block_pos`. Same shape as the renderer reads at; pure spatial.
- For a voxel edit at block position B in chunk P: `change_pointer =
  voxel_pointer_at(P, B)` where `voxel_pointer_at` reads
  `blocks[chunk_idx_at(P) * 64 + block_pos_at(B)]` and extracts bits 0-29.

For a NEW voxel edit on a previously-UNIFORM block (the block was
UNIFORM_EMPTY/FULL but the edit makes it CHILD), the CPU must:

1. Allocate a fresh voxel slot at the slot's bump cursor. Read
   `slot_voxel_cursors[slot]` (CPU mirror), bump by 32, write back the
   new cursor value. Use the pre-bump value as the voxel base.
2. Stage the apply_voxel_change with `change_pointer = slot * BUDGET +
   pre_bump_value`.
3. Stage an apply_block_change that flips the block's state to CHILD and
   encodes the voxel pointer in bits 0-29.

This is the SAME shape as today — the CPU mirror of `block_voxel_count`
(in `aadf/edit.rs:237-249`) just becomes a per-slot mirror. Minimal diff:
~20-40 lines in `aadf/edit.rs` to switch from one global cursor to a
`Vec<u32>` indexed by slot.

**No new shader passes needed.** The world_change.wgsl shaders are
agnostic to where `change_pointer` came from — they just write to that
address.

## Assumptions made

1. **Observed-density-vs-worst-case sizing.** The 256 KiB / slot voxel
   budget is sized on the diagnosis's "16 mixed chunks × 8 mixed blocks
   per chunk" observation. If the streaming preset's noise function
   produces denser terrain (e.g. mountain biomes vs the diagnosis's
   sample), the overflow sentinel fires for some slots. Mitigation: the
   per-slot high-water-mark readback (logged every N frames) surfaces
   the issue; we can bump the budget without changing any shader code.

2. **GPU memory headroom assumption.** 640 MiB total for blocks +
   voxels is comfortable on every desktop GPU we target (Vulkan
   `max_storage_buffer_binding_size` ≥ 1 GiB on every supported
   driver). The Q4-instrumentation at `prepare.rs:435-461` will catch
   any limit violation at boot; no risk in practice.

3. **Dedup-bandwidth ceiling.** The 5× no-dedup multiplier is
   conservative — terrain with low spatial coherence (e.g. very high-
   frequency noise) sees only ~1.5× because dedup wasn't sharing much
   anyway. Pessimistic ceiling (10×) is still <1 MiB/frame voxel writes —
   well within GPU bandwidth budget.

4. **The renderer's read path post-R1.** Three load-bearing assumptions:
   - The new spatial block-address path
     (`blocks[chunk_idx * 64 + flatten_block_pos]`) reads from EXACTLY
     the same address that `chunk_calc.calc_block_from_raw_data` writes
     to post-R1. Verified: chunk_calc writes `blocks[chunk_idx*64 +
     local_index]` (one block per workgroup thread), renderer reads
     `blocks[chunk_idx*64 + flatten_index(block_pos_in_chunk, 4, 16)]` —
     identical address.
   - The voxel-pointer in `blocks[...]` bits 0-29 is preserved by both
     `chunk_calc` (writes it via `get_voxel_pointer` return value) and
     `compute_block_bounds` (only modifies bits 30-31's AADFs, leaves
     0-29 alone — verified at `chunk_calc.wgsl:589-595`). The voxel
     pointer survives the bounds pass.
   - The overflow-sentinel `0x3FFFFFFFu` does not collide with a legitimate
     voxel pointer. Max legitimate value = `512 * 65 536 - 32 = 33 554 400`
     ≈ 2^25. Sentinel `0x3FFFFFFFu = 2^30 - 1` is well above any
     legitimate value. No collision risk.

5. **`slot_voxel_cursors[slot]` reset before dispatch is race-free.** The
   CPU's `render_queue.write_buffer(&slot_voxel_cursors, slot * 4, 0u)`
   call must HAPPEN-BEFORE the chunk_calc dispatch that reads/bumps
   the cursor. wgpu's command-queue ordering guarantees this: writes
   queued before a dispatch are visible to that dispatch. The per-
   segment encoder pattern at `mod.rs:3362-3439` builds the encoder
   AFTER the cursor reset (which is a queue write, not an encoder
   command), so the ordering is automatic.

6. **The `compute_block_bounds` pass is correct under R1.** It reads
   `blocks[block_index]` where `block_index = chunk_index * 64 +
   local_index`. The chunk_index is `bounds_chunk_index_offset + group_id.*`
   = `slot * 4096 + chunk_in_seg`. So `block_index = (slot*4096 +
   chunk_in_seg) * 64 + local_index` = `chunk_idx * 64 + local_index` —
   exactly the spatial address the renderer reads. The pass writes the
   AADF bits (30-bit positions 0-29 — wait, AADFs occupy bits 0-11 for
   blocks; state bits at 30-31; voxel-pointer at bits 0-29 BEFORE the
   bounds pass overwrites). Need to verify the bounds pass doesn't clobber
   the voxel pointer.

   **Recheck**: looking at `chunk_calc.wgsl:585-595`:
   ```
   cached_cell[local_index] = cur_block;  // initial: full block value
   let updated = compute_bounds_4(...);   // adds bits 0-11 (AADFs)
   cached_cell[local_index] = updated;
   if (state != 0u) {
       cached_cell[local_index] = orig_block;  // preserve full/mixed
   }
   blocks[block_index] = cached_cell[local_index];
   ```
   The `state != 0u` branch (state = 1 UNIFORM_FULL or 2 CHILD) preserves
   the original block value — INCLUDING the voxel pointer in bits 0-29
   for CHILD blocks. Only UNIFORM_EMPTY (state == 0) blocks have their
   AADF bits 0-11 incremented; for those, bits 0-29 had `first_voxel_type
   == 0` and no voxel pointer (UNIFORM_EMPTY blocks have no voxel storage).
   So the bounds pass DOES preserve the voxel pointer for CHILD blocks.
   ✓ No clobber risk.

7. **Non-streaming preset compatibility.** The slot-relative scheme with
   `slot=0` for non-streaming works because non-streaming `chunk_index =
   chunk_pos.x + chunk_pos.y * sx + chunk_pos.z * sx * sy` doesn't share
   address space with any other "slot"; bumps to `slot_voxel_cursors[0]`
   are bounded by the single-element budget. The W1 oracle / validate /
   scaled / multi-segment / tile / oasis tests run with `slot=0`. The
   `streaming_chunk_index_cc` helper at `chunk_calc.wgsl:142-168`
   already short-circuits to flat-coord on `arrayLength(
   &window_indirection) <= 1u`; the matching short-circuit for
   `slot_voxel_cursors` is the same `arrayLength(...) == 1u` branch.

8. **No `cargo run --bin bevy-naadf` smoke for verification.** Per
   `CLAUDE.md` binding constraint, the impl agent uses ONLY:
   - `cargo build --workspace`
   - `cargo test --workspace --lib` (with the new slot-cursor tests)
   - `cargo run --release --bin e2e_render -- --gate farlands-walkback`
     (the SSIM probe-gate, ≥6/7 hard-required PASS three runs).

## Verification plan

### Phase A — Compile + unit-tests gate

```
$ timeout 600 cargo build --workspace
$ timeout 600 cargo test --workspace --lib
```

Both must pass. The unit-test suite grew from 304 → 311 across phases 10-12;
under R1 expect ~315 (4-5 new tests pinning the slot-relative addressing
invariants):

- **`slot_voxel_cursor_resets_on_dispatch`** — bind a slot, write a
  non-zero cursor value, dispatch chunk_calc with a single mixed block,
  verify the cursor is `32` (one allocation) not `non_zero + 32`.
- **`block_address_is_spatial_per_chunk`** — author 4 different chunks
  with distinct mixed-block content, verify the block-buffer reads at
  `chunk_idx * 64 + block_pos` match the per-chunk content (proves the
  spatial-address assumption end-to-end).
- **`voxel_overflow_sentinel_is_returned`** — set the per-slot voxel
  budget to a small value (e.g. 64 u32 in a test), author enough mixed
  blocks to overflow, verify the post-overflow block's encoded voxel
  pointer == `0x3FFFFFFFu`.
- **`renderer_treats_overflow_sentinel_as_uniform_empty`** — author a
  block with voxel pointer == 0x3FFFFFFFu, fire a ray, verify the ray
  steps past the block without crashing or reading garbage. (May need a
  shader-side unit test or a small wgpu compute test; alternative is a
  CPU oracle that mimics the renderer's branch.)
- **`compute_block_bounds_preserves_voxel_pointer`** — author a CHILD
  block with known voxel_pointer in bits 0-29, run compute_block_bounds,
  verify bits 0-29 unchanged (only bits 0-11 AADFs touched for empty
  blocks; CHILD blocks pass through entirely).

### Phase B — SSIM probe-gate (R1 success criterion)

```
$ timeout 600 cargo run --release --bin e2e_render -- --gate farlands-walkback
```

Pre-R1 baseline (from `21-brute-force-summary.md`, three consecutive
deterministic runs): **5/7 hard-required PASS** (R1, R2, R5, R6, R8;
FAIL: R3 at ~0.14, R4 OOS).

R1 success criterion: **≥6/7 hard-required PASS three consecutive runs**.
The expected lifts:

- **R3 walkback dist-5000000** moves from 0.14 → ≥0.90 because cursor
  exhaustion is structurally impossible under R1 (no global cursor; per-
  slot cursors reset every dispatch). Three R3 PASS runs is the central
  proof of R1.

- **R5/R6/R8 cold-start determinism** should STAY at PASS (they pass
  pre-R1 because their captures are both post-walkback steady-state; R1
  makes the steady-state stricter, not looser).

- **R1, R2 walkback dist-50000 / 500000** stay at PASS (R1 doesn't
  change behaviour below cursor-exhaustion threshold; they were already
  passing).

- **R4 walkback dist-50000000** is OOS per brief (FNL precision wall
  layered on top). May or may not lift; not required.

If three runs all show R3 ≥ 0.90: R1 lifted the architectural failure.
**Sign off.**

If R3 lifts on 2/3 runs but fails on 1/3 (a flake): re-run 5 more times
to confirm convergence; consider 4/5 PASS as acceptance.

If R3 doesn't lift at all: the cursor wasn't the load-bearing failure
(unlikely given the diagnosis's strong evidence, but possible). Re-
diagnose — instrument `slot_voxel_cursors[*]` readback at R3 sample point.

If R3 lifts but other rows regress: a hidden coupling between the new
encoding and the renderer's other ray paths. Bisect.

### Phase C — Visual sanity (user-driven, post-impl)

The user runs `cargo run --release --bin bevy-naadf -- --grid-preset
procedural-streaming` and walks far + back to confirm visually. **Not
the agent's verification step** (per CLAUDE.md binding).

## Risk & escalation

### Risk: LOW-to-MEDIUM. Sign off cleanly with one ULP-thin call-out.

**The ULP-thin item**: the spatial block-address derivation in
`ray_tracing.wgsl` requires `chunk_idx` to be available at the
`block_index = chunk_idx * 64 + ...` site. Today the shader calls
`streaming_chunk_load(chunk_pos)` which returns just `vec2<u32>` without
the index. The minimal-diff fix is to expose a paired helper
`streaming_chunk_index_and_load(chunk_pos)` that returns BOTH the index
and the value. The renderer then has both in hand. This is mechanical,
but the entire R1 architecture stands on this paired-helper change being
correct — if the helper accidentally returns a stale `chunk_idx`
(e.g. shadowed by a local-variable name collision), the renderer reads
from the wrong block address and the entire frame is garbage.

**Mitigation**: the new spatial address is tested by the
`block_address_is_spatial_per_chunk` unit test (Phase A); a regression
manifests as immediate SSIM = 0 on every check, not a subtle artefact.

### Risk: LOW. Per-slot cursor reset is queue-ordered, not encoder-ordered.

The CPU writes `slot_voxel_cursors[slot] = 0` via
`render_queue.write_buffer` BEFORE building the per-segment encoder.
wgpu's queue is serial — writes complete before subsequent dispatches.
But: if the producer node is multi-threaded (it isn't today, but future
Bevy versions might parallelize), two threads could write the cursor for
two slots and dispatch concurrently. The current design isn't a
concurrency issue today; flag for future hardening.

### Risk: LOW. CPU mirror of `slot_voxel_cursors` for the edit path.

The edit-staging path in `aadf/edit.rs` maintains a CPU mirror of the
voxel cursor; under R1 this becomes a `Vec<u32>` per slot. Eviction must
reset the mirror — coupled with the slot eviction path. The existing
`PENDING_CLEAR_ON_BIND_SLOTS` machinery already tracks slot rebinds;
extending it to reset the CPU cursor mirror is mechanical (one line in
`residency.rs`'s on-evict callback).

### Risk: NONE for the v1 generation tag, v2 admissions queue, palette,
SSIM gate, pre-warm. These are entirely separate concerns — R1 doesn't
touch any of them. The brief explicitly out-of-scopes them; the design
preserves them by NOT modifying their files.

### Verdict: sign off cleanly.

The cursor allocator's removal is the right architectural fix for R3.
The per-slot bump-cursor preserves the "fire-and-forget per slot" property
the user demanded. The blast radius is bounded (~700 lines shaders +
~200 lines Rust + ~90 lines tests = ~1000 lines). No post-impl reviewer
needed beyond the standard impl agent's self-review. If anything in the
impl breaks the unit-test suite, the agent stops and re-diagnoses.

---

## Files written

- `docs/orchestrate/farlands-precision/23-architecture-cursor-removal.md`
  (this file) — full design + decisions + assumptions + verification plan +
  risk verdict.

No source files modified by this dispatch (architect dispatch is design-
only per the delegate-architect contract).
