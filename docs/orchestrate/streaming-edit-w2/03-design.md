# streaming-edit-w2 — design for the deeper-scope CPU fix + new content-decode gate

**Phase:** architecture / `delegate-architect`.
**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world`.
**Inputs read end-to-end:** `01-context.md`, `00-reuse-audit.md`, `02-verification.md`,
`docs/orchestrate/farlands-precision/27-impl-pagetable.md` §§ 1, 5, 6, 7, 9,
`docs/orchestrate/farlands-precision/26-architecture-pagetable.md` §§ Q5, Q6, Q8;
plus the full code files cited in `01-context.md` § 4 (verified with Read; line
numbers cited below are confirmed against this worktree, HEAD `edb261f`).

This document is the deliverable the `impl-gate` and `impl-fix` dispatches read
mechanically. It does not include implementation diffs; it includes file-anchored
plans the impl dispatches turn into diffs. Every file:line reference here has
been verified — under the `feedback-vigilance-preamble-for-cg-work` rule the
architect must not invent numbers under adaptive-thinking pressure.

---

## 0. Preamble — what the verification confirmed and what it changed

`02-verification.md` confirmed the W2 change-pointer regression empirically
(unit test at `crates/bevy_naadf/src/world/data.rs:1733-1893` panics with
`cursor=0` vs `spatial=2_179_264`). It also surfaced a **deeper foundational
finding** that re-shapes the fix:

- On the streaming preset (`GridPreset::ProceduralStreaming`) the CPU mirror
  `chunks_cpu / blocks_cpu / voxels_cpu` is **installed empty and stays
  empty** (`crates/bevy_naadf/src/voxel/grid.rs:162-180`,
  `install_procedural_streaming_world`). The `populate_cpu_mirror_from_gpu_producer`
  populator at `crates/bevy_naadf/src/render/construction/mod.rs:997-1141`
  short-circuits at `:1017` on `model_data.is_none()`, which is the case for
  streaming (model_data is only inserted by the `.vox` install paths). The
  CPU mirror under streaming is therefore *never* populated; `ray_traversal`
  at `crates/bevy_naadf/src/world/data.rs:497-505` always early-returns at
  `chunk_idx >= chunks_cpu.len()` (= 0). The editor mouse-pick is **already
  inert on streaming**, regardless of W2 edits.
- This means the deeper-scope user decision (Q1 = "include CPU mirror layout")
  has two routes available: (a) **migrate** the CPU mirror to a slot-major
  layout that mirrors the GPU, or (b) **acknowledge that the CPU mirror is
  vestigial on streaming and drop CPU reads from the streaming hot path**
  entirely. The verification's § 7 last-bullet implicitly nudges toward
  collapsing the two addressing schemes; the audit's § 6 first bullet calls
  out the IoC violation explicitly.

The design below picks (a) **partially**: the CPU mirror keeps its current
flat layout for the legacy (non-streaming) paths it serves, but the streaming
edit hot-path stops *writing* into the mirror at cursor offsets — it writes
at the same spatial address the GPU writes at, and `ray_traversal` /
`build_chunk_edit_window_from_world` are migrated to read at slot-major spatial
addresses under streaming. Rationale + rejected alternatives in § 10.

---

## 1. The CPU-side spatial-address resolver

### 1.1 Where it lives

A new module `crates/bevy_naadf/src/streaming/chunk_index.rs` is created and
re-exported from `crates/bevy_naadf/src/streaming/mod.rs:33` (next to
`windowed_slot_map`). The current copy at
`crates/bevy_naadf/src/e2e/streaming_aadf_parity.rs:321-338`
(`chunk_idx_via_indirection`, declared `#[cfg(test)]`) becomes a re-export
of the new module's function — the test stops carrying its own copy.

Rationale: this primitive is the CPU half of the WGSL `streaming_chunk_index_wc`
SSoT. `streaming/` already owns `WindowedSlotMap`, `Residency`, and
`world_voxel_to_segment`; it is the right home (audit § 1 row 3, observed
also by `02-verification.md` § 7 second-to-last bullet).

### 1.2 Public API

```rust
// crates/bevy_naadf/src/streaming/chunk_index.rs
use crate::streaming::{WorldSegmentPos, WindowedSlotMap, residency::SEGMENT_CHUNKS};
use crate::CHUNKS_PER_SLOT;
use bevy::math::{IVec3, UVec3};

/// Sentinel returned when a chunk pos is outside the resident window
/// (page-fault). Matches WGSL `world_change.wgsl:162` `EMPTY_SLOT`.
pub const EMPTY_SLOT_IDX: u32 = u32::MAX;

/// CPU mirror of WGSL `streaming_chunk_index_wc` (`world_change.wgsl:143-169`).
///
/// Inputs:
/// - `chunk_pos`: a world-space chunk position (chunk-coord, `[0..size_in_chunks)`).
/// - `window`: the live `WindowedSlotMap` (read-only borrow).
/// - `size_in_chunks`: the world's full chunk extent — used for the
///   non-streaming pass-through branch.
///
/// Returns `Some(spatial_chunk_idx)` on hit (= `slot * CHUNKS_PER_SLOT +
/// chunk_in_seg_idx`), or `None` on page-fault. Returns
/// `Some(pass_through_flat_idx)` on non-streaming (capacity-1 indirection)
/// for callers that route both branches through the same helper.
///
/// Mirrors the WGSL formula 1:1 — `chunk_in_seg_idx = chunk_in_seg.x +
/// chunk_in_seg.y * 16 + chunk_in_seg.z * 256`. The streaming-active gate
/// is `window.capacity() > 1`, mirroring `arrayLength(&window_indirection)
/// <= 1u` on the GPU side.
pub fn streaming_chunk_index(
    chunk_pos: [u32; 3],
    window: &WindowedSlotMap,
    size_in_chunks: UVec3,
) -> Option<u32> { /* body — see § 1.3 */ }
```

The signature returns `Option<u32>` rather than panicking — page-faults are
expected (an edit beyond the resident window must be dropped, not panicked
over). Callers convert to `Result` / `u32` as needed.

### 1.3 The body — verbatim algorithm

```rust
pub fn streaming_chunk_index(
    chunk_pos: [u32; 3],
    window: &WindowedSlotMap,
    size_in_chunks: UVec3,
) -> Option<u32> {
    // Non-streaming branch — pass-through flat indexing. Matches
    // `world_change.wgsl:144-148` ("`arrayLength(&window_indirection) <=
    // 1u`" gate).
    if window.capacity() <= 1 {
        return Some(
            chunk_pos[0]
                + chunk_pos[1] * size_in_chunks.x
                + chunk_pos[2] * size_in_chunks.x * size_in_chunks.y,
        );
    }
    // Streaming branch.
    let chunks_per_seg: u32 = SEGMENT_CHUNKS; // = 16
    let seg_local = IVec3::new(
        (chunk_pos[0] / chunks_per_seg) as i32,
        (chunk_pos[1] / chunks_per_seg) as i32,
        (chunk_pos[2] / chunks_per_seg) as i32,
    );
    let chunk_in_seg = [
        chunk_pos[0] % chunks_per_seg,
        chunk_pos[1] % chunks_per_seg,
        chunk_pos[2] % chunks_per_seg,
    ];
    // Window-local segment position = world_seg - origin (the WGSL side does
    // not subtract origin because the renderer has already pre-translated
    // the camera into window-local coords via `translate_world_to_window_local`
    // at `streaming_window.rs:506-517`; the CPU side, called from edit paths
    // that hold world-space chunk_pos, must subtract the origin).
    //
    // Bound check: pack() panics in debug if out-of-window, so check first.
    let world_seg = WorldSegmentPos(seg_local + window.origin().div_euclid(IVec3::splat(1)));
    // NOTE: WindowedSlotMap stores the origin in *world* segment units; the
    // chunk_pos input is *world* chunk units. seg_local = chunk_pos / 16
    // is the WORLD segment, not the local one. We translate to local
    // via `local_of`, then `pack`. See impl note below.
    let world_seg = WorldSegmentPos(seg_local);
    if !window.is_in_window(world_seg) {
        return None;
    }
    let local_xyz = window.local_of(world_seg);
    let pack = window.pack(local_xyz);
    let indir = window.indirection_buffer();
    let slot = indir[pack as usize];
    if slot == crate::streaming::windowed_slot_map::EMPTY_SLOT {
        return None;
    }
    let chunk_in_seg_idx = chunk_in_seg[0]
        + chunk_in_seg[1] * chunks_per_seg
        + chunk_in_seg[2] * chunks_per_seg * chunks_per_seg;
    Some(slot * CHUNKS_PER_SLOT + chunk_in_seg_idx)
}
```

**Impl note (load-bearing for the impl agent):** Read
`crates/bevy_naadf/src/streaming/windowed_slot_map.rs:144-211` carefully:
- `is_in_window(world_seg)` takes a `WorldSegmentPos` in **world** coords —
  the SAME `IVec3` the caller derived from `chunk_pos / 16`.
- `local_of(world_seg)` returns `world_seg.0 - self.origin` (window-local).
- `pack(local_xyz)` returns `lx + ly*window_size.x + lz*window_size.x*window_size.y`.
  **NOT** `lx + ly*16 + lz*16*2` — the WGSL hardcodes `16` and `16*2`
  because the streaming preset's `window_size = (16, 2, 16)` and the
  formula collapses to `lx + ly*16 + lz*32`. **These coincide.** But
  the Rust `pack()` is more general; the WGSL is preset-specific. The
  audit's § 6 fourth bullet flagged the multi-WGSL-copy smell;
  `pack()` is the canonical Rust SSoT.

So the helper uses `window.pack(local_xyz)` — not a hardcoded `16, 16*2`
multiplication — and the contract is preserved as long as
`window.window_size() == (16, 2, 16)` (which holds for streaming;
non-streaming early-outs above). The architect explicitly chose this:
no manual repetition of `lx + ly*16 + lz*32`.

### 1.4 The `flatten_index_u32` helper

Add to `crates/bevy_naadf/src/lib.rs` immediately after the R26 consts at
`:286-316` (so it sits next to the constants the formula references):

```rust
/// CPU mirror of WGSL `flatten_index` (`common.wgsl:32-34`).
///
/// `pos.z * stride_z + pos.y * stride_y + pos.x`. NAADF calls it with
/// `(p, 4, 16)` for block-in-chunk / voxel-in-block indices and `(p,
/// chunks_per_seg, chunks_per_seg * chunks_per_seg)` for chunk-in-seg.
///
/// Use everywhere the formula is currently inlined (≥ 5 sites — see
/// `docs/orchestrate/streaming-edit-w2/00-reuse-audit.md` § 1 row 2). `const fn`
/// so it folds at every const-evaluable call site.
#[inline]
pub const fn flatten_index_u32(pos: [u32; 3], stride_y: u32, stride_z: u32) -> u32 {
    pos[2] * stride_z + pos[1] * stride_y + pos[0]
}
```

Then `streaming_chunk_index` above uses `flatten_index_u32(chunk_in_seg, 16,
16*16)` and `flatten_index_u32(block_in_chunk, 4, 16)` etc.

### 1.5 SSoT discipline

The Rust function `streaming_chunk_index` IS the CPU SSoT. The four WGSL
copies (`chunk_calc.wgsl:142`, `world_change.wgsl:143`, `bounds_calc.wgsl:120`,
`world_data.wgsl:166`) remain as separate translations — collapsing them is
**out of scope** (per `01-context.md` § 5 forbidden-move #9; flagged for
follow-up in § 12 side-notes below).

The `cpu_and_wgsl_chunk_index_agree` unit test (audit § 6 third bullet) is
**included in this orchestration** — see § 7 below.

---

## 2. Production hot path migration — `set_voxels_batch`

### 2.1 The two pointer-emission sites (verified)

`crates/bevy_naadf/src/world/data.rs:934-937` (voxel-ptr emission via
`block_hashing.add_block`) and `:999-1006` (block-ptr emission via
`self.blocks_cpu.len() as u32` cursor). Both currently produce cursor-based
GPU change-pointers that the post-R26 renderer doesn't read on streaming.

### 2.2 What needs to be in scope to compute the spatial pointer

The function needs the live `WindowedSlotMap` to call
`streaming_chunk_index`. Today `set_voxels_batch` takes `&mut self` only.
The bevy-canonical pattern is to pass `Option<&WindowedSlotMap>` as a
parameter — but the call sites at `crates/bevy_naadf/src/editor/tools.rs:281-286`
(`sphere_brush` / `cube_brush`) only carry `&mut world_data`, not the
`Residency` resource.

**Chosen approach:** change `set_voxels_batch`'s signature to accept an
`Option<&crate::streaming::Residency>` parameter. The brush callers
(`editor/tools.rs:160, 222, 285` per the audit) update to pass it; they
already have access to it as a Bevy resource via the system context (their
caller `editor::mod::apply_edit_tool` at `editor/mod.rs:135` is a Bevy
system that can take `Res<Residency>`). The function body branches:

- If `residency.is_some() && residency.window.capacity() > 1` (streaming):
  derive every change_pointer via `streaming_chunk_index` against the live
  `WindowedSlotMap`; drop edits that page-fault (audit § 5: "edit beyond
  the resident window is dropped").
- Else (non-streaming / no residency): keep the current flat pass-through
  index — which under R26 is `chunk_idx * 64 + block_pos_flat` and the
  GPU reads the same way (non-streaming `streaming_chunk_index_wc` at
  `world_change.wgsl:144-148` returns flat). **The cursor-as-offset behaviour
  is dropped EVEN on the non-streaming path** — the cursor only matched
  spatial addresses by accident of construction order, and the audit §
  6 first bullet flagged this. Going forward both branches emit
  `chunk_idx * 64 + block_pos_flat` for blocks, `chunk_idx * 64 +
  block_pos_flat * 32 + voxel_pair` for voxels.

### 2.3 `BlockHashingHandler` fate — chosen verdict

**(a) Drop dedup on streaming. Keep `BlockHashingHandler` on non-streaming.**

Rationale:
- Under R26's spatial-pointer scheme, the GPU pointer is a deterministic
  function of `(chunk_pos, block_pos_in_chunk)`. Two different chunks A and
  B with byte-identical voxel payloads MUST write to two different spatial
  addresses (slot_A's address vs slot_B's address). Sharing a single voxel
  slot — the dedup's purpose — is structurally impossible.
- The verification's § 7 fourth bullet says this explicitly: "Under R26
  the voxel storage is PER-CHUNK BUDGETED at `VOXEL_U32S_PER_CHUNK_BUDGETED
  = 64` u32s per chunk, with fixed positions per block-in-chunk. Two chunks
  with identical voxel content MUST store that content at different spatial
  addresses."
- The audit § 5 first bullet leans (a) for the same reason.
- Dropping dedup on streaming means: `block_hashing.add_block` is never
  called on the streaming branch; we directly emit the spatial voxel ptr.
- Dropping dedup on **non-streaming** would break the legacy/Oasis/Vox
  paths' faithfulness to C# `BlockHashingHandler.AddBlock`; per the
  faithful-port rule (global memory `bevy-naadf-faithful-port-rule`) we
  do not delete a C#-faithful behaviour for Bevy-only simplification.
  Keep dedup on non-streaming.

The non-streaming voxel-ptr emission still goes through
`block_hashing.add_block` — but it now hands `add_block` the *spatial*
voxel base it expects to receive, and `add_block` continues to dedup
against the content-keyed hashmap. This means a non-streaming dedup hit
returns the prior spatial slot pointer, and the function never extends
`voxels_cpu` with a cursor-based append. **`alloc_voxel_slot` at
`block_hash.rs:341-354` is rewritten** (see § 2.4 below) to accept a
caller-supplied spatial pointer rather than computing
`voxels_cpu.len() as u32`.

### 2.4 `alloc_voxel_slot` signature change

Current at `crates/bevy_naadf/src/aadf/block_hash.rs:341-354`:

```rust
fn alloc_voxel_slot(&mut self, voxel_pairs: &[u32], voxels_cpu: &mut Vec<u32>) -> u32 {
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

New (replaces, not extends):

```rust
fn alloc_voxel_slot(
    &mut self,
    voxel_pairs: &[u32],
    voxels_cpu: &mut Vec<u32>,
    spatial_ptr: u32,   // NEW — caller supplies the canonical spatial address
) -> u32 {
    let base = spatial_ptr as usize;
    let needed = base + BLOCK_VOXEL_PAIRS;
    if voxels_cpu.len() < needed {
        voxels_cpu.resize(needed, 0);
    }
    voxels_cpu[base..needed].copy_from_slice(voxel_pairs);
    spatial_ptr
}
```

The `free_voxel_slots` queue is no longer consulted — under R26 (both
streaming and non-streaming) the spatial pointer IS the canonical address;
freeing produces a "gap" at a fixed coordinate that gets refilled next time
that coord is edited. The free-list is now dead state. Leave it as a
no-op field for one orchestration to keep the diff minimal (audit
borderline #1 second-half: full removal of `BlockHashingHandler` is
explicitly out of scope per `01-context.md` § 5 forbidden-move #9 —
`BlockHashingHandler` is **still used** for the dedup hashmap on
non-streaming).

`add_block` at `block_hash.rs:154-193` also needs the new param. Its
signature becomes:

```rust
pub fn add_block(
    &mut self,
    hash: u32,
    voxel_pairs: &[u32],
    voxels_cpu: &mut Vec<u32>,
    spatial_ptr: u32,   // NEW
) -> (u32, bool) { /* … */ }
```

The body's `alloc_voxel_slot` call at `:167` forwards `spatial_ptr`. On a
dedup hit (existing entry with matching content), `add_block` continues to
return `entry.voxels_pointer` (the previously-registered spatial pointer);
this assumes the caller's `spatial_ptr` for the new block equals (under
R26) the *same* spatial pointer that was registered for the matching
content — which it does NOT in general (different chunks ⇒ different
spatial addresses). So on streaming, dedup-hit is fundamentally wrong.

