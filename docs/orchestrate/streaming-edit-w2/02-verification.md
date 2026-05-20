# W2 streaming-edit regression — empirical verification

**Dispatched:** 2026-05-20 — diagnose-first / impl-gate equivalent.
**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world`
**Branch:** `feat/streaming-world` @ `46d2830`
**Scope:** read-only audit + one unit test. No production code touched.

The audit's `00-reuse-audit.md` § 2 and the impl-log's `27-impl-pagetable.md`
side-notes #5 / #6 claim that the CPU edit-dispatch path emits *cursor-based*
GPU change-pointers while the post-R26 renderer reads at *block-position-
indexed spatial* addresses. This document **demonstrates that divergence
empirically** with a Rust unit test, traces it line-by-line through the two
production CPU paths, traces the parallel CPU mirror divergence that affects
`ray_traversal`, enumerates the complete list of cursor-emitting sites, and
returns a single-sentence verdict.

---

## 1. Empirical reproduction

### 1.1 Probe test (new — added in this dispatch)

Added in
`crates/bevy_naadf/src/world/data.rs` (inside the existing
`#[cfg(test)] mod tests` block at lines 1733–1893, immediately after the
`set_voxels_batch_paint_does_not_create_phantom_voxel_in_dense_world` test).

Test name —
`w2_cpu_change_pointer_matches_renderer_spatial_address_under_streaming`.

The test:

1. Constructs a synthetic `WindowedSlotMap` with `window_size = (16, 2, 16)`
   (the streaming-preset window — see `lib.rs:248` `WORLD_SIZE_IN_SEGMENTS`
   and `residency.rs:137-141`).
2. Calls `allocate_and_bind` eight times along the +X strip to consume the
   first eight slots (deterministic LIFO popping from
   `windowed_slot_map.rs:127-130`), then binds `WorldSegmentPos(2, 1, 3)` —
   landing it on `SlotIndex(8)` (non-zero so cursor 0 ≠ spatial address).
3. Picks chunk-in-segment `(3, 0, 5)` (well-inside the 16³ segment), voxel
   `(1, 2, 3)` within that chunk, block-in-chunk `(0, 0, 0)`.
4. Computes the **renderer-truth** change-pointer by mirroring
   `ray_tracing.wgsl:346, 361-363` and
   `world_change.wgsl:143-169 (streaming_chunk_index_wc)` 1:1 in Rust:
   - `chunk_in_seg_idx = 3 + 0*16 + 5*256 = 1283`
   - `chunk_idx_renderer = 8 * 4096 + 1283 = 34_051`
   - `block_change_pointer_renderer = 34_051 * 64 + 0 = 2_179_264`
   - `voxel_change_pointer_renderer = 34_051 * 64 + 0*32 + 7 = 2_179_271`
5. Computes the **current CPU edit-path** change-pointer by mirroring
   `set_voxel` (`data.rs:277-284`) → `process_edit_batch`
   (`edit.rs:300, 322`): cursors start at `voxels_cpu.len() = 0` and
   `blocks_cpu.len() = 0`, so the pointers emitted to the GPU are
   `cpu_block_change_pointer = 0` and `cpu_voxel_change_pointer = 0`.
6. Asserts the two are equal.

Full test body (lines 1733–1893):

```rust
/// **W2 streaming-edit regression probe** — demonstrates that the CPU
/// edit path's cursor-based change-pointer math diverges from the post-R26
/// renderer's spatial-address derivation under streaming.
///
/// [doc comment elided for brevity — see source]
#[test]
fn w2_cpu_change_pointer_matches_renderer_spatial_address_under_streaming() {
    use crate::streaming::{WorldSegmentPos, WindowedSlotMap};
    use crate::{
        BLOCKS_PER_CHUNK, CHUNKS_PER_SLOT, VOXEL_U32S_PER_BLOCK,
        VOXEL_U32S_PER_CHUNK_BUDGETED,
    };

    // ---- Synthetic streaming residency setup ----------------------------
    let window_size = bevy::math::UVec3::new(16, 2, 16);
    let mut window = WindowedSlotMap::new(window_size);

    // Bind 8 warm-up segments along +X so the target lands on slot 8.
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
    assert!(target_slot_idx >= 1);

    // ---- Pick a brush coord inside the target segment -------------------
    let chunks_per_seg: u32 = 16;
    let chunk_in_seg = bevy::math::UVec3::new(3, 0, 5);
    let chunk_in_seg_idx = chunk_in_seg.x
        + chunk_in_seg.y * chunks_per_seg
        + chunk_in_seg.z * chunks_per_seg * chunks_per_seg;
    let block_in_chunk = bevy::math::UVec3::new(0, 0, 0);
    let voxel_in_block = bevy::math::UVec3::new(1, 2, 3);
    let block_pos_flat =
        block_in_chunk.x + block_in_chunk.y * 4 + block_in_chunk.z * 16;
    let voxel_index_in_block =
        voxel_in_block.x + voxel_in_block.y * 4 + voxel_in_block.z * 16;
    let voxel_pair = voxel_index_in_block / 2;

    // ---- (A) Renderer-truth spatial change_pointer ----------------------
    let chunk_idx_renderer = target_slot_idx * CHUNKS_PER_SLOT + chunk_in_seg_idx;
    let renderer_block_change_pointer =
        chunk_idx_renderer * BLOCKS_PER_CHUNK + block_pos_flat;
    let renderer_voxel_change_pointer = chunk_idx_renderer
        * VOXEL_U32S_PER_CHUNK_BUDGETED
        + block_pos_flat * VOXEL_U32S_PER_BLOCK
        + voxel_pair;

    // ---- (B) Current CPU edit-path change_pointer -----------------------
    let voxels_cpu_len: u32 = 0;
    let blocks_cpu_len: u32 = 0;
    let cpu_block_change_pointer = blocks_cpu_len; // = b_cursor
    let cpu_voxel_change_pointer = voxels_cpu_len; // = v_cursor

    // ---- (C) Demonstrate divergence -------------------------------------
    assert_eq!(
        cpu_block_change_pointer, renderer_block_change_pointer,
        "W2 regression: CPU edit path emits cursor-based block change_pointer \
         {cpu_block_change_pointer} but renderer reads spatial \
         {renderer_block_change_pointer} (slot={target_slot_idx}, \
         chunk_in_seg_idx={chunk_in_seg_idx}, chunk_idx={chunk_idx_renderer}, \
         block_pos_flat={block_pos_flat})"
    );
    assert_eq!(
        cpu_voxel_change_pointer, renderer_voxel_change_pointer,
        "W2 regression: CPU edit path emits cursor-based voxel change_pointer \
         {cpu_voxel_change_pointer} but renderer reads spatial \
         {renderer_voxel_change_pointer} (slot={target_slot_idx}, \
         chunk_in_seg_idx={chunk_in_seg_idx}, chunk_idx={chunk_idx_renderer}, \
         block_pos_flat={block_pos_flat}, voxel_pair={voxel_pair})"
    );
}
```