**Resolution:** on streaming the production hot path calls
`add_block` ONLY when it wants the side effect of registering the slot in
the refcount map — and even that's unnecessary because the spatial address
is per-chunk-deterministic. The cleanest cut:

- Streaming branch: do NOT call `block_hashing.add_block`. Compute
  `voxel_ptr = streaming_chunk_index(chunk_pos) * 64 + block_pos_flat * 32`.
  Write into `voxels_cpu[voxel_ptr..voxel_ptr + 32]` directly via
  `apply_voxel_edit_cpu` (the audit § 1 last row says this oracle is
  address-agnostic; verify in § 4 below).
- Non-streaming branch: continue to call `add_block` with the spatial
  pointer (`chunk_idx * 64 + block_pos_flat * 32` under R26); dedup is
  preserved (chunks A and B with byte-identical voxel content still write
  to different spatial slots, but the hash table at least tracks
  refcounts for the legacy `delete_block` path at `block_hash.rs:299-329`,
  which is called by Stage B at `data.rs:957-981`).

### 2.5 The full new `set_voxels_batch` body — relevant inner loops

Skipping the pre-Stage-A bookkeeping (lines 721-794 unchanged: the
per-chunk task split, the parallel decode/window-mutate). The replacement
shape from line 877 (`let mut batch = …`) onward:

```rust
let streaming = residency
    .as_ref()
    .filter(|r| r.window.capacity() > 1);

let mut batch = crate::aadf::edit::EditBatch::default();
for &(chunk_pos, edit_offset) in &edited_chunks {
    let cx = chunk_pos[0]; let cy = chunk_pos[1]; let cz = chunk_pos[2];
    let chunk_idx_flat = (cx + cy * self.size_in_chunks.x +
        cz * self.size_in_chunks.x * self.size_in_chunks.y) as usize;

    // R26: derive the GPU spatial chunk_idx.
    let chunk_idx_spatial: u32 = match streaming {
        Some(r) => match crate::streaming::chunk_index::streaming_chunk_index(
            chunk_pos, &r.window, self.size_in_chunks) {
            Some(idx) if idx != crate::streaming::chunk_index::EMPTY_SLOT_IDX => idx,
            _ => {
                // Edit landed in a non-resident segment — drop it. Mirrors
                // `apply_block_change`'s page-fault skip at
                // `world_change.wgsl:434-436` for the chunk write.
                continue;
            }
        },
        None => chunk_idx_flat as u32,
    };

    let edit_base = edit_offset as usize;
    let old_chunk_state = self.chunks_cpu.get(chunk_idx_flat).copied().unwrap_or(0);
    let old_chunk_was_mixed = (old_chunk_state >> 30) == 2;
    // NB: under streaming the "old_block_ptr" extracted from `old_chunk_state`
    // is a spatial pointer too (last-fix wrote it spatially). Under
    // non-streaming it remains a cursor-derived pointer until first
    // re-encode; after the fix lands it's spatial in both modes.
    let old_block_ptr = if old_chunk_was_mixed {
        Some((old_chunk_state & 0x3FFF_FFFF) as usize)
    } else {
        None
    };

    // Stage A — build new_blocks. Mixed blocks emit spatial voxel ptrs.
    let mut new_blocks = [0u32; crate::voxel::CELL_CHILDREN];
    let mut all_blocks_same = true;
    let mut reference_block: u32 = 0;
    for b in 0..crate::voxel::CELL_CHILDREN {
        let block_base = edit_base + b * 32;
        // [uniform-test loop unchanged]
        if is_uniform {
            new_blocks[b] = (first_type as u32) | (state << 30);
        } else {
            // R26 spatial voxel base. block_pos_flat encodes b as `bx + by*4 + bz*16`.
            let block_pos_flat = b as u32;  // b is already the flat index 0..63
            let voxel_ptr = chunk_idx_spatial
                * crate::VOXEL_U32S_PER_CHUNK_BUDGETED
                + block_pos_flat * crate::VOXEL_U32S_PER_BLOCK;
            // Branch: streaming drops dedup, non-streaming keeps it.
            let mut payload = [0u32; 32];
            for i in 0..32 { payload[i] = edit_data[block_base + i]; }
            let (final_voxel_ptr, is_new) = if streaming.is_some() {
                // Direct CPU mirror write at the spatial pointer.
                let needed = voxel_ptr as usize + 32;
                if self.voxels_cpu.len() < needed {
                    self.voxels_cpu.resize(needed, 0);
                }
                self.voxels_cpu[voxel_ptr as usize..needed].copy_from_slice(&payload);
                (voxel_ptr, true)
            } else {
                let hash = self.block_hashing.compute_hash(&payload);
                self.block_hashing.add_block(hash, &payload, &mut self.voxels_cpu, voxel_ptr)
            };
            if is_new {
                batch.changed_voxels.push(final_voxel_ptr);
                for &v in &payload { batch.changed_voxels.push(v); }
            }
            new_blocks[b] = final_voxel_ptr | (2u32 << 30);  // Mixed
        }
        // [reference_block / all_blocks_same checks unchanged]
    }

    // Stage B — free OLD voxel slots. Only meaningful on non-streaming
    // (streaming never registers in the hashmap, so `delete_block` is a
    // no-op).
    if streaming.is_none() {
        if let Some(old_bptr) = old_block_ptr { /* … unchanged … */ }
    }

    // Stage C — block ptr (R26 spatial).
    let new_chunk_value: u32;
    if all_blocks_same {
        new_chunk_value = reference_block;
    } else {
        // R26: block ptr is also spatial. Note we use chunk_idx_spatial
        // here — under non-streaming that == chunk_idx_flat which equals
        // (chunk_idx_flat * 64 / 64) so the formula is unified.
        let block_ptr = chunk_idx_spatial * crate::BLOCKS_PER_CHUNK;
        batch.changed_blocks.push(block_ptr);
        for b in 0..crate::voxel::CELL_CHILDREN {
            batch.changed_blocks.push(new_blocks[b]);
        }
        let needed = block_ptr as usize + 64;
        if self.blocks_cpu.len() < needed { self.blocks_cpu.resize(needed, 0); }
        let mut raw = [0u32; 64];
        raw[..64].copy_from_slice(&new_blocks);
        crate::aadf::edit::apply_block_edit_cpu(&mut self.blocks_cpu, block_ptr, &raw);
        new_chunk_value = block_ptr | (2u32 << 30);
    }

    batch.changed_chunks.push([
        crate::aadf::edit::pack_chunk_pos(chunk_pos),
        new_chunk_value,
    ]);
    // CPU mirror chunks_cpu — see § 4 below; under streaming this write
    // is dead (chunks_cpu stays empty), under non-streaming it updates
    // the flat mirror as before.
    if chunk_idx_flat < self.chunks_cpu.len() {
        self.chunks_cpu[chunk_idx_flat] = new_chunk_value;
    }
}
// [old-states / pending_edits batching unchanged]
```

This is **pseudocode** — the impl agent translates the type cast / borrow
discipline / `_` underscores faithfully. The key shape is: spatial
chunk_idx → spatial voxel/block ptr → straight write into `voxels_cpu` /
`blocks_cpu` at the spatial offset → push the spatial ptr into the
GPU upload record.

### 2.6 Caller cascade

`editor/tools.rs:281-286` (`sphere_brush`/`cube_brush`) call
`world_data.set_voxels_batch(&mixed_chunk_edits)`. The signature changes
to `set_voxels_batch(&mut self, edits, residency: Option<&Residency>)`.

The tools functions take `world_data: &mut WorldData` today; they need to
take residency too. Their callers are `editor::mod::apply_edit_tool` at
`editor/mod.rs:135-…` (the Bevy system); that system can take
`Option<Res<crate::streaming::Residency>>`. Cascade: `apply_edit_tool` →
`sphere_brush`/`cube_brush` → `set_voxels_batch`, passing
`residency` down by reference each step.

`set_chunks_uniform_batch` (`data.rs:1099-1161`) also takes residency for
the same purpose — see § 5.

The e2e gate's `oasis_edit_visual::apply_erase_brush` at
`e2e/oasis_edit_visual.rs:264-301` directly calls `sphere_brush` from a
Bevy system; needs the same plumbing. The new W2 gate's brush invocation
(§ 6 below) passes residency through the same channel.

---

## 3. Diagnostic path migration — `set_voxel` and `process_edit_batch`

### 3.1 `process_edit_batch` signature replacement (not extension)

Audit § 5 second bullet leaned "replace". The verification at § 3 confirmed
`process_edit_batch` is only used by `set_voxel` (diagnostic path) +
`set_voxels_batch_oracle` (`world/data.rs:1181-…`, the slow oracle) +
unit tests. Replacement is clean.

New signature replaces `voxel_cursor: u32, block_cursor: u32` with a
`spatial_resolver` parameter:

```rust
// crates/bevy_naadf/src/aadf/edit.rs:250 — REPLACES the existing function.
pub fn process_edit_batch(
    edit_data: &[u32],
    edited_chunks: &[([u32; 3], u32)],  // (chunk_pos, edit_data_offset)
    chunk_idx_for: impl Fn([u32; 3]) -> Option<u32>,  // NEW — page-table resolver
) -> EditBatch {
    let mut batch = EditBatch::default();
    for &(chunk_pos, edit_offset) in edited_chunks {
        let edit_base = edit_offset as usize;
        let Some(chunk_idx) = chunk_idx_for(chunk_pos) else { continue; };
        let mut new_blocks = [0u32; CELL_CHILDREN];
        let mut all_blocks_same = true;
        let mut reference_block: u32 = 0;
        for b in 0..CELL_CHILDREN {
            let block_base = edit_base + b * 32;
            // [uniform-test unchanged from 270-291]
            let first_type = (lo0 & VOXEL_PAYLOAD_MASK as u32) as u16;
            if is_uniform_full {
                let state = if first_type == 0 { 0u32 } else { 1u32 };
                new_blocks[b] = (first_type as u32) | (state << 30);
            } else {
                let block_pos_flat = b as u32;
                let voxel_ptr = chunk_idx
                    * crate::VOXEL_U32S_PER_CHUNK_BUDGETED
                    + block_pos_flat * crate::VOXEL_U32S_PER_BLOCK;
                batch.changed_voxels.push(voxel_ptr);
                for i in 0..32 { batch.changed_voxels.push(edit_data[block_base + i]); }
                new_blocks[b] = voxel_ptr | (2u32 << 30);  // BLOCK_STATE_CHILD
            }
            if b == 0 { reference_block = new_blocks[0]; }
            if new_blocks[b] != reference_block { all_blocks_same = false; }
        }
        let new_chunk_value: u32;
        if all_blocks_same {
            new_chunk_value = reference_block;
        } else {
            let block_ptr = chunk_idx * crate::BLOCKS_PER_CHUNK;
            batch.changed_blocks.push(block_ptr);
            for b in 0..CELL_CHILDREN { batch.changed_blocks.push(new_blocks[b]); }
            new_chunk_value = block_ptr | (2u32 << 30);
        }
        batch.changed_chunks.push([
            pack_chunk_pos(chunk_pos),
            new_chunk_value,
        ]);
    }
    batch
}
```

The returned tuple `(EditBatch, u32, u32)` collapses to just `EditBatch`
(no cursor accounting). All callers update.

### 3.2 `set_voxel` migration

`data.rs:235-398`. The cursor capture at `:277-278` is removed; the
`process_edit_batch` call at `:279-284` becomes:

```rust
// data.rs:277-284 — REPLACES the cursor-based version.
let resolver: Box<dyn Fn([u32; 3]) -> Option<u32>> = match residency.as_deref() {
    Some(r) if r.window.capacity() > 1 => {
        let window = r.window.clone();  // small (~512 u32s); clone OK on the diagnostic path
        let size = self.size_in_chunks;
        Box::new(move |p| {
            crate::streaming::chunk_index::streaming_chunk_index(p, &window, size)
        })
    }
    _ => {
        let size = self.size_in_chunks;
        Box::new(move |p| Some(
            p[0] + p[1] * size.x + p[2] * size.x * size.y,
        ))
    }
};
let batch = crate::aadf::edit::process_edit_batch(&window, &[(chunk, 0)], |p| resolver(p));
```

`set_voxel` takes `residency: Option<&Residency>` too (cascade through
its callers — `WorldData::set_voxel` is `pub`; the only production caller
is `editor::mod::apply_edit_tool` indirectly, but it currently isn't
called from production at all per the doc-comment at `:208-216`. Test
callers and the `--edit-mode` e2e validator pass `None` on default
(non-streaming) test grids).

The post-`process_edit_batch` CPU mirror append loop at `data.rs:295-324`
becomes a *spatial* write at the same ptr the resolver produced — the
loop walks `batch.changed_blocks.chunks_exact(65)` and for each record
the pointer at `chunk_blk[0]` is the spatial ptr; the write is
`self.blocks_cpu[ptr..ptr+64].copy_from_slice(...)` (resize-if-needed).
Same for voxels at `:295-302`. Drop the `b_cursor + idx * 64` arithmetic
at `:319` — read `edit_block[0]` instead.

### 3.3 `set_voxels_batch_oracle` migration

`data.rs:1181-…` (the slow diagnostic oracle). Same shape — drops the
cursor captures at `:1252-1253`, passes the resolver to
`process_edit_batch` at `:1254-1259`. The append loops at `:1261-…`
become spatial writes.

---

## 4. CPU mirror layout — chosen representation

### 4.1 The choice

**(i) Lazy-extend the existing flat `Vec<u32>` layout to a slot-major
spatial-addressed layout, without changing the field type or the
build-time sizing.**

Concretely: `voxels_cpu` / `blocks_cpu` / `chunks_cpu` stay
`Vec<u32>`. Writes (production hot path + diagnostic path + GPU→CPU
populator) write at *spatial* offsets — exactly where the renderer reads.
Reads (`ray_traversal`, `build_chunk_edit_window_from_world`) compute the
spatial offset via the same resolver and read there.

The `Vec` may have "holes" — un-written positions in segments that haven't
been edited yet. Under streaming the buildtime mirror is empty (verified
in § 0) so the first edit's `voxels_cpu.resize(needed, 0)` grows the vec to
cover that single spatial position. After many edits the vec grows
sparsely; the worst case is `chunk_count * 64 = 134 MiB` voxels (same as
the GPU buffer cap). For the streaming preset's full world that's a real
RAM-cost concern — see § 12 side-notes — but acceptable because under
streaming the editor mouse-pick is the only CPU-side consumer and it's
called sparingly.

### 4.2 Rejected alternatives — see § 10

### 4.3 `populate_cpu_mirror_from_gpu_producer` changes

`render/construction/mod.rs:997-1141`. Under the chosen design this
function:

- Remains a no-op on streaming (the existing `model_data.is_none()` early
  return at `:1017-1024` already handles this — streaming has no
  `ModelData`).
- Continues to do the verbatim flat-vec assignment at `:1113-1115` for
  the W5 `.vox` install path. **But** the GPU buffer layout under R26 is
  already `chunk_count * 64` u32 (per `prepare.rs:382-395`), and the W5
  install path's flat-coord ordering aligns 1:1 with the renderer's
  spatial offset formula on non-streaming (`chunk_idx_lookup == flat
  chunk index`). So the verbatim copy stays correct on `.vox` paths.

Under this design the populator's verbatim assignment is correct because
the spatial-address scheme on the non-streaming W5 path IS the flat-coord
chunk_idx layout. No re-layout needed. The verification's § 4.3 trace
that worried about slot-major scrambling is moot for the `.vox` install
path — that path has 1 slot per definition (non-streaming). The
populator does not run under streaming.

### 4.4 `ray_traversal` migration

`data.rs:497-505`. The chunk lookup at `:498-505` becomes:

```rust
// data.rs:497-505 — REPLACES the flat-index lookup.
let chunk_pos = IVec3::new(cur_cell.x / 16, cur_cell.y / 16, cur_cell.z / 16);
let chunk_pos_u32 = [chunk_pos.x as u32, chunk_pos.y as u32, chunk_pos.z as u32];
let chunk_idx_spatial = match self.residency_window.as_ref() {
    Some(window) if window.capacity() > 1 => {
        let Some(idx) = crate::streaming::chunk_index::streaming_chunk_index(
            chunk_pos_u32, window, self.size_in_chunks) else {
            return None;
        };
        idx as usize
    }
    _ => {
        // Non-streaming: flat pass-through (matches the WGSL non-streaming
        // branch and ensures legacy .vox / default paths still work).
        let idx = (chunk_pos.x + chunk_pos.y * self.size_in_chunks.x as i32
            + chunk_pos.z * self.size_in_chunks.x as i32 * self.size_in_chunks.y as i32)
            as usize;
        idx
    }
};
if chunk_idx_spatial >= self.chunks_cpu.len() {
    return None;
}
let mut cur_node: u32 = self.chunks_cpu[chunk_idx_spatial];
```

The block descent at `:519-529` similarly: `block_idx = block_base +
block_pos_flat as usize`. The crucial change is that `block_base` is no
longer extracted from `cur_node & 0x3FFF_FFFF` as a pointer — under R26
the block stored in `cur_node` is `chunk_idx_spatial * 64 | (2 << 30)`,
i.e. the **spatial** block base, which equals
`chunk_idx_spatial * BLOCKS_PER_CHUNK`. The mask-extract still works
because the pointer is encoded the same way. **No change at `:521`**.

Same for voxel descent at `:545-554`: `voxel_base_pair` extracted from
`cur_node & 0x3FFF_FFFF` is the spatial voxel base, which the renderer
also extracts from the same field. **No change.**

So `ray_traversal`'s only real change is the chunk_idx derivation at the
top.

### 4.5 `WorldData::residency_window` — new field

To make `ray_traversal` and the W2 fix reach the live `WindowedSlotMap`
without changing every call site to thread a `Res<Residency>` through, add
a clone of the window to `WorldData` on every Update tick where the
residency changes. Concrete choice for the impl:

- Option A: add `pub residency_window: Option<WindowedSlotMap>` to
  `WorldData` (`data.rs:67-94`) and have a new Update system mirror
  `Residency::window` into it each frame (similar pattern to
  `extract_world_changes` reading from main-world).
- Option B: change `ray_traversal` to take `residency: Option<&Residency>`
  as a parameter, and rely on callers (the editor mouse-pick system) to
  hold the resource.

**Chosen: Option B.** `ray_traversal` is called from Bevy systems that
already have access to `Res<Residency>`; passing it as an argument keeps
`WorldData` from carrying a 2 KiB / frame stale clone of the window. The
audit's reuse-bias prefers passing existing resources over duplicating
state.

`set_voxels_batch` and `set_voxel` adopt the same shape (already in §§ 2,
3 above).

### 4.6 `build_chunk_edit_window_from_world` (`edit.rs:373-426`)

This helper reads from `chunks_cpu / blocks_cpu / voxels_cpu` to
reconstruct a 2048-u32 edit window for a chunk. Today it's called with
`chunk_idx: usize` (a flat index). Under the new design the caller
computes `chunk_idx_spatial` via `streaming_chunk_index` and passes that;
the helper's body remains structurally identical — it reads
`chunks_cpu[chunk_idx]` (now spatial), follows the embedded block-pointer
(spatial), follows voxel pointers (spatial). All reads from the new spatial
positions, all writes at the new spatial positions (via the audited-clean
`apply_block_edit_cpu` and `apply_voxel_edit_cpu` at `edit.rs:91-177`).

**`apply_block_edit_cpu` and `apply_voxel_edit_cpu` need no change.**
Audit § 1 last row confirmed they're address-agnostic. Re-verified at
`edit.rs:91-125` and `:135-177`: both take a `pointer: u32` and write at
`blocks[pointer..pointer + 64]` / `voxels[pointer..pointer + 32]`. The
caller (now passing a spatial pointer) determines where the write lands.

---

## 5. `set_chunks_uniform_batch` (audit borderline #3)

`data.rs:1099-1161`. Verification § 5 + § 7 ninth bullet confirmed: the
**chunks-side IS routed through `apply_chunk_change`** on the GPU, which
calls `streaming_chunk_index_wc` at `world_change.wgsl:505` — so the GPU
write goes to the right spatial slot. The bug at this site is purely the
**CPU mirror layout** at `:1117-1119` (`ci = flat_chunk_index`), which
indexes the flat layout — wrong for spatial reads under streaming.

Under the chosen mirror layout (slot-major spatial), this site needs:

```rust
// data.rs:1117-1119 — REPLACES the flat-index computation.
let chunk_idx_spatial = match streaming {
    Some(r) => match crate::streaming::chunk_index::streaming_chunk_index(
        chunk_pos, &r.window, UVec3::new(sx, sy, sz)) {
        Some(idx) if idx != crate::streaming::chunk_index::EMPTY_SLOT_IDX => idx as usize,
        _ => continue,
    },
    None => (chunk_pos[0] + chunk_pos[1] * sx + chunk_pos[2] * sx * sy) as usize,
};
if chunk_idx_spatial >= self.chunks_cpu.len() {
    let needed = chunk_idx_spatial + 1;
    self.chunks_cpu.resize(needed, 0);
}
// [old_state read; new_state derivation unchanged]
self.chunks_cpu[chunk_idx_spatial] = new_state;
```

The function's signature gains `residency: Option<&Residency>`; cascade
through `editor::tools::sphere_brush` / `cube_brush` as in § 2.6.

---

## 6. The new e2e edit-gate

### 6.1 Gate name

**`streaming-edit`** (kebab-case CLI flag), `Gate::StreamingEdit` enum
variant, `streaming_edit_mode` AppArgs field, module
`crates/bevy_naadf/src/e2e/streaming_edit.rs`.

Rationale: "visual" is misleading because the load-bearing assertion is
content-decode, not pixel-diff. "content-decode" is too long. "streaming-edit"
is concise, mirrors the existing kebab-case pattern (`streaming-window`,
`streaming-aadf-parity`, `streaming-cold-start`), and the audit § 1 row
14 used the same kebab base.

### 6.2 CLI / AppArgs wiring

| File | Edit |
|---|---|
| `crates/bevy_naadf/src/cli.rs:397-499` (`enum Gate`) | Add `StreamingEdit,` variant after `StreamingColdStart,` (so the rustdoc anchor stays grouped with other streaming-* gates). |
| `crates/bevy_naadf/src/cli.rs:278-369` (`apply_gate_defaults`) | Add match arm `Gate::StreamingEdit => { crate::e2e::streaming_edit::apply_streaming_edit_defaults(args); }`. |
| `crates/bevy_naadf/src/cli.rs:505-537` (`as_kebab_str`) | Add `Gate::StreamingEdit => "streaming-edit",`. |
| `crates/bevy_naadf/src/lib.rs` (AppArgs, near `:494` after `streaming_aadf_parity_mode`) | Add `pub streaming_edit_mode: bool,` field. Default `false`. |
| `crates/bevy_naadf/src/bin/e2e_render.rs:126-189` (post-App validator match) | Add arm `Some(Gate::StreamingEdit) => { match crate::e2e::streaming_edit::assert_streaming_edit() { … } }`. |
| `crates/bevy_naadf/src/e2e/mod.rs` (module list near top) | `pub mod streaming_edit;`. |
| `crates/bevy_naadf/src/e2e/mod.rs:208-403` (`add_e2e_systems`) | Wire two systems: `streaming_edit::request_pre_brush_snapshot` (Update; runs `.after(streaming_window::pin_streaming_window_camera)` like `streaming_aadf_parity::request_snapshot_after_walk` at `:291-292`); `streaming_edit::apply_brush_and_request_post_snapshot` (Update; same ordering). |

### 6.3 Defaults overlay

```rust
// crates/bevy_naadf/src/e2e/streaming_edit.rs

pub fn apply_streaming_edit_defaults(args: &mut crate::AppArgs) {
    // Layer on streaming-window's defaults (preset install, residency,
    // camera-pin, walk infra). Mirror `apply_streaming_aadf_parity_defaults`
    // at `streaming_aadf_parity.rs:116-124`.
    super::streaming_window::apply_streaming_window_defaults(args);
    args.streaming_edit_mode = true;
    // Critical: do NOT promote the camera to walk. The cold-start gate
    // takes the same approach (`streaming_cold_start.rs:95-117` § comments
    // at :100-107): we keep `streaming_window_mode = true` so the
    // pin-camera system runs in its "pre-walk" arm and anchors the
    // camera at the spawn pose (the centre of the (16, 2, 16) window).
    // The brush coord is then a known-resident world voxel.

    // Reset the parity gate's snapshot latches — we reuse its readback
    // infra verbatim and extend it with blocks/voxels snapshots
    // (`streaming_aadf_parity.rs:81-90` `reset_parity_latches`).
    super::streaming_aadf_parity::reset_parity_latches();
    super::streaming_edit::reset_edit_snapshot_latches();

    println!(
        "e2e_render --gate streaming-edit: layered on streaming-window \
         preset install; cold-start drain = {STREAMING_EDIT_WARMUP_FRAMES} \
         frames; brush coord = world centre voxel; content-decode assertion \
         will fail if the brush's GPU bytes don't match the brush's intent."
    );
}
```

### 6.4 Boot path / brush coord

Constants:

```rust
/// Cold-start drain — same shape as `streaming-cold-start`'s 200 frames
/// (`streaming_cold_start.rs:75`). Drains the 128-frame all-slots-bound
/// cold-start + WGSL pipeline compile + WorldGpu Frame-0 race.
pub const STREAMING_EDIT_WARMUP_FRAMES: u32 = 200;

/// Wait between brush dispatch and post-edit snapshot. The W2 GPU
/// `apply_*_change` dispatch fires in the same frame as
/// `extract_world_changes` drains the batch; the renderer reads next
/// frame. 4 frames is comfortably past propagation + GI/TAA settle.
pub const STREAMING_EDIT_POST_BRUSH_DRAIN: u32 = 16;

/// Brush type — sphere, place (not erase). Radius 6 voxels covers
/// ~1.5 chunks of voxels — large enough that AT LEAST one mixed block
/// gets emitted (avoiding the all-uniform optimisation that
/// `set_voxels_batch` does at `:914-918`).
pub const STREAMING_EDIT_BRUSH_RADIUS: f32 = 6.0;
pub const STREAMING_EDIT_BRUSH_TYPE: u16 = 1;  // first non-empty palette entry
```

Brush coord: world centre voxel == `(2048, sea_level + 32, 2048)` per
the streaming preset's `install_procedural_streaming_world`
(`voxel/grid.rs:211-215`); the camera-spawn segment is `(8, 1, 8)` per
`streaming_cold_start.rs:160-165`. The brush is placed inside this
camera-row segment, so the brush touches resident chunks — `streaming_chunk_index`
returns `Some(idx)`, no page-fault.

### 6.5 Capture timing

The gate runs through the Oasis driver state machine (driver phases
`OasisWarmup → OasisShootBefore → OasisDrainBefore → OasisApplyEdit →
OasisWaitPostEdit → OasisShootAfter → OasisDrainAfter → OasisAssert` —
same path the cold-start and oasis-edit-visual gates use). Mapping:

- **OasisWarmup**: 120 frames default (`oasis_edit_visual.rs:113`). Replaced
  with `STREAMING_EDIT_WARMUP_FRAMES = 200` via per-gate override (mirrors
  `STREAMING_COLD_START_WARMUP_FRAMES`).