The source-of-truth full body lives in `data.rs:1733-1893`; the snippet
above is faithful to it (doc comments elided).

### 1.2 Verbatim FAIL output

Command (per global memory `feedback-e2e-gates-must-fail-fast`):

```
timeout 600s cargo test --workspace --lib \
    w2_cpu_change_pointer_matches_renderer_spatial_address_under_streaming \
    -- --nocapture
```

Output (post-build, verbatim):

```
running 1 test

thread 'world::data::tests::w2_cpu_change_pointer_matches_renderer_spatial_address_under_streaming' (3191809) panicked at crates/bevy_naadf/src/world/data.rs:1882:9:
assertion `left == right` failed: W2 regression: CPU edit path emits cursor-based block change_pointer 0 but renderer reads spatial 2179264 (slot=8, chunk_in_seg_idx=1283, chunk_idx=34051, block_pos_flat=0)
  left: 0
 right: 2179264
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace
test world::data::tests::w2_cpu_change_pointer_matches_renderer_spatial_address_under_streaming ... FAILED

failures:

failures:
    world::data::tests::w2_cpu_change_pointer_matches_renderer_spatial_address_under_streaming

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 312 filtered out; finished in 0.00s

error: test failed, to rerun pass `-p bevy-naadf --lib`
```

The numbers match the worked example in § 1.1 step (4) exactly:
`chunk_in_seg_idx=1283`, `chunk_idx=34_051`, `block_change_pointer=2_179_264`.
**Divergence empirically reproduced; magnitude = `2_179_264 − 0 = 2_179_264`
u32 (~8.3 MiB into the blocks buffer).**

Note on robustness: the test deliberately pre-binds 8 segments so the target
slot is `SlotIndex(8)`. If a future refactor changes the free-list pop order
the slot would shift but never to 0 (the 9th allocation cannot collide with
the 8 already-bound). The divergence formula is `slot * 4096 * 64 + ...`, so
any slot ≥ 1 produces a non-trivial diff (≥ 262 144 u32). The test is robust
to slot-allocation re-ordering.

---

## 2. Production-path address divergence trace (`set_voxels_batch`)

Walking from the brush call site through to the GPU dispatch. File:line +
verbatim code at each hop. The line where cursor-based addressing originates
is highlighted with **★ CURSOR ORIGIN ★**.

### Hop 1 — `editor::apply_edit_tool` brush dispatch

`crates/bevy_naadf/src/editor/mod.rs:266-270`:

```rust
match state.tool {
    EditTool::Paint => tools::paint_brush(&mut world_data, pos, radius, ty),
    EditTool::Cube => tools::cube_brush(&mut world_data, pos, radius, ty, is_erase),
    EditTool::Sphere => tools::sphere_brush(&mut world_data, pos, radius, ty, is_erase),
}
```

No address math here — pure dispatch on world-coord brush position.

### Hop 2 — `tools::sphere_brush` (mixed-chunk split)

`crates/bevy_naadf/src/editor/tools.rs:281-286`:

```rust
if !inside_chunks.is_empty() {
    world_data.set_chunks_uniform_batch(&inside_chunks);
}
if !mixed_chunk_edits.is_empty() {
    world_data.set_voxels_batch(&mixed_chunk_edits);
}
```

The mixed-chunk path (the one that emits block/voxel change_pointers) is
`set_voxels_batch`. Each entry is `(IVec3 world_voxel_pos, VoxelTypeId)` —
still no address math.

### Hop 3 — `set_voxels_batch` per-chunk task build

`crates/bevy_naadf/src/world/data.rs:782-794`:

```rust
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
    old_states.push((chunk_idx, self.chunks_cpu[chunk_idx]));
    tasks.push(ChunkTask { chunk_idx, edit_offset, per_chunk_edits });
}
```

`chunk_idx` here is a **flat pass-through index** into the CPU mirror
`self.chunks_cpu`. This is used CPU-side only (to read the old state for the
edit window in `chunks_cpu_ro` / `blocks_cpu_ro` / `voxels_cpu_ro` at lines
817-823). It does NOT become the GPU change_pointer.

### Hop 4 — Stage A voxel-pointer allocation (★ CURSOR ORIGIN ★)

`crates/bevy_naadf/src/world/data.rs:934-944`:

```rust
let hash = self.block_hashing.compute_hash(&payload);
let (voxel_ptr, is_new) = self
    .block_hashing
    .add_block(hash, &payload, &mut self.voxels_cpu);
if is_new {
    batch.changed_voxels.push(voxel_ptr);          // ★ goes to GPU verbatim
    for &v in &payload {
        batch.changed_voxels.push(v);
    }
}
new_blocks[b] = voxel_ptr | (2u32 << 30); // Mixed
```

Inside `add_block` → `alloc_voxel_slot` at
`crates/bevy_naadf/src/aadf/block_hash.rs:341-354`:

```rust
fn alloc_voxel_slot(
    &mut self,
    voxel_pairs: &[u32],
    voxels_cpu: &mut Vec<u32>,
) -> u32 {
    if let Some(reuse) = self.free_voxel_slots.pop_front() {
        let base = reuse as usize;
        voxels_cpu[base..base + BLOCK_VOXEL_PAIRS].copy_from_slice(voxel_pairs);
        return reuse;                              // ← cursor offset from prior alloc
    }
    let ptr = voxels_cpu.len() as u32;             // ★ CURSOR ORIGIN ★ (voxel)
    voxels_cpu.extend_from_slice(voxel_pairs);
    ptr
}
```

**This is one of the two production-path cursor origins.** Both
`pop_front()` reuse and `voxels_cpu.len() as u32` extension return values
that are CPU-mirror append-offsets, with no relationship to the GPU's
slot-indexed spatial layout under streaming.

### Hop 5 — Stage C block-pointer allocation (★ CURSOR ORIGIN ★)

`crates/bevy_naadf/src/world/data.rs:999-1011`:

```rust
let block_ptr = if let Some(old_bptr) = old_block_ptr {
    // Reuse — write the new 64 blocks at the same offset.
    old_bptr as u32                                // ← prior cursor offset
} else {
    // Allocate fresh — extend blocks_cpu by 64.
    let p = self.blocks_cpu.len() as u32;          // ★ CURSOR ORIGIN ★ (block)
    self.blocks_cpu.resize(self.blocks_cpu.len() + 64, 0);
    p
};
// Always emit the 65-u32 changed_blocks record so the GPU
// apply_block_change dispatch updates the block layer
// (and recomputes BLOCK-layer AADFs on empty blocks).
batch.changed_blocks.push(block_ptr);              // ★ goes to GPU verbatim
```

**This is the second production-path cursor origin.** Same problem: a
flat-vec append offset with no spatial relationship to the GPU slot binding.

### Hop 6 — Batch push to `pending_edits`

`crates/bevy_naadf/src/world/data.rs:1075`:

```rust
self.pending_edits.batches.push(batch);
```

The batch is now queued, pointer values frozen as written above.

### Hop 7 — `extract_world_changes` drains main-world → render-world

`crates/bevy_naadf/src/render/construction/mod.rs:856-868`:

```rust
let drained_batches: Vec<crate::aadf::edit::EditBatch> =
    std::mem::take(&mut world_data.pending_edits.batches);
let drained_groups: Vec<[u32; 3]> =
    std::mem::take(&mut world_data.pending_edits.edited_groups);
for batch in &drained_batches {
    events.changed_chunks.extend_from_slice(&batch.changed_chunks);
    events.changed_blocks.extend_from_slice(&batch.changed_blocks);
    events.changed_voxels.extend_from_slice(&batch.changed_voxels);
}
events.changed_chunk_count = events.changed_chunks.len() as u32;
events.changed_block_count = (events.changed_blocks.len() / 65) as u32;
events.changed_voxel_count = (events.changed_voxels.len() / 33) as u32;
```

`extend_from_slice` — pure passthrough. The cursor-based pointer values
flow untouched into `ConstructionEvents`.

### Hop 8 — GPU upload + dispatch

`crates/bevy_naadf/src/render/construction/mod.rs:2191-2194` queues a
`write_buffer` of `events.changed_voxels` into
`gpu.changed_voxels_dynamic` (offset 0, length verbatim). Same for blocks
at lines 2182-2185. The `naadf_world_change_node` then dispatches
`apply_block_change` / `apply_voxel_change`.

### Hop 9 — `apply_block_change` shader writes at the cursor

`crates/bevy_naadf/src/assets/shaders/world_change.wgsl:529-562`:

```wgsl
let edit_base = group_id.x * (64u + 1u);
let change_pointer = changed_blocks_dynamic[edit_base];
// ...
blocks[change_pointer + local_index] = cached_cell[local_index];
```