- **OasisShootBefore**: pre-brush framebuffer capture (PNG diagnostic).
  Also trigger `request_snapshot()` (reuse
  `streaming_aadf_parity::request_snapshot()` at `streaming_aadf_parity.rs:95-100`).
  But for blocks/voxels we need NEW latches — see § 6.6.
- **OasisDrainBefore**: 16 frames (`oasis_edit_visual.rs:125`). During
  this phase the render-world snapshot fires (see § 6.6 readback).
- **OasisApplyEdit**: invokes the brush. Cold-start variant of
  `apply_erase_brush` at `oasis_edit_visual.rs:264-301` — replaces the
  erase with a place (`VoxelTypeId(1)`, `is_erase = false`) at the world
  centre voxel.
- **OasisWaitPostEdit**: 300 frames default; shrink to
  `STREAMING_EDIT_POST_BRUSH_DRAIN = 16` (we don't need TAA/GI convergence
  for content-decode).
- **OasisShootAfter**: post-brush framebuffer capture + post-brush blocks/voxels
  snapshot request.
- **OasisDrainAfter**: 16 frames; snapshot fires.
- **OasisAssert**: runs `assert_streaming_edit()` (post-App from
  `e2e_render.rs:126-189` per audit § 4 row 3).

### 6.6 Readback extension

`crates/bevy_naadf/src/e2e/streaming_aadf_parity.rs:71-76` currently
declares two latches:

```rust
static CHUNKS_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);
static INDIRECTION_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);
```

We **add four new latches** in the new `streaming_edit.rs` module (not
extending parity.rs to keep ownership cleanly per-gate):

```rust
static EDIT_PRE_BLOCKS_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);
static EDIT_PRE_VOXELS_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);
static EDIT_POST_BLOCKS_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);
static EDIT_POST_VOXELS_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);
// Chunks + indirection at post-edit. The pre-edit chunk/indir is the same
// as the cold-start steady state; we only snapshot once.
static EDIT_POST_CHUNKS_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);
static EDIT_POST_INDIRECTION_SNAPSHOT: Mutex<Option<Vec<u32>>> = Mutex::new(None);
```

The render-world readback system is **a new sibling** of
`render_world_chunks_readback` (parity.rs:155-279), defined in
`streaming_edit.rs`. It is wired in `add_e2e_systems` similarly to:

```rust
// e2e/mod.rs in the RenderApp sub-app at :397-401 — ADD alongside the
// parity readback:
render_app.add_systems(
    Render,
    streaming_edit::render_world_blocks_voxels_readback
        .after(RenderSystems::Render),
);
```

The readback body mirrors `render_world_chunks_readback` (mind the
buffer sizes: `world_gpu.blocks.buffer()` is `chunk_count * 64 * 4 B`;
`world_gpu.voxels.buffer()` ditto). For the streaming preset
`chunk_count = 2_097_152` so each buffer is **512 MiB**. A full readback
of two 512 MiB buffers is ~3 s under wgpu's `device.poll(PollType::wait_indefinitely())`
on typical desktop GPUs — acceptable for a one-shot e2e gate, but worth
mentioning to the impl agent in case it surprises them. The gate's
wall-clock budget should be ≥ 600 s to absorb this.

Per `feedback-e2e-gates-must-fail-fast` from global memory, **wrap the
gate invocation** at the orchestrator's command line in `timeout 900s`.

### 6.7 Content-decode assertion

The post-App `assert_streaming_edit()` reads the six snapshots, decodes
the spatial address for the brush coord, and asserts the bytes match the
brush's intent.