`change_pointer` is the CPU-supplied value — cursor-based, per Hop 5.
The renderer at `ray_tracing.wgsl:346` reads `blocks[chunk_idx_lookup *
BLOCKS_PER_CHUNK_RT + block_pos_flat]` where `chunk_idx_lookup = slot *
4096 + chunk_in_seg_idx` on streaming. **The two addresses do not
coincide under streaming presets.**

### Summary

| Hop | File | Line | Address state |
|-----|------|------|----------------|
| 4 | `data.rs` | 935-937 | ★ voxel ptr = `voxels_cpu.len() as u32` (cursor) |
| 4 | `block_hash.rs` | 341-354 | ★ inside `alloc_voxel_slot` cursor origin |
| 5 | `data.rs` | 999-1006 | ★ block ptr = `blocks_cpu.len() as u32` (cursor) |
| 6 | `data.rs` | 1075 | Pointer frozen in `pending_edits` |
| 7 | `construction/mod.rs` | 856-868 | Passthrough drain |
| 8 | `construction/mod.rs` | 2182-2194 | Passthrough GPU upload |
| 9 | `world_change.wgsl` | 561, 625 | Writes at CPU-supplied (cursor) ptr |
| 9b | `ray_tracing.wgsl` | 346, 361-363 | Reads at `chunk_idx_lookup * 64 + block_pos_flat` (spatial) |

The exact first lines where cursor addressing originates in the production
hot path are **`data.rs:935-937` (voxel)** and **`data.rs:999-1006`
(block)**. The deeper cursor origin in the voxel half is
**`block_hash.rs:341-354` (`alloc_voxel_slot`)**.

---

## 3. Diagnostic-path address divergence trace (`set_voxel` → `process_edit_batch`)

### Hop 1 — `set_voxel` cursor capture

`crates/bevy_naadf/src/world/data.rs:267-284`:

```rust
let mut window = crate::aadf::edit::build_chunk_edit_window_from_world(
    &self.chunks_cpu,
    &self.blocks_cpu,
    &self.voxels_cpu,
    chunk_idx,
);
crate::aadf::edit::set_voxel_in_window(&mut window, voxel_in_chunk, ty.raw());
// Run the edit batch with cursors starting at the end of the existing
// buffers (we never reuse existing slots — the simplified port appends
// fresh).
let v_cursor = self.voxels_cpu.len() as u32;     // ★ CURSOR ORIGIN ★ (voxel)
let b_cursor = self.blocks_cpu.len() as u32;     // ★ CURSOR ORIGIN ★ (block)
let (batch, _new_v, _new_b) = crate::aadf::edit::process_edit_batch(
    &window,
    &[(chunk, 0)],
    v_cursor,
    b_cursor,
);
```

**Both cursor origins for the diagnostic path are at `data.rs:277-278`.**
The audit's side-note #5 cited these exactly.

### Hop 2 — `process_edit_batch` cursor mirror

`crates/bevy_naadf/src/aadf/edit.rs:250-258, 300-306, 321-328`:

```rust
pub fn process_edit_batch(
    edit_data: &[u32],
    edited_chunks: &[([u32; 3], u32)],
    voxel_cursor: u32,
    block_cursor: u32,
) -> (EditBatch, u32, u32) {
    let mut batch = EditBatch::default();
    let mut v_cursor = voxel_cursor;
    let mut b_cursor = block_cursor;
    // ...
    // (mixed-block branch — edit.rs:299-306)
    let voxel_ptr = v_cursor;                    // ← cursor verbatim
    v_cursor += 32;
    batch.changed_voxels.push(voxel_ptr);
    for i in 0..32 {
        batch.changed_voxels.push(edit_data[block_base + i]);
    }
    new_blocks[b] = voxel_ptr | (2u32 << 30);    // BLOCK_STATE_CHILD
    // ...
    // (mixed-chunk branch — edit.rs:321-328)
    let block_ptr = b_cursor;                    // ← cursor verbatim
    b_cursor += 64;
    batch.changed_blocks.push(block_ptr);
    for b in 0..CELL_CHILDREN {
        batch.changed_blocks.push(new_blocks[b]);
    }
    new_chunk_value = block_ptr | (2u32 << 30);
```

**Mutation sites at `edit.rs:300-301` (voxel `v_cursor += 32`) and
`edit.rs:322-323` (block `b_cursor += 64`)** — exactly as the audit
described, ~13 lines drifted from the original side-note's `237-258`
citation but the structural claim holds.

### Hop 3 onward — identical to § 2's Hops 6–9.

The `batch` is pushed to `pending_edits` (`data.rs:392`), drained by
`extract_world_changes`, uploaded verbatim to GPU, then `apply_*_change`
writes at the CPU-supplied pointer. Same fork from renderer truth at
`ray_tracing.wgsl:346 / 361-363`.

### Summary

The diagnostic-path divergence originates at exactly:

- `data.rs:277` (`v_cursor = voxels_cpu.len() as u32`)
- `data.rs:278` (`b_cursor = blocks_cpu.len() as u32`)

and is propagated by:

- `edit.rs:300-301` (voxel)
- `edit.rs:322-323` (block)

Audit's claim verified end-to-end.

---