```rust
pub fn assert_streaming_edit() -> Result<String, String> {
    let pre_blocks  = take_edit_pre_blocks_snapshot().ok_or("pre-blocks snapshot missing")?;
    let pre_voxels  = take_edit_pre_voxels_snapshot().ok_or("pre-voxels snapshot missing")?;
    let post_blocks = take_edit_post_blocks_snapshot().ok_or("post-blocks snapshot missing")?;
    let post_voxels = take_edit_post_voxels_snapshot().ok_or("post-voxels snapshot missing")?;
    let post_chunks = take_edit_post_chunks_snapshot().ok_or("post-chunks snapshot missing")?;
    let post_indir  = take_edit_post_indirection_snapshot().ok_or("post-indir snapshot missing")?;

    // Brush coord — fixed for the gate, world voxel.
    let brush_world_voxel = [2048u32, /*sea_level*/ 256 + 32, 2048];

    // Decode spatial address via the CPU resolver (using a synthetic
    // WindowedSlotMap built from the captured indirection table — we
    // can't get to the live Residency post-App, but we have the snapshot).
    //
    // Simpler: replicate the algorithm inline against the captured
    // indirection buffer + WORLD_SIZE_IN_SEGMENTS, mirroring
    // `streaming_aadf_parity.rs:321-338` `chunk_idx_via_indirection`.
    let chunk_pos = [
        brush_world_voxel[0] / 16,  // = 128
        brush_world_voxel[1] / 16,  // = 18 for sea_level=256
        brush_world_voxel[2] / 16,  // = 128
    ];
    let chunks_per_seg = 16u32;
    let seg_local = [
        chunk_pos[0] / chunks_per_seg,  // = 8
        chunk_pos[1] / chunks_per_seg,  // = 1
        chunk_pos[2] / chunks_per_seg,  // = 8
    ];
    let chunk_in_seg = [
        chunk_pos[0] % chunks_per_seg,  // = 0
        chunk_pos[1] % chunks_per_seg,  // = 2
        chunk_pos[2] % chunks_per_seg,  // = 0
    ];
    let pack = seg_local[0] + seg_local[1] * 16 + seg_local[2] * 16 * 2;  // = 8 + 16 + 256 = 280
    let slot = post_indir[pack as usize];
    if slot == u32::MAX {
        return Err(format!(
            "streaming-edit gate FAIL — brush coord {brush_world_voxel:?} \
             (chunk_pos {chunk_pos:?}, seg_local {seg_local:?}) is in a \
             NON-RESIDENT segment (slot=EMPTY_SLOT). The cold-start drain \
             didn't admit the camera-row segment in time."
        ));
    }
    let chunk_in_seg_idx = chunk_in_seg[0]
        + chunk_in_seg[1] * chunks_per_seg
        + chunk_in_seg[2] * chunks_per_seg * chunks_per_seg;  // = 0 + 32 + 0 = 32
    let chunk_idx_spatial = slot * 4096 + chunk_in_seg_idx;

    // Pick the centre voxel of the brush — at the brush's world centre voxel,
    // the block_in_chunk is `(brush_world_voxel % 16) / 4`; the voxel_in_block
    // is `brush_world_voxel % 4`.
    let block_in_chunk = [
        (brush_world_voxel[0] % 16) / 4,  // = 0
        (brush_world_voxel[1] % 16) / 4,  // = 2 (for y=288 % 16 == 0 → 0; verify with brush.y)
        (brush_world_voxel[2] % 16) / 4,  // = 0
    ];
    let block_pos_flat = block_in_chunk[0] + block_in_chunk[1] * 4 + block_in_chunk[2] * 16;
    let voxel_in_block = [
        brush_world_voxel[0] % 4,
        brush_world_voxel[1] % 4,
        brush_world_voxel[2] % 4,
    ];
    let voxel_index_in_block = voxel_in_block[0]
        + voxel_in_block[1] * 4
        + voxel_in_block[2] * 16;
    let voxel_pair = voxel_index_in_block / 2;

    // Spatial addresses (R26 Option E):
    let block_spatial = chunk_idx_spatial * crate::BLOCKS_PER_CHUNK + block_pos_flat;
    let voxel_spatial = chunk_idx_spatial * crate::VOXEL_U32S_PER_CHUNK_BUDGETED
        + block_pos_flat * crate::VOXEL_U32S_PER_BLOCK
        + voxel_pair;

    // ---- Decode the block at block_spatial ----------------------------
    if block_spatial as usize >= post_blocks.len() {
        return Err(format!(
            "streaming-edit gate FAIL — block_spatial {block_spatial} OOB \
             (post_blocks.len() = {})", post_blocks.len()
        ));
    }
    let block_word = post_blocks[block_spatial as usize];
    let block_state = block_word >> 30;
    // Expected post-place: the block is either CHILD (state=2) with a
    // voxel pointer pointing into post_voxels, OR — if the brush placed
    // uniform-full content — UNIFORM_FULL (state=1) with `(block_word &
    // 0x7FFF) == STREAMING_EDIT_BRUSH_TYPE`. A place brush at the centre
    // is overwhelmingly likely to produce a mixed block (sphere boundary
    // intersects the 4³ block).
    //
    // The pre-edit block at that address was UNIFORM_EMPTY (state=0) — the
    // streaming world above sea_level is empty terrain. So state must
    // have CHANGED from 0 to non-0.
    let pre_block_word = post_blocks.get(0)
        .map(|_| pre_blocks.get(block_spatial as usize).copied().unwrap_or(0))
        .unwrap_or(0);
    let pre_block_state = pre_block_word >> 30;
    if pre_block_state == block_state {
        return Err(format!(
            "streaming-edit gate FAIL — block at spatial address \
             {block_spatial} did NOT change state across the brush (pre \
             state = {pre_block_state}, post state = {block_state}, post \
             word = {block_word:#010x}). This is the W2 regression: \
             the CPU edit path wrote to the WRONG address; the renderer \
             reads here and sees the unchanged pre-edit content. \
             Brush coord {brush_world_voxel:?} → chunk_pos {chunk_pos:?} \
             → slot {slot} → chunk_idx_spatial {chunk_idx_spatial} → \
             block_spatial {block_spatial}."
        ));
    }

    // ---- Decode the voxel at voxel_spatial (if block is CHILD) --------
    let mut voxel_report = String::new();
    if block_state == 2 {
        // CHILD — descend.
        if voxel_spatial as usize >= post_voxels.len() {
            return Err(format!(
                "streaming-edit gate FAIL — voxel_spatial {voxel_spatial} \
                 OOB (post_voxels.len() = {})", post_voxels.len()
            ));
        }
        let voxel_pair_u32 = post_voxels[voxel_spatial as usize];
        let is_high = (voxel_index_in_block & 1) == 1;
        let voxel_half = if is_high {
            (voxel_pair_u32 >> 16) & 0xFFFF
        } else {
            voxel_pair_u32 & 0xFFFF
        };
        let voxel_full_flag = (voxel_half & 0x8000) != 0;
        let voxel_payload = voxel_half & 0x7FFF;
        if !voxel_full_flag || voxel_payload as u16 != STREAMING_EDIT_BRUSH_TYPE {
            return Err(format!(
                "streaming-edit gate FAIL — decoded voxel at spatial \
                 address {voxel_spatial} (block_spatial {block_spatial}, \
                 voxel_pair_u32 {voxel_pair_u32:#010x}, voxel_half \
                 {voxel_half:#06x}) is NOT the placed brush type. \
                 Expected full_flag=1 + payload={STREAMING_EDIT_BRUSH_TYPE}; \
                 got full_flag={voxel_full_flag} + payload={voxel_payload}. \
                 This is the W2 regression: the voxel write either went \
                 to the wrong address or the wrong content."
            ));
        }
        voxel_report = format!(
            "voxel at spatial {voxel_spatial} = full payload {voxel_payload} \
             (matches brush)"
        );
    } else if block_state == 1 {
        // UNIFORM_FULL — block-level brush content.
        let block_payload = block_word & 0x7FFF;
        if block_payload as u16 != STREAMING_EDIT_BRUSH_TYPE {
            return Err(format!(
                "streaming-edit gate FAIL — uniform-full block at spatial \
                 address {block_spatial} (word {block_word:#010x}, payload \
                 {block_payload}) is NOT the placed brush type. Expected \
                 {STREAMING_EDIT_BRUSH_TYPE}; got {block_payload}."
            ));
        }
        voxel_report = format!(
            "uniform-full block at spatial {block_spatial} = payload {block_payload}"
        );
    }

    Ok(format!(
        "streaming-edit gate PASS — block state {pre_block_state}→{block_state} \
         at spatial address {block_spatial} (chunk_idx_spatial \
         {chunk_idx_spatial}, slot {slot}, block_pos_flat {block_pos_flat}); \
         {voxel_report}."
    ))
}
```

The body is verbose by design — the impl-gate dispatch's success criterion
is that this produces a **clear, file-localised FAIL message** pre-fix
and a clean PASS post-fix.

### 6.8 Diagnostic PNG captures

Save before / after framebuffers to `target/e2e-screenshots/streaming-edit-w2/`
following the `oasis_edit_visual` pattern (`oasis_edit_visual.rs:466-479`,
`save_oasis_screenshot`). Paths:

- `target/e2e-screenshots/streaming-edit-w2/streaming_edit_before.png`
- `target/e2e-screenshots/streaming-edit-w2/streaming_edit_after.png`

These are diagnostic only; the gate's PASS/FAIL is purely the content-decode
assertion.

---

## 7. The `cpu_and_wgsl_chunk_index_agree` unit test

Add as part of this orchestration. It's cheap (~50 lines) and pins the
contract that the next CG-bug-hunt agent will need.

Location: `crates/bevy_naadf/src/streaming/chunk_index.rs` inside a
`#[cfg(test)] mod tests`. Body: construct a fixed `WindowedSlotMap`,
allocate-bind a few segments, pick a few chunk_pos values, compute
`streaming_chunk_index` in Rust, recompute the same algorithm verbatim
against the indirection_buffer the WGSL would read, assert equality.

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::streaming::{WorldSegmentPos, WindowedSlotMap};
    use bevy::math::{IVec3, UVec3};

    /// Pin the CPU `streaming_chunk_index` against a verbatim re-impl of
    /// `world_change.wgsl:143-169` `streaming_chunk_index_wc`. Catches
    /// future drift between the four WGSL copies and the Rust SSoT.
    #[test]
    fn cpu_and_wgsl_chunk_index_agree() {
        let mut window = WindowedSlotMap::new(UVec3::new(16, 2, 16));
        for x in 0..8 {
            window.allocate_and_bind(WorldSegmentPos(IVec3::new(x, 0, 0))).unwrap();
        }
        let target = WorldSegmentPos(IVec3::new(2, 1, 3));
        let (slot, _) = window.allocate_and_bind(target).unwrap();
        assert!(slot.0 > 0);

        // Verbatim WGSL algorithm (from world_change.wgsl:143-169).
        let wgsl = |chunk_pos: [u32; 3], indir: &[u32], size: UVec3| -> Option<u32> {
            if indir.len() <= 1 {
                return Some(chunk_pos[0] + chunk_pos[1] * size.x + chunk_pos[2] * size.x * size.y);
            }
            let cs = 16u32;
            let sl = [chunk_pos[0] / cs, chunk_pos[1] / cs, chunk_pos[2] / cs];
            let ci = [chunk_pos[0] % cs, chunk_pos[1] % cs, chunk_pos[2] % cs];
            let pack = sl[0] + sl[1] * 16 + sl[2] * 32;
            let slot = indir[pack as usize];
            if slot == u32::MAX { return None; }
            let ci_idx = ci[0] + ci[1] * cs + ci[2] * cs * cs;
            Some(slot * 4096 + ci_idx)
        };

        // Sweep a handful of chunk_pos inside the bound segments.
        for chunk_pos in [[40, 16, 56], [33, 24, 60], [37, 17, 49]] {
            let cpu = streaming_chunk_index(chunk_pos, &window, UVec3::new(256, 32, 256));
            let wgsl_result = wgsl(chunk_pos, window.indirection_buffer(), UVec3::new(256, 32, 256));
            assert_eq!(cpu, wgsl_result, "CPU/WGSL disagree at chunk_pos {chunk_pos:?}");
        }
    }
}
```

---

## 8. File-by-file touch list

Order: the impl-fix dispatch processes these top-to-bottom. Files higher in
the list have no dependencies on files lower in the list (other than what's
flagged).

1. **`crates/bevy_naadf/src/lib.rs`** — add `flatten_index_u32` after
   `:316` (the R26 const block). New `pub const fn`. No deps.

2. **`crates/bevy_naadf/src/streaming/chunk_index.rs`** — new file.
   Implements `streaming_chunk_index`, `EMPTY_SLOT_IDX`, and the unit
   test from § 7. Depends on `lib.rs`'s `CHUNKS_PER_SLOT` const +
   `WindowedSlotMap` API.

3. **`crates/bevy_naadf/src/streaming/mod.rs`** — add
   `pub mod chunk_index;`. Re-export `streaming_chunk_index` and
   `EMPTY_SLOT_IDX` at the module root (`pub use chunk_index::*;` is too
   broad; explicit re-exports preferred).

4. **`crates/bevy_naadf/src/aadf/block_hash.rs:154-193, 341-354`** —
   rewrite `add_block` and `alloc_voxel_slot` signatures per § 2.4.
   `add_block`'s call to `alloc_voxel_slot` at `:167` forwards the new
   `spatial_ptr` param. The dedup-hit branch at `:177-185` continues to
   return `entry.voxels_pointer` (the previously-registered spatial ptr);
   this is correct for non-streaming where the caller will continue to
   call `add_block` and the dedup catches identical-content blocks.

5. **`crates/bevy_naadf/src/aadf/edit.rs:250-338`** — replace
   `process_edit_batch` per § 3.1. New signature (closure resolver in
   place of cursors). Return type collapses to `EditBatch`.

6. **`crates/bevy_naadf/src/world/data.rs:721-1080`** — replace
   `set_voxels_batch`'s pointer derivation per § 2.5. Signature gains
   `residency: Option<&Residency>` parameter.

7. **`crates/bevy_naadf/src/world/data.rs:1099-1161`** — replace
   `set_chunks_uniform_batch`'s `ci` derivation per § 5. Signature gains
   `residency: Option<&Residency>`.

8. **`crates/bevy_naadf/src/world/data.rs:235-398`** — replace
   `set_voxel`'s cursor capture + `process_edit_batch` call per § 3.2.
   Signature gains `residency: Option<&Residency>`. Also patch the
   post-`process_edit_batch` append loops to write at spatial offsets
   instead of at cursor offsets (§ 3.2 last paragraph).

9. **`crates/bevy_naadf/src/world/data.rs:1181-…`**
   (`set_voxels_batch_oracle`) — same shape as `set_voxel` (§ 3.3). The
   `--edit-mode` validator at `construction/mod.rs:8686-…` continues to
   call this; the spatial-resolver should pass `None` for residency on
   non-streaming test paths.

10. **`crates/bevy_naadf/src/world/data.rs:429-…`** — update
    `ray_traversal` per § 4.4. Signature gains `residency: Option<&Residency>`.

11. **`crates/bevy_naadf/src/world/data.rs:1733-1893`** — the
    verification's regression test. **Updates** to use the new spatial
    helpers (the test currently inlines the WGSL algorithm; after lifting
    `streaming_chunk_index` into Rust, the test can call it directly).
    Re-verify the test PASSES post-fix (the assertion remains "CPU
    change-pointer equals renderer spatial address"; the CPU side now
    computes via `streaming_chunk_index`).

12. **`crates/bevy_naadf/src/editor/tools.rs`** at the brush call sites
    (`:160, 222, 285` per audit; verified at `:281-286` for the
    `sphere_brush` mixed-chunk branch). Each brush function gains a
    `residency: Option<&Residency>` parameter; the function forwards to
    `set_voxels_batch` and `set_chunks_uniform_batch`. **Verify the
    `editor::mod::apply_edit_tool` system at `editor/mod.rs:135-…`
    actually takes `Option<Res<Residency>>` as a SystemParam**; if not,
    add it.

13. **`crates/bevy_naadf/src/editor/mod.rs:135-…`** — the system that
    invokes the brushes. Add `Option<Res<Residency>>` to the system
    signature. Plumb through to the brush calls at `:266-270` (verified
    in `e2e/oasis_edit_visual.rs:198-202` — same call shape exists in
    `apply_edit_tool`).

14. **`crates/bevy_naadf/src/render/construction/mod.rs:997-1141`** —
    no functional change for the current `.vox` install path. Add a
    documentation comment at `:1017` noting that under streaming the
    populator never fires (the audit / verification trace's reasoning).
    Optionally: instead of `model_data.is_none() ⇒ short-circuit`, add a
    second predicate that surfaces "under streaming the populator
    intentionally doesn't run" via a log line, so the next investigator
    sees it. **No functional change; just a comment.**

15. **`crates/bevy_naadf/src/e2e/streaming_aadf_parity.rs:321-338`**
    (`chunk_idx_via_indirection`) — DELETE the local copy, replace with a
    call into `streaming::chunk_index::streaming_chunk_index`. (Even
    though it's `#[cfg(test)]`, lifting it into the shared module is the
    audit's recommended SSoT collapse.)

16. **`crates/bevy_naadf/src/e2e/streaming_edit.rs`** — new file. Body
    per § 6 above (`apply_streaming_edit_defaults`,
    `request_pre_brush_snapshot`, `apply_brush_and_request_post_snapshot`,
    `render_world_blocks_voxels_readback`, `reset_edit_snapshot_latches`,
    `assert_streaming_edit`, plus the six static latches).

17. **`crates/bevy_naadf/src/e2e/mod.rs`** — add `pub mod
    streaming_edit;` near the other gate modules; wire two Update systems
    + one RenderApp Render-schedule system per § 6.2.

18. **`crates/bevy_naadf/src/cli.rs`** — add `Gate::StreamingEdit`
    variant + the two match-arm rows per § 6.2.

19. **`crates/bevy_naadf/src/lib.rs`** — add
    `pub streaming_edit_mode: bool,` field to AppArgs near `:494`. Default
    `false`. Re-export `streaming_edit_mode` in the `AppArgs::default()`
    impl.

20. **`crates/bevy_naadf/src/bin/e2e_render.rs:126-189`** — add post-App
    match arm `Some(Gate::StreamingEdit) => …` invoking
    `streaming_edit::assert_streaming_edit()`.

**No file outside this list is touched** (besides the comment-only change
at item 14). Notably **NOT touched**:

- `crates/bevy_naadf/src/assets/shaders/*.wgsl` — all four shader files
  remain R26-clean. The fix is entirely CPU-side. Verified at § 0.
- `crates/bevy_naadf/src/streaming/windowed_slot_map.rs` — read-only
  consumer.
- `crates/bevy_naadf/src/streaming/residency.rs` — read-only consumer.
- `crates/bevy_naadf/src/render/prepare.rs` — buffer sizing is already
  R26-correct (`:382-395`).