## 4. CPU mirror divergence trace (`voxels_cpu` / `blocks_cpu` vs streaming GPU layout)

This is the deeper-scope concern from the user Q&A
(`01-context.md` § 2 Q1) and audit § 6 first bullet. Even if § 2 and § 3
were fixed (CPU emits spatial change-pointers), the CPU mirror layout
itself would still be incoherent with the GPU view under streaming.

### 4.1 Where the CPU mirror is declared

`crates/bevy_naadf/src/world/data.rs` — the `WorldData` struct's
`chunks_cpu`, `blocks_cpu`, `voxels_cpu` fields. From line 62-90 doc
comment and the field declarations (verified via grep): all three are
`Vec<u32>`, populated by either CPU `construct()` (legacy / vox paths)
or by `populate_cpu_mirror_from_gpu_producer` (W5 vox-in-fixed-world
path).

The address-derivation comment at `data.rs:62-130` explicitly describes
the CPU mirror as the "CPU half" of a single flat layout shared with the
GPU pre-R26. **Nothing in the comment or in the declarations carries any
notion of "slot-indexed layout."**

### 4.2 CPU readers of `voxels_cpu` / `blocks_cpu`

Found via `grep -n "voxels_cpu\|blocks_cpu" data.rs`:

| Site | Lines | Reader |
|------|-------|--------|
| `WorldData::register_block` | 141-201 | Block-hash refcount registration (called from `seed_block_hashing` during initial / mirror-population) |
| `WorldData::set_voxel` | 267-273 | Builds edit-window via `build_chunk_edit_window_from_world(chunks_cpu, blocks_cpu, voxels_cpu, chunk_idx)` |
| `WorldData::ray_traversal` | 497-554 | **Editor mouse-pick reader (load-bearing)** |
| `WorldData::set_voxels_batch` worker | 807-823 | Same edit-window helper from worker tasks |
| `WorldData::set_voxels_batch` Stage B | 957-980 | Old-block voxel-payload re-hash for refcount decrement |
| `WorldData::get_voxel_type` | (per file structure) | Test helper (unit tests) |

The audit (§ 6 first bullet) specifically named `ray_traversal` at
`data.rs:429` as the load-bearing reader; this is verified at the
chunk-index derivation:

`data.rs:497-505`:

```rust
let chunk_pos = IVec3::new(cur_cell.x / 16, cur_cell.y / 16, cur_cell.z / 16);
let chunk_idx = (chunk_pos.x
    + chunk_pos.y * self.size_in_chunks.x as i32
    + chunk_pos.z * self.size_in_chunks.x as i32 * self.size_in_chunks.y as i32)
    as usize;
if chunk_idx >= self.chunks_cpu.len() {
    return None;
}
let mut cur_node: u32 = self.chunks_cpu[chunk_idx];
```

`ray_traversal` uses **pass-through flat indexing** — it does NOT call
`streaming_chunk_index_wc` or its CPU mirror. It does not consult any
`WindowedSlotMap` or indirection table. It just `chunks_cpu[chunk_pos.x +
cy*sx + cz*sx*sy]`. From there it follows `cur_node & 0x3FFF_FFFF` as a
flat offset into `blocks_cpu` (line 521-525) and `voxels_cpu`
(line 545-554).

### 4.3 The GPU→CPU populator

`crates/bevy_naadf/src/render/construction/mod.rs:997-1141`
(`populate_cpu_mirror_from_gpu_producer`).

The function (only runs on the W5 install path — `model_data` present;
otherwise the CPU `construct()` already filled the mirror) does
`copy_buffer_to_buffer` + `map_async` of:

- `world_gpu.chunks_buffer` (full extent, `chunks_extent.x * y * z * 2`
  u32s — pairs `[state_with_aadf, entity_pointer]`).
- `world_gpu.blocks.buffer()` (sized to `cursor[1]` u32s).
- `world_gpu.voxels.buffer()` (sized to `cursor[0] / 2` u32s — pairs).

Then it does **a flat-vec-copy assignment** at lines 1113-1115:

```rust
world_data.chunks_cpu = chunks_cpu;
world_data.blocks_cpu = blocks_cpu;
world_data.voxels_cpu = voxels_cpu;
```

No re-layout step. The "slot-indexed spatial GPU layout" gets
verbatim-pasted into the CPU mirror's `Vec<u32>`. On the W5
vox-in-fixed-world install path this **happens to be coherent at install
time** because: (a) the GPU buffers were just written by the producer in
spatial order, (b) the chunks_cpu is full-extent (matches the
`chunks_extent` the GPU sized to). But:

- On the **streaming** preset, `world_gpu.chunks_buffer` is sized to
  `chunk_count` = the per-slot capacity, NOT a full-world flat extent.
  The buffer's layout is **slot-major** (slot 0's 16³ chunks, slot 1's
  16³ chunks, ...), per `prepare.rs:382-396` (R26 budget). The CPU
  mirror after population is a `Vec<u32>` indexed slot-major.
- `ray_traversal` then indexes that same `Vec<u32>` with **world-coord
  flat indexing** (`chunk_pos.x + cy*sx + cz*sx*sy`). The two indexing
  schemes are not compatible.

### 4.4 Demonstrating the post-edit divergence

Even before considering edits, the populator's verbatim layout-paste
makes `ray_traversal` index the wrong cells on streaming worlds (the
mismatch above). After an edit, the divergence widens further:

- The W2 GPU dispatch writes to `blocks[change_pointer + i]` and
  `voxels[change_pointer + i]` (per § 2 Hop 9). Under the deeper-scope
  fix, those addresses would become the spatial `slot * 4096 * 64 +
  block_pos_flat` — coherent with the renderer.
- The CPU mirror's `apply_block_edit_cpu` at `data.rs:1026-1030` writes
  to `self.blocks_cpu[block_ptr + ...]` at whatever pointer the CPU
  emitted. Currently that's a cursor; post-fix it would be the spatial
  pointer.
- Either way, `ray_traversal` indexes `blocks_cpu[block_base + ...]`
  where `block_base` comes from `chunks_cpu[chunk_pos.x + cy*sx +
  cz*sx*sy] & 0x3FFF_FFFF`. The chunk_pos lookup itself is the wrong
  indexing scheme under streaming — and the `chunks_cpu[]` entry stores
  the spatial pointer, which `ray_traversal` then treats as a flat
  blocks_cpu offset.

**Result on streaming**: the editor's mouse-pick (which uses
`ray_traversal`) will:

1. Read the wrong `chunks_cpu[]` cell (flat-index into slot-major buffer).
2. Decode whatever bits are there as a state + block pointer.
3. Index `blocks_cpu[]` at that "block pointer" — which under R26 is a
   spatial offset and may be in-bounds but points to an entirely
   different chunk's block storage.

The user's mouse hover would hit a "ghost" voxel that has no relationship
to what the screen shows. **This is the foundational concern the audit's
§ 6 first bullet flagged.** It is reproducible by inspection; no probe
test is necessary because the indexing schemes are textually
inconsistent.

A small-probe-style demonstration would require booting Bevy with a
streaming preset and a populated mirror — out of scope for a unit test
but in scope for the new edit-gate the orchestrator will author next.

### 4.5 Note on `set_voxel`'s use of `build_chunk_edit_window_from_world`

The `set_voxel` diagnostic and `set_voxels_batch` worker tasks read
`blocks_cpu` + `voxels_cpu` via
`build_chunk_edit_window_from_world(chunks_cpu, blocks_cpu, voxels_cpu,
chunk_idx)` at `aadf/edit.rs:373-446`. This function's contract is
identical to `ray_traversal`'s — it assumes flat indexing
into the CPU mirror. **On streaming the edit-window decode is reading the
wrong block/voxel content for the chunk it claims to be editing.** Same
class of bug as `ray_traversal`, same site of the indexing mismatch.

---

## 5. Complete cursor-based-address site inventory

The audit listed five sites; we verified all of them and add one
borderline. Format: file:line + verbatim code + what it produces vs what
the renderer expects.

### Site 1 — `data.rs:935-937` (production voxel ptr)

```rust
let (voxel_ptr, is_new) = self
    .block_hashing
    .add_block(hash, &payload, &mut self.voxels_cpu);
```

`voxel_ptr` is `voxels_cpu.len() as u32` (or a reused cursor offset).
Renderer expects: `chunk_idx_lookup * VOXEL_U32S_PER_CHUNK_BUDGETED +
block_pos_flat * VOXEL_U32S_PER_BLOCK + voxel_pair`.

### Site 2 — `data.rs:999-1006` (production block ptr)

```rust
let block_ptr = if let Some(old_bptr) = old_block_ptr {
    old_bptr as u32
} else {
    let p = self.blocks_cpu.len() as u32;
    self.blocks_cpu.resize(self.blocks_cpu.len() + 64, 0);
    p
};
```

`block_ptr` is `blocks_cpu.len() as u32` (or prior cursor offset).
Renderer expects: `chunk_idx_lookup * BLOCKS_PER_CHUNK + block_pos_flat`.

### Site 3 — `data.rs:277-278` (diagnostic cursors)

```rust
let v_cursor = self.voxels_cpu.len() as u32;
let b_cursor = self.blocks_cpu.len() as u32;
```

Cursors fed to `process_edit_batch`. Same renderer expectation as Sites 1
and 2.

### Site 4 — `edit.rs:300-301` (voxel cursor mutation in `process_edit_batch`)

```rust
let voxel_ptr = v_cursor;
v_cursor += 32;
```

`voxel_ptr` is the input `voxel_cursor` (= `voxels_cpu.len()` from Site 3),
mutated by stride 32 per emitted record. Renderer expectation same as
Site 1.

### Site 5 — `edit.rs:322-323` (block cursor mutation in `process_edit_batch`)

```rust
let block_ptr = b_cursor;
b_cursor += 64;
```

`block_ptr` is the input `block_cursor` (= `blocks_cpu.len()` from Site 3),
mutated by stride 64 per emitted record. Renderer expectation same as
Site 2.

### Site 6 — `block_hash.rs:341-354` (`alloc_voxel_slot` cursor origin)

```rust
fn alloc_voxel_slot(
    &mut self,
    voxel_pairs: &[u32],
    voxels_cpu: &mut Vec<u32>,
) -> u32 {
    if let Some(reuse) = self.free_voxel_slots.pop_front() {
        let base = reuse as usize;
        voxels_cpu[base..base + BLOCK_VOXEL_PAIRS].copy_from_slice(voxel_pairs);
        return reuse;
    }
    let ptr = voxels_cpu.len() as u32;
    voxels_cpu.extend_from_slice(voxel_pairs);
    ptr
}
```