---

## 9. Sequence of operations across the two impl dispatches

### impl-gate (gate authoring + pre-fix capture)

**Touches:** ONLY items 16–20 from § 8 (the gate + CLI wiring). **Does NOT
touch** items 1–15 (the fix).

Success criteria:
- `cargo build --workspace` green.
- `cargo test --workspace --lib` green (no fix yet → the verification's
  test still FAILS; impl-gate doesn't include item 11 from § 8). **The
  pre-existing `w2_cpu_change_pointer_matches_renderer_spatial_address_under_streaming`
  test failure at `world/data.rs:1733-1893` is expected and load-bearing
  for impl-gate** — its FAIL output is the canonical "the bug is here"
  signal.
- `timeout 900s cargo run --release --bin e2e_render -- --gate
  streaming-edit` runs to completion, captures pre- and post-brush
  PNG diagnostics, and the post-App assertion FAILs with a
  content-decode error (the bug is unfixed, so the GPU bytes at
  block_spatial don't show the brush). The FAIL must be in the
  "block state didn't change pre→post" branch or the "voxel half is
  wrong content" branch of `assert_streaming_edit` (§ 6.7). If it FAILs
  with an OOB error or a missing-snapshot error, that's a gate bug, not
  a content-decode signal.
- The orchestrator + user verify the PNGs show the streaming preset
  rendering correctly (terrain visible, brush coord in the camera frame)
  and the FAIL message names a concrete block_spatial address. This is
  the user-verification step before impl-fix proceeds.

### impl-fix (W2 fix application)

**Touches:** items 1–15 from § 8 (the fix). **Does NOT touch** items
16–20 (the gate already exists from impl-gate).

Success criteria:
- `cargo build --workspace` green.
- `cargo test --workspace --lib` green. The previously-failing test at
  `data.rs:1733-1893` now PASSes (item 11 updated it to use
  `streaming_chunk_index` from item 2).
- `timeout 900s cargo run --release --bin e2e_render -- --gate
  streaming-edit` PASSes (content-decode succeeds — the GPU bytes at
  block_spatial match the brush's intent).
- `timeout 900s cargo run --release --bin e2e_render -- --gate
  farlands-walkback` PASSes 7/7 hard-required SSIM, **three consecutive
  runs**. Per `01-context.md` § 5 forbidden-move #2 + the global memory
  `feedback-multiple-runs-rule-out-false-positives`, three consecutive
  runs are mandatory.
- The impl agent's deliverable log (`05-impl-fix.md`) carries verbatim
  full output of each gate run — per `01-context.md` § 5 forbidden-move
  #12.

The orchestrator's commit sub-agent commits between dispatches per the
delegate skill's gate-keeping discipline.

---

## 10. Decisions & rejected alternatives

Each entry: what was chosen, what was rejected, why, and what new fact
would flip the call.

### 10.1 CPU mirror layout — chosen (i), rejected (ii) (iii)

**Chosen (i):** keep `Vec<u32>` flat type, but writes go at *spatial*
offsets (slot-major). The vec grows sparsely.

**Rejected (ii):** keep flat-coord writes, add a separate slot-index
resolver on top, swap CPU readers to use it. Rejected because two
addressing schemes in the same buffer is the IoC violation the audit's
§ 6 first bullet warned about — exactly the smell the verification's
§ 7 second-to-last bullet named as foundation rot. Adding a translator
layer doubles the cognitive load on every CPU mirror reader; spatial-write
+ spatial-read is the one-addressing-scheme answer.

**Rejected (iii):** drop the CPU mirror entirely, force `ray_traversal`
to do its own page-table lookup against captured indirection. Rejected
because:
- The CPU mirror is still load-bearing on non-streaming (`.vox` install,
  default test grid) — `populate_cpu_mirror_from_gpu_producer` is the
  bridge between W5 GPU producer and editor mouse-pick.
- Removing the mirror would force the editor mouse-pick to do GPU
  readback per click — expensive, doesn't match the C# `RayTraversal`
  CPU-only semantic.
- Out of scope per `01-context.md` § 5 forbidden-move #9 (user approved
  "include CPU mirror layout", which means fix the layout — not
  delete it).

**Flipping fact for (iii):** if it turns out the editor mouse-pick is
the only CPU consumer of the mirror AND streaming editor usage is the
load-bearing case, dropping the mirror entirely + doing GPU readback on
mouse-pick would be cleaner. That's a future call — `01-context.md`'s
scope doesn't ask for it.

**Flipping fact for (ii):** if RAM growth from sparse-spatial writes
becomes a real problem (every edit touches a new spatial slot; the vec
grows over a session) the cleaner answer becomes (iii) or a chunked
allocator. Not load-bearing for this orchestration's success criteria.

### 10.2 `BlockHashingHandler` fate — chosen (a), rejected (b)

**Chosen (a):** drop dedup on streaming; keep dedup on non-streaming
(content-keyed hashmap is preserved for legacy paths' faithfulness to
C#). `alloc_voxel_slot` signature takes a `spatial_ptr` param.

**Rejected (b):** keep dedup on both streaming and non-streaming, but
re-key the hashmap so a dedup hit returns the canonical spatial pointer
for the requesting chunk (essentially: hashing `(chunk_pos, voxel_pairs)`
instead of just `voxel_pairs`). Rejected because:
- The "dedup" then degenerates to a per-chunk-position write-cache —
  identical content in different chunks no longer shares storage.
- Audit § 5 first-bullet observation: "Two chunks with identical voxel
  content MUST store that content at different spatial addresses."
  Dedup's whole purpose evaporates.
- Adds a per-edit-call hashmap probe with no upside.

**Flipping fact for (b):** if a profiler shows the streaming hot-path
spends significant time in `voxels_cpu[…].copy_from_slice` and a write
cache would short-circuit redundant writes. Not anticipated for the
streaming preset's brush rates.

### 10.3 `process_edit_batch` signature — chosen replacement, rejected extension

**Chosen:** replace with a closure-resolver signature. Single source of
truth for chunk_idx derivation.

**Rejected:** extend with a new `spatial` argument while keeping the old
cursor arguments. Rejected because:
- The dual-form API leaves a footgun ("caller forgets the new arg,
  function silently uses cursor math").
- The only callers are `set_voxel` + `set_voxels_batch_oracle` + unit
  tests; the migration cost is bounded.
- The verification's § 5 site-inventory confirms the cursor-emission
  sites are localised; once those are migrated the cursor signature has
  zero callers.

### 10.4 Resolver lifting strategy — chosen new module, rejected `pub use`

**Chosen:** new file `streaming/chunk_index.rs` containing the resolver;
re-exported from `streaming::mod`. The existing copy at
`streaming_aadf_parity.rs:321-338` (currently `#[cfg(test)]`) is deleted
in favour of the new module.

**Rejected:** lift the existing function out of `streaming_aadf_parity.rs`
in place, just remove the `#[cfg(test)]`. Rejected because:
- The function as it stands hardcodes the streaming preset's
  `(CHUNKS_X, CHUNKS_Y, CHUNKS_Z)` and `CHUNKS_PER_SEG = 16` as local
  constants (`streaming_aadf_parity.rs:313-316`). It's not a clean
  general primitive; lifting it would carry forward the test-specific
  hardcoding into production code.
- A fresh module with a parametric signature is the cleaner shape.

### 10.5 Gate name — chosen `streaming-edit`, rejected `streaming-edit-content-decode` and `streaming-edit-visual`

**Chosen:** `streaming-edit`.

**Rejected `streaming-edit-content-decode`:** too verbose for a CLI flag;
the existing kebab-case gate names are all 2–3 words (audit § 4 table).

**Rejected `streaming-edit-visual`:** misleading because the load-bearing
assertion is content-decode, not pixel-diff. Audit § 1 row 14 named it
visual; the architect rejects that naming on grounds that the audit's
own § 1 row 12 picks SSIM-or-mean-delta as the metric, but the verified
metric choice (user Q2) is content-decode. The PNG captures are
diagnostic side-effects, not the assertion.

### 10.6 Brush type — chosen place (sphere, type=1), rejected erase

**Chosen:** place brush. Brush type `STREAMING_EDIT_BRUSH_TYPE = 1`
(first non-empty palette entry from `voxel/grid.rs::build_streaming_palette`).

**Rejected: erase brush.** Rejected because the streaming preset's world
**above sea_level is already empty** — `noise_terrain.wgsl` writes
UNIFORM_EMPTY for chunks above the terrain heightmap. An erase brush at
the camera centre voxel (`sea_level + 32`) would erase already-empty
content; the content-decode assertion couldn't distinguish "the brush
fired but landed in empty terrain" from "the brush didn't fire".

A place brush at the same coord forces a state transition from
UNIFORM_EMPTY to either CHILD or UNIFORM_FULL; the assertion at § 6.7
explicitly compares `pre_block_state` to `post_block_state` and FAILs
if they're equal — exactly the "the brush did NOT land" failure mode.

**Flipping fact:** if a future preset has the camera spawn inside
terrain, an erase brush becomes the natural choice. Not load-bearing
now.

### 10.7 Wait-frames — chosen 16, rejected 300

**Chosen:** `STREAMING_EDIT_POST_BRUSH_DRAIN = 16` frames between brush
and post-snapshot.

**Rejected:** match `oasis_edit_visual`'s 300 frames
(`oasis_edit_visual.rs:121`). Rejected because:
- The content-decode metric doesn't need TAA/GI convergence (the
  framebuffer captures are diagnostic only).
- The W2 GPU dispatch fires the same frame as
  `extract_world_changes` drains the batch; the `apply_*_change` writes
  complete in 1 frame. 16 frames is comfortable headroom.
- Shrinking the wait shrinks the gate's wall-clock (a 600 MiB
  blocks+voxels readback at end-of-gate is the dominant cost, not
  frames-of-rendering).

---

## 11. Assumptions made

These are explicit so the impl agents can verify (and the orchestrator
can catch contradictions at the synthesis pause).

1. **`Res<Residency>` is accessible from `editor::apply_edit_tool` and
   the new gate's brush system.** Verified by inspection: `Residency` is
   inserted as a Bevy resource at `voxel/grid.rs:206`
   (`commands.insert_resource(Residency::empty(...))`), and the streaming
   preset is the only one that installs it. Bevy systems can take
   `Option<Res<Residency>>` to handle non-streaming presets uniformly.

2. **`WindowedSlotMap` is `Clone`.** Required by `set_voxel`'s diagnostic
   path which boxes a resolver closure (§ 3.2). I did not Read the
   `Clone` derive; the impl agent verifies. If not, the diagnostic path
   uses a function-pointer-style resolver instead of a closure that
   captures the window — or the brief is wrong and the diagnostic path
   should take `&WindowedSlotMap` directly instead of through a closure.

3. **`Residency::window` field is `pub` (or has a `pub` accessor).** Used
   in §§ 2.5, 3.2, 4.4. The verification dispatch successfully built
   `WindowedSlotMap::new(...)` + `allocate_and_bind(...)` from outside
   `streaming/`, so the API is public; the architect assumes the same
   accessibility holds for `Residency::window`. If `Residency::window` is
   `pub(crate)` only, the brush callers in `editor/` need to invoke a
   wrapper.

4. **GPU buffer sizes accommodate the full slot * 4096 * 64 spatial
   address range on streaming.** Confirmed at `render/prepare.rs:382-395`
   (blocks and voxels both sized `chunk_count * 64`). The streaming
   preset's `chunk_count = 2_097_152 = 512 * 4096`, so addresses up to
   `134_217_728` are all in-bounds. The W2 dispatch's writes via the
   spatial-derived pointer never go OOB.

5. **`populate_cpu_mirror_from_gpu_producer` runs only on the W5 `.vox`
   install path, never on the streaming preset.** Verified at
   `construction/mod.rs:1017-1024` (`model_data.is_none() ⇒ early return`)
   and at `voxel/grid.rs:107-119` (`install_default_*` and
   `install_vox_in_fixed_world` insert `ModelData` indirectly; streaming
   does not). The architect's design assumes this dichotomy holds; if a
   future change adds a streaming-W5-hybrid install path, the populator's
   verbatim flat-vec copy at `:1113-1115` becomes broken (slot-major GPU
   → flat-coord CPU mismatch) and needs the re-layout pass.

6. **The streaming preset's `WORLD_SIZE_IN_CHUNKS = (256, 32, 256)`
   equals `slot_count * chunks_per_slot = 512 * 4096 = 2_097_152`.**
   Verified at `lib.rs:264`. This means the streaming preset is sized
   so that all the world's chunks fit in the resident window — the
   `WindowedSlotMap` slot pool fully maps the world. If a future preset
   has a window smaller than the world, the `streaming_chunk_index`
   resolver's `is_in_window` check (= page-fault) starts to fire on
   edits beyond the window. The design handles this correctly: such
   edits are dropped (audit § 5 borderline) — but it's worth flagging.

7. **The brush's world centre voxel is in a *resident* segment.** Brush
   coord `(2048, 288, 2048)` → chunk_pos `(128, 18, 128)` → seg_local
   `(8, 1, 8)`. The streaming preset's camera spawn is segment
   `(8, 1, 8)` (`streaming_cold_start.rs:160-165`). `pack(8 + 16 +
   256) = 280` is inside the indirection table (capacity 512). After
   `STREAMING_EDIT_WARMUP_FRAMES = 200` frames the cold-start admission
   has bound all 512 slots → segment `(8, 1, 8)` has a non-EMPTY slot
   binding. **If this assumption breaks** (e.g. the admission policy
   re-orders or the warmup-frames count is insufficient), the
   `assert_streaming_edit` FAILs at the "NON-RESIDENT segment" branch
   with a clear diagnostic — see § 6.7.

8. **`apply_block_edit_cpu` and `apply_voxel_edit_cpu` are address-agnostic.**
   Verified at `edit.rs:91-125, 135-177`. Both take a `pointer: u32` and
   write at `blocks[pointer..pointer + 64]` / `voxels[pointer..pointer +
   32]`. The caller (now passing spatial pointers) determines where the
   write lands. **No change needed to either function.**

9. **The 32× over-budget margin in `VOXEL_U32S_PER_CHUNK_BUDGETED = 64`
   covers the brush's actual mixed-block density.** The brush at
   radius 6 touches ~16 voxels-wide of intersect; a 4³ block has 64
   voxels. A sphere boundary inside a single chunk produces at most ~2
   mixed blocks; the budget is `MIXED_BLOCKS_PER_CHUNK_BUDGETED = 2`
   (`lib.rs:315-316`). The brush's mixed-block density fits in the
   budget. If a larger brush (radius ≥ 8) were used, the chunk_calc
   degraded-blocks path might activate; the gate would then fail with
   "block payload != brush type" because the GPU promoted the block to
   UNIFORM_EMPTY. **This is a feature** — the gate would detect the
   budget overrun and the user could investigate.

10. **`Residency` is available in the post-App context for
    `assert_streaming_edit`.** False — by the time `assert_streaming_edit`
    runs (in `e2e_render.rs:126-189` after `app.run()` consumes the App),
    the Bevy world is gone. The assertion can ONLY use snapshots: the
    indirection buffer (`EDIT_POST_INDIRECTION_SNAPSHOT`) carries the
    slot-binding state at snapshot time; the assertion re-derives
    `chunk_idx_spatial` from it. **§ 6.7 already structures the
    assertion this way** — it computes `pack` and indexes the
    captured indirection, not the live `Residency`. The architect double-
    flags this so the impl agent doesn't try to `Res<Residency>::get()`
    inside `assert_streaming_edit`.

---

## 12. Side notes / observations / complaints

Per the binding side-notes contract from global memory's
`code-criticism-smell-driven-escape`. Anything noticed outside the brief's
scope.

### 12.1 The four WGSL `streaming_chunk_index_*` copies are real rot — out of scope

`chunk_calc.wgsl:142`, `world_change.wgsl:143`, `bounds_calc.wgsl:120`,
`world_data.wgsl:166` all implement the same algorithm verbatim. Per
global memory `feedback-ssot-vs-agentic-divergence`, this is canonical
"SSoT divergence" rot. The audit § 6 fourth bullet and verification § 7
fifth bullet both flagged it.

Out of scope per `01-context.md` § 5 forbidden-move #9 (user-approved
scope is CPU change-pointer math + CPU mirror layout). Architect-flag for
the orchestrator: **the next dispatch slot after this orchestration
should collapse those four into a single shareable WGSL function**, with
the Rust `streaming_chunk_index` as the cross-language SSoT verifier.

### 12.2 `BlockHashingHandler` on non-streaming is now a half-dead refcount tracker

After this fix, on non-streaming `BlockHashingHandler::add_block` still
runs but with a caller-supplied spatial pointer. The `voxels_pointer`
field of every hash entry equals the spatial address; the dedup hit
returns the same spatial address that another chunk's lookup would have
computed. **In practice** this dedup almost never fires on a per-chunk
basis (two chunks with byte-identical content at byte-identical
spatial positions are a pathological case — the same chunk overwritten
twice in the same edit batch is the only realistic hit).

The handler's `free_voxel_slots` queue (`block_hash.rs:114, 318`) is
now permanent-dead state (no caller pops from it after this fix). The
audit § 5 first-bullet's "drop dedup entirely" is the cleaner endgame
once non-streaming paths are migrated too. Architect-flag for the
orchestrator: **a follow-up dispatch should remove `BlockHashingHandler`
entirely once the streaming + non-streaming address schemes have settled**.

### 12.3 `register_block` (which the audit didn't name) is also cursor-based

`world/data.rs:130-205` (`seed_block_hashing`). It walks the freshly-loaded
`chunks_cpu / blocks_cpu / voxels_cpu` and registers each chunk's voxel
slot in the hashmap. On the non-streaming `.vox` install path this is
correct (the GPU-populated CPU mirror has spatial-address-aligned
content). On streaming it's never called (streaming's empty CPU mirror
has nothing to seed). So no change needed — but worth flagging the
caller-discipline: anyone adding a streaming-seed path must ensure
`seed_block_hashing` doesn't get called there.