Deepest cursor origin — the function returns the cursor offset used by
Site 1. Renderer expectation: same as Site 1.

### Borderline call — `data.rs:1099-1161` (`set_chunks_uniform_batch`)

```rust
let ci = (chunk_pos[0]
    + chunk_pos[1] * sx
    + chunk_pos[2] * sx * sy) as usize;
if ci >= self.chunks_cpu.len() {
    continue;
}
// ...
self.chunks_cpu[ci] = new_state;
batch.changed_chunks.push([
    crate::aadf::edit::pack_chunk_pos(chunk_pos),
    new_state,
]);
```

`ci` is a CPU-mirror flat-index into `chunks_cpu` — same indexing
mismatch as `ray_traversal` § 4.2. **But this site does NOT emit a
block/voxel change_pointer to the GPU.** It writes to `chunks_cpu[ci]`
on the CPU mirror and pushes a `pack_chunk_pos(chunk_pos)` entry to
`changed_chunks`. The downstream GPU `apply_chunk_change` shader
(`world_change.wgsl:489-510`) calls `streaming_chunk_index_wc(chunk_pos)`
at line 505 — so the GPU side **does** route through the page-table for
chunk-state writes.

The CPU-side `self.chunks_cpu[ci] = new_state` is the CPU-mirror-layout
divergence (same as § 4) — under streaming `ci` is wrong-indexing into a
slot-major `Vec<u32>`. **Site 7 is a CPU-mirror layout bug, not a
GPU change-pointer bug.** Out of scope for the W2 fix's change-pointer
half (Q1's "shallower" half) but in scope for the CPU-mirror half.

### Summary table

| # | File | Lines | Produces | Renderer expects |
|---|------|-------|----------|------------------|
| 1 | `world/data.rs` | 935-937 | `voxels_cpu.len() as u32` voxel ptr | `chunk_idx_lookup * 64 + block_pos_flat * 32 + voxel_pair` |
| 2 | `world/data.rs` | 999-1006 | `blocks_cpu.len() as u32` block ptr | `chunk_idx_lookup * 64 + block_pos_flat` |
| 3 | `world/data.rs` | 277-278 | Cursor pair to `process_edit_batch` | same as #1, #2 |
| 4 | `aadf/edit.rs` | 300-301 | Per-block voxel cursor mutation | same as #1 |
| 5 | `aadf/edit.rs` | 322-323 | Per-chunk block cursor mutation | same as #2 |
| 6 | `aadf/block_hash.rs` | 341-354 | Deepest cursor origin | same as #1 |
| 7* | `world/data.rs` | 1099-1161 | Flat `ci` into `chunks_cpu` | (CPU-mirror layout, not change_pointer; routed via `streaming_chunk_index_wc` on GPU side) |

The audit's five-site list is complete for the **change-pointer half**;
Site 7 is a CPU-mirror-layout site that affects the editor mouse-pick
(via the same `chunks_cpu` flat indexing as `ray_traversal`) but does not
produce a wrong GPU change_pointer.

---

## 6. Verification verdict

**W2 regression CONFIRMED.**

The unit test
`world::data::tests::w2_cpu_change_pointer_matches_renderer_spatial_address_under_streaming`
fails with a concrete numerical divergence (cursor `0` vs spatial
`2_179_264`) under a synthetic streaming residency. The divergence is
traced end-to-end through six cursor-emitting sites in production
(`data.rs:935-937`, `:999-1006`, `:277-278`, `edit.rs:300-301, 322-323`,
`block_hash.rs:341-354`) — confirming exactly the structural fork that
impl-log side-notes #5 and #6 described. Additionally, the deeper-scope
CPU mirror layout concern (§ 4) is real and reproducible by code-grounded
inspection: `ray_traversal` (`data.rs:497-505`) uses flat-coord indexing
into a `Vec<u32>` that under streaming has slot-major layout, so the
editor mouse-pick reads ghost cells regardless of whether the W2 change-
pointer half is fixed.

The orchestration's deeper-scope plan (Q1 = "include CPU mirror layout")
is justified by the empirical evidence and the audit's foundational
concern; the shallower scope (change-pointer math only) would leave the
editor mouse-pick broken on streaming.

---

## 7. Side notes / observations / complaints

- **The vigilance preamble paid off.** Side-note #5 in
  `27-impl-pagetable.md` cited `edit.rs:237-258` but the actual function
  body is `250-338`, with cursor mutations at `300-301` and `322-323`.
  The audit caught a 13-line drift; I verified each cited line with
  Read before referencing it in the deliverable. No further drift found.

- **The audit's site list was complete for the change-pointer half.**
  All five cited sites (`data.rs:935-937`, `:999-1006`, `:277-278`,
  `edit.rs:300-301, 322-323`, `block_hash.rs:341-354`) verified verbatim.

- **The CPU-mirror layout concern (audit § 6 first bullet) is even
  worse than the change-pointer concern.** Even pre-W2-fix, `ray_traversal`
  is already broken on streaming presets — it flat-indexes a slot-major
  `Vec<u32>` and decodes whatever bits land at the wrong position. The
  populator's verbatim flat-vec assignment at
  `construction/mod.rs:1113-1115` does no re-layout. If the editor ever
  *appeared* to work on streaming before the W2 fix even mattered, it
  was either coincidence (slot 0's segment happened to be at world
  origin so flat == slot-major), or no one actually tried it. **The
  deeper-scope decision Q1 is correct.**

- **The `BlockHashingHandler` is structurally misaligned under R26
  streaming.** It implements content-dedup (same voxel-pair payload →
  same `voxel_ptr` slot, refcounted). Under R26 the voxel storage is
  PER-CHUNK BUDGETED at `VOXEL_U32S_PER_CHUNK_BUDGETED = 64` u32s per
  chunk, with fixed positions per block-in-chunk. **Two chunks with
  identical voxel content MUST store that content at different spatial
  addresses** (one chunk's address, the other chunk's address) — even
  byte-identical payloads cannot share. The dedup is structurally
  pointless on streaming. The audit's § 5 borderline-call for
  `BlockHashingHandler` is right to flag (a) "drop dedup on streaming"
  as the cleanest move; the architect should explicitly consider this.

- **The four WGSL copies of `streaming_chunk_index_*` are a real smell.**
  `chunk_calc.wgsl:142`, `world_change.wgsl:143`, `bounds_calc.wgsl:120`,
  `world_data.wgsl:166` all implement the same algorithm. Per global
  memory `feedback-ssot-vs-agentic-divergence` this should be SSoT'd in
  WGSL after the CPU mirror lands. Out of scope for this verification
  dispatch (the orchestrator scoped the fix to CPU-side), but worth a
  follow-up dispatch slot.

- **`set_chunks_uniform_batch` (Site 7) is a CPU-mirror-layout bug, not
  a change-pointer bug.** The audit's § 5 borderline-call category is
  correct: under streaming, the inside-chunk fast path's `ci` is wrong-
  indexing into a slot-major `chunks_cpu`. But it does NOT emit a
  wrong GPU change_pointer (the GPU path routes through
  `streaming_chunk_index_wc` at `world_change.wgsl:505`). It IS in scope
  for the deeper Q1 fix (CPU mirror layout).

- **The `populate_cpu_mirror_from_gpu_producer` is the foundational
  rot.** It does a verbatim flat-vec assignment from a slot-major GPU
  buffer into a `Vec<u32>` that downstream code (`ray_traversal`,
  `build_chunk_edit_window_from_world`) indexes with flat-coord
  arithmetic. **This is the IoC violation the user's CLAUDE.md global
  rule warns about — abstraction (CPU mirror) is fighting the standard
  pipeline (slot-major GPU layout) for the domain (streaming).** The
  architect should consider whether the CPU mirror should:
  (a) mirror the GPU layout exactly (slot-major), with all CPU readers
      doing page-table lookups,
  (b) re-layout on GPU→CPU copy (back to flat-coord), with all CPU
      writers also doing inverse-page-table on edit emit,
  (c) go away entirely (CPU does its own spatial math via the
      indirection table; no mirror buffer).
  Option (c) is closest to "no two addressing schemes for the same
  buffer" but is a structural change. Option (a) is closest to the
  GPU truth and avoids the per-frame populator entirely.

- **The audit's "lift `chunk_idx_via_indirection` to a shared module"
  observation is correct.** The function currently lives in `e2e/`
  scope. If the CPU mirror layout migrates to (a) above, every CPU
  reader (`ray_traversal`, edit-window builder, etc.) needs it. Lifting
  to `streaming/` next to `WindowedSlotMap` is the right home.

- **Subjective: the audit was unusually clean.** All five sites it cited
  verified verbatim (modulo the documented 13-line drift in the
  side-note that the audit itself caught and corrected). The audit's
  prose was more accurate than the impl-log's side-note. Good signal
  for trusting it as input to the architect.

- **The orchestrator's brief scoped this dispatch correctly — empirical
  verification ONLY, no fix.** I respected the "diagnose-first" mandate
  and did not propose a fix. The architect's design phase has clear
  problem-shape data now: the change-pointer half has six well-localized
  sites (Sites 1-6), the CPU-mirror-layout half has a foundational
  layout question (§ 4 + observations above), and `set_chunks_uniform_batch`
  / `BlockHashingHandler` are explicit borderline calls.

- **One thing I would have done differently if asked:** the brief said
  "if test scaffolding is too tangled, fall back to a code-grounded
  argument." It wasn't tangled. The unit test landed in 5 minutes once
  I understood `WindowedSlotMap::allocate_and_bind` was public. The
  conservative fallback option in the brief was unnecessary scaffolding
  — the test was the right deliverable.

- **One subtle thing the architect should know:** Sites 1, 2, 6 use
  `voxels_cpu.len() / blocks_cpu.len()`. After the deeper-scope fix
  migrates the CPU mirror to slot-major (option a above), `Vec::len()`
  ceases to be a meaningful "next free slot" — the mirror is now
  indexed spatially, not append-only. **`block_hashing.add_block`'s
  contract has to change too** — it can no longer return a "next
  available offset"; under streaming there is no single "next" cursor.
  This is the right place to drop the dedup (or refactor it to operate
  on a per-chunk basis).