### 12.4 The blocks/voxels readback is 1 GiB on streaming — wall-clock concern

The gate's post-edit snapshot reads back the full `world_gpu.blocks` +
`world_gpu.voxels` GPU buffers. Under streaming each is 512 MiB
(`render/prepare.rs:382-395`); two readbacks = 1 GiB of GPU→CPU copy
through a wgpu staging buffer. On typical desktop GPUs (PCIe 4.0 ×16,
~16 GiB/s effective) this is ~60 ms of pure copy time + map_async sync
+ `device.poll(wait_indefinitely)`. The gate's wall-clock budget (600 s
default per `streaming_window.rs:STREAMING_GATE_WALL_CLOCK_MAX`) absorbs
this comfortably.

**But on weaker hardware (laptop iGPU, PCIe ×4) the readback could
take 2–3 s.** The architect proposes the gate be invoked with
`timeout 900s` to be safe. Per `feedback-e2e-gates-must-fail-fast`,
the gate's own wall-clock budget should error out clearly if exceeded
(it already does — `wall_clock_budget_exceeded` panic at
`streaming_window.rs:392-400`).

### 12.5 Subjective — the foundation is mostly OK; the rot is narrow

After end-to-end reading, my impression aligns with the verification's
§ 7 final bullet ("the audit was unusually clean"): R26 left the GPU
side cleanly spatial-addressed; the CPU half just didn't follow. The
fix's "blast radius" is narrow — five functions, two CPU-mirror writers,
one new helper module, one new e2e gate. The CPU mirror's mixed-purpose
behaviour (legacy flat-coord, half-functional under streaming, write-on-
edit) is the one foundational concern; I picked option (i) above
(lazy-extend the flat vec to spatial slots) because the alternatives
are either out-of-scope (iii) or strictly worse (ii). The "right
endgame" is probably (iii) — drop the CPU mirror in favour of GPU
readback for editor mouse-pick — but that's a future call.

### 12.6 The `delegate-architect` brief was right-sized

I did not feel the urge to bail or widen scope. The brief's framing
("the deeper scope is CPU mirror layout"; "the gate metric is
content-decode") matches the verification's findings 1:1; I didn't have
to push back on either decision. The orchestrator's Q1/Q2 decisions
landed well.

### 12.7 `set_voxel`-vs-`set_voxels_batch` is two cursor mirrors of the same algorithm

`set_voxel` re-implements the Stage-A/B/C cycle inline (via
`process_edit_batch`), while `set_voxels_batch` inlines it directly.
Both code paths are now being migrated independently to spatial pointers
— and they share a lot of structure. A future refactor could unify them
behind a common helper that takes a chunk-list and a resolver. Out of
scope; flagged.

### 12.8 The `WindowedSlotMap::pack` signature is preset-fragile

`windowed_slot_map.rs:456-471`: `pack(local_xyz)` returns `lx + ly *
window_size.x + lz * window_size.x * window_size.y`. The WGSL hardcodes
`lx + ly*16 + lz*32` — these coincide ONLY because the streaming
preset's `window_size.x = 16`. If a future preset uses a different
window size, the WGSL would need to be updated or the WGSL would need
to read window_size from a uniform. The CPU `streaming_chunk_index` is
already correct (uses `pack()`); the WGSL is fragile. Flag for the
WGSL-consolidation follow-up (§ 12.1).

### 12.9 The `STREAMING_COLD_START_WARMUP_FRAMES = 200` constant duplicated

`streaming_cold_start.rs:75` and the streaming-edit gate will likely
share this same warmup-frames target. Currently
`apply_streaming_edit_defaults` keeps `STREAMING_EDIT_WARMUP_FRAMES`
as its own constant; this is fine for the impl-gate dispatch (no
inter-gate coupling needed), but a future refactor could SSoT the
"cold-start drain frame count" since all three streaming gates
(`cold-start`, `aadf-parity`, `edit`) share it.

### 12.10 Architectural alignment — the design respects R26 and the faithful-port rule

Per `01-context.md` § 5 forbidden-move #8 (`bevy-naadf-faithful-port-rule`),
the design does NOT introduce Bevy-only behaviours that diverge from
C# beyond what R26 already approved. Specifically:

- The spatial-address scheme is R26's; CPU mirrors it 1:1.
- `BlockHashingHandler`'s C#-faithful dedup is preserved on
  non-streaming.
- The new edit-gate exercises the production brush path (per `01-context.md`'s
  Q&A discipline, the e2e gate must hit the production runtime path).

The one Bevy-only artefact is the `Vec<u32>` sparse-spatial CPU mirror
under streaming — C# has no streaming preset to compare against. This is
accepted divergence (no C# semantic to mirror).

---

End of design.
