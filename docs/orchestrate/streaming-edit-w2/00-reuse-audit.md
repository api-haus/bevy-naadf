# Streaming edit-path W2 — reuse audit

Audit scope: the W2 streaming-edit regression flagged at the bottom of
`docs/orchestrate/farlands-precision/27-impl-pagetable.md` (side-notes #5 +
#6 + Q8 audit table), AND the new e2e regression gate that exercises edits
on the streaming preset (the existing `farlands-walkback` covers walk-back
identity but not edits).

All file references verified with Read / Grep against
`/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world`.

## 1. Top candidates table

Grouped by purpose. Verdicts are deliberately reuse-biased per the brief
(the codebase is mature and the failure mode is to recommend "build new"
for what exists).

| Component | Path | Existing functionality | How it could be reused for W2 fix or edit-gate | Reuse vs new recommendation |
|---|---|---|---|---|
| **R26 SSoT constants** | `crates/bevy_naadf/src/lib.rs:286-316` | Public consts: `BLOCKS_PER_CHUNK=64`, `VOXEL_U32S_PER_BLOCK=32`, `CHUNKS_PER_SLOT=4096`, `VOXEL_U32S_PER_CHUNK_BUDGETED=64`, `MIXED_BLOCKS_PER_CHUNK_BUDGETED=2`, `BLOCKS_PER_SLOT_U32`, `VOXEL_U32S_PER_SLOT_BUDGETED`. Mirrored in `chunk_calc.wgsl:286-291` and `ray_tracing.wgsl:31-46` already. | The CPU change-pointer formula needs **exactly these consts** to derive `block_change_pointer = chunk_idx * BLOCKS_PER_CHUNK + block_pos_flat` and `voxel_change_pointer = chunk_idx * VOXEL_U32S_PER_CHUNK_BUDGETED + block_pos_flat * VOXEL_U32S_PER_BLOCK + voxel_pair`. SSoT is already published; do **not** re-declare. | **Reuse verbatim.** Both Q5 of `26-architecture-pagetable.md` (lines 952-960) and the design intent already point here. |
| **`flatten_index` Rust mirror — MISSING** | (gap — only WGSL `common.wgsl:32-34` exists) | WGSL has `flatten_index(pos, stride_y, stride_z) = pos.z*stride_z + pos.y*stride_y + pos.x`. There is **no Rust equivalent**; existing CPU code inlines the same formula in ≥5 places (`edit.rs:444-446`, `data.rs:258-260`, `data.rs:497-501`, `oasis_edit_visual.rs` indirectly, `streaming_aadf_parity.rs:287-291`). | The W2 CPU fix needs `block_pos_flat = block_in_chunk.x + block_in_chunk.y*4 + block_in_chunk.z*16` (= shader's `flatten_index(B, 4, 16)`). | **Extend** — add a single `pub const fn flatten_index_u32(pos: [u32;3], stride_y: u32, stride_z: u32) -> u32` next to the R26 consts in `lib.rs`. Don't reinvent per-site. |
| **`WindowedSlotMap` CPU API** | `crates/bevy_naadf/src/streaming/windowed_slot_map.rs:144-211, 456-471` | `lookup_slot(WorldSegmentPos) -> Option<SlotIndex>`, `local_of(world_seg) -> IVec3`, `is_in_window(world_seg) -> bool`, `pack(local_xyz) -> u32`, `indirection_buffer() -> &[u32]`. The CPU-side authoritative source for `(world_seg, chunk_in_seg) -> slot * 4096 + chunk_in_seg_idx`. | The W2 CPU change-pointer derivation needs **exactly** this — given a world-coord brush position, compute `chunk_idx` the same way the shader does (`slot * CHUNKS_PER_SLOT + chunk_in_seg_idx`). The map is reachable via `streaming::Residency::window` (or directly via `WorldData` if extracted alongside). | **Reuse.** The map's `lookup_slot` + `pack` + `local_of` cover the slot-resolution half; the W2 fix only needs a thin "compose to a flat chunk index" wrapper. Mirror the WGSL `streaming_chunk_index_wc` formula on the CPU. |
| **WGSL spatial-address site (renderer truth)** | `crates/bevy_naadf/src/assets/shaders/ray_tracing.wgsl:307-365` (resolver + block/voxel address derivation); `world_change.wgsl:143-169` (`streaming_chunk_index_wc`) | The four shaders' addressing IS the spec the CPU must mirror. `streaming_chunk_index_wc` at `world_change.wgsl:143-169` is the **same formula** every W2 dispatch already runs CPU-side conceptually. | The CPU change-pointer math must produce the value the renderer reads. The renderer reads at `chunk_idx_lookup * BLOCKS_PER_CHUNK_RT + block_pos_flat` (blocks) and `chunk_idx_lookup * VOXEL_U32S_PER_CHUNK_BUDGETED_RT + block_pos_flat * VOXEL_U32S_PER_BLOCK_RT + voxel_index_in_block/2` (voxels) — line 346 and lines 361-363 of `ray_tracing.wgsl`. | **Reuse as spec.** Do not author a new address scheme; mirror the renderer's exactly. |
| **Production batch entry point** | `crates/bevy_naadf/src/world/data.rs:721-1080` (`set_voxels_batch`) and `data.rs:1099-…` (`set_chunks_uniform_batch`) | Production hot path — used by `crates/bevy_naadf/src/editor/tools.rs:160, 222, 285` (sphere/cube brush). Currently allocates voxel pointers via `block_hashing.add_block` → `voxels_cpu.len() as u32` (cursor-based, NOT spatial). Block pointer in `data.rs:1004` is `self.blocks_cpu.len() as u32` — also cursor-based. | This is the **CPU site that must be migrated**: the `voxel_ptr` returned at `data.rs:935` (from `block_hashing.add_block`) and the `block_ptr` at `data.rs:999-1006` need to become spatial-address-derived (page-table lookup + R26 stride math), not cursor-allocated. | **Extend (deep).** The whole `Stage A / Stage B / Stage C` cycle is intact and correct in shape, but the pointer derivation steps are the broken sites. |
| **Diagnostic-path entry point** | `crates/bevy_naadf/src/world/data.rs:235-398` (`set_voxel`) | Single-voxel diagnostic path. Cursors: `v_cursor = self.voxels_cpu.len() as u32` at `data.rs:277` and `b_cursor = self.blocks_cpu.len() as u32` at `data.rs:278`. Calls `aadf::edit::process_edit_batch(&window, &[(chunk, 0)], v_cursor, b_cursor)` at `data.rs:279-284`. Side-note #5 calls this out by name. | Used by the `--edit-mode` validator gate (`render/construction/mod.rs:8686-8782`). Currently emits cursor-based pointers → broken under R26 streaming. | **Extend (light).** Has its own cursor mirror that needs migrating. Lower stakes than `set_voxels_batch` (called only by tests + `--edit-mode`). |
| **`process_edit_batch` cursor-mirror site** | `crates/bevy_naadf/src/aadf/edit.rs:250-338` | Takes `voxel_cursor: u32, block_cursor: u32` and writes `voxel_ptr = v_cursor; v_cursor += 32;` (line 300-301) and `block_ptr = b_cursor; b_cursor += 64;` (line 322-323). Returns pointers used verbatim as GPU `change_pointer`. Cited in side-note #5 at lines 237-258 (the actual function is 250-338; minor line-number drift in the side-note). | This is the **other cursor mirror** the side-note flagged. Currently used by `set_voxel` only; `set_voxels_batch` re-implements similar logic inline in `data.rs:877-1037` (a parallel cursor mirror via `block_hashing.add_block`). | **Extend OR replace.** If the design phase chooses unified spatial-pointer derivation, this function's signature changes: take a `&dyn ChunkIndexLookup` (or equivalent) instead of `voxel_cursor / block_cursor`. Caller (`set_voxel`) cascades the change. |
| **CHANGE-buffer GPU writer (already R26-compatible)** | `crates/bevy_naadf/src/assets/shaders/world_change.wgsl:561, 625` (and `523-562`, `575-627` full bodies) | `apply_block_change` writes `blocks[change_pointer + local_index]` and `apply_voxel_change` writes `voxels[change_pointer + local_index]`. The shader writes verbatim to the CPU-supplied pointer; it is **already correct** for any address scheme — the spec is "whatever the CPU sends, write there". | The shader needs **zero changes**. Side-note #6 (lines 425-432 of `27-impl-pagetable.md`) confirms. The fix is entirely CPU-side. | **Reuse unchanged.** |
| **CPU-side WorldChange dispatch / extract** | `crates/bevy_naadf/src/render/construction/mod.rs:815-953` (`extract_world_changes`); `change_handler.rs:127-292` (`compute_change_groups`) | Already correctly drains `pending_edits.batches` into `ConstructionEvents` and dispatches `naadf_world_change_node`. Flood-fill for `changed_groups` is unchanged. | The dispatch chain is fine; only the **pointers inside the batch** are wrong. No changes to `extract_world_changes` itself; only the producers (`set_voxels_batch`, `set_voxel`, `process_edit_batch`) need their pointer math fixed. | **Reuse unchanged.** |
| **`BlockHashingHandler` (voxel-slot dedup)** | `crates/bevy_naadf/src/aadf/block_hash.rs:67-354` | `add_block(hash, voxel_pairs, voxels_cpu) -> (voxel_pointer, is_new)` allocates from `free_voxel_slots` queue or extends `voxels_cpu.len() as u32`. Cursor-based; the pointer it returns is what `set_voxels_batch:935` uses as the GPU change-pointer. | This is the deepest cursor mirror in the production path. The dedup it implements is C#-faithful (`WorldData.cs:131-132`) but under R26 streaming, the address it returns has to be page-table-spatial-derived, not append-to-end. | **Extend or sidestep.** Under R26 the dedup is the bug's root cause for the streaming production path. Options the design phase must consider: (a) drop dedup on streaming (R26 spatial addresses make dedup nonsensical — the same content at the same spatial position writes the same bytes anyway, but two different chunks always need different spatial slots even if their content matches); (b) keep dedup but compute the canonical pointer as spatial. Side-note #5 (impl-log #5) leans toward (a). **Borderline — see § 5.** |
| **GPU readback infrastructure** | `crates/bevy_naadf/src/e2e/streaming_aadf_parity.rs:50-280` (snapshot latches + `render_world_chunks_readback`); also `streaming_aadf_parity.rs:282-291, 310-408` (slot-indexed lookup + invariant validator) | One-shot render-world readback of `WorldGpu::chunks_buffer` + `construction_gpu.window_indirection_buffer`. Static `Mutex<Option<Vec<u32>>>` snapshot latches; `take_snapshot()` consumer pattern; CPU-side `chunk_idx_via_indirection` decoder (lines 321-338) that mirrors the shader's `streaming_chunk_index_wc` 1:1. | The new W2 edit-gate's content-decode path (alternative or supplement to SSIM) reads the **blocks** and **voxels** buffers post-edit and decodes the byte at the spatial address. The readback pattern + the `chunk_idx_via_indirection` decoder are already proven. | **Reuse + extend.** Add `BLOCKS_SNAPSHOT` + `VOXELS_SNAPSHOT` latches alongside the existing `CHUNKS_SNAPSHOT` + `INDIRECTION_SNAPSHOT` mutexes; extend `render_world_chunks_readback` to also copy `world_gpu.blocks` + `world_gpu.voxels` (or the budget-sized prefix). |
| **SSIM compare pipeline** | `crates/bevy_naadf/src/e2e/farlands_walkback.rs:1147-1262` (`SsimCheck` + `compute_walkback_identity_checks` + `ssim_one_pair` + `load_png_as_rgb`); also reused by `vox_gpu_oracle.rs:634` and `streaming_framebuffer_diff.rs:621` | `image_compare::rgb_similarity_structure(MSSIMSimple, …) -> score: f64`. `SsimCheck` carries `(label, score, threshold, passed)` and prints in a clean format. Threshold convention is `0.9` ("nearly identical"). | A new "streaming edit" gate's pass/fail can be SSIM-based exactly like the walkback gate's PASS/FAIL — before-edit vs after-edit framebuffer SSIM with a threshold tuned for "edit landed visibly". Already 3 sibling gates use the same API. | **Reuse.** Either (a) `pub use` the helpers from `farlands_walkback` (would require making `ssim_one_pair` / `load_png_as_rgb` `pub`), or (b) duplicate the 30-line helper into the new gate module (the existing sibling gates duplicate; the pattern is established). The orchestrator should pick (a) — central API is cleaner. |
| **Edit-gate framebuffer + brush scaffolding** | `crates/bevy_naadf/src/e2e/oasis_edit_visual.rs:264-301` (`apply_erase_brush`) + `:317-353` (`pin_oasis_camera`) + `:361-479` (`assert_visual_edit_landed` + `region_mean_pixel_delta` + `save_oasis_screenshot`); `e2e/framebuffer.rs:498` (`Framebuffer`, `Rect`, `mean_pixel_delta`, `luminance`, `save_png`); `e2e/readback.rs:1-38` (`shoot_primary_window`, `E2eScreenshot`) | Production-edit + birdseye-camera + before/after capture + rect-bounded mean delta assertion. Threshold convention `OASIS_EDIT_DIFF_FLOOR = 8.0` over a `(0.35, 0.35, 0.65, 0.65)` central rect. Wired through `apply_oasis_edit_visual_defaults` (`cli.rs:343-344`) and the e2e `Update` schedule (`pin_oasis_camera` runs `.after(driver::e2e_driver)`). | A new "streaming-edit-visual" gate is **architecturally identical** — same birdseye pose pattern, same before/after capture flow, same Framebuffer/Rect helpers, same mean-delta or SSIM assertion. Only deltas: install `ProceduralStreaming` instead of `Vox`; apply the brush AFTER cold-start drain (≥128 frames); capture from a streaming-aware camera position (`pin_streaming_window_camera`-compatible, NOT birdseye — birdseye Y conflicts with the residency window per `oasis_edit_visual.rs:326-340`). | **Reuse (deep).** The new gate is mostly a copy-paste + adjust-preset of `oasis_edit_visual.rs`. The trickiest part is the camera-pose interaction with the streaming residency window — but the existing file already documents the gotcha (`oasis_edit_visual.rs:326-340`). |
| **Single-voxel edit-gate scaffolding** | `crates/bevy_naadf/src/e2e/small_edit_visual.rs:1-689` + `e2e/small_edit_repro.rs:1-383` | Single-voxel brush via `cube_brush(radius=1.0)` at a known empty voxel. Pairs CPU pre-condition ("count B - count A == 1", catches phantom-voxel bugs) with framebuffer post-condition (visible-rect diff, catches AADF-not-invalidated bugs). Crucially **boots `GridPreset::Default` (small) or `Vox` (Oasis)** — not `ProceduralStreaming`. | The closest existing edit-gate to what's needed. The CPU-side pre-condition pattern is reusable for the new gate (assert `pending_edits.batches.len() > 0` + correct record count); the framebuffer post-condition pattern is identical. | **Reuse (pattern); replicate (specifics).** The new gate's preset, drain timing, camera, and brush position differ enough that direct extension is awkward. Pattern-mirror is the right level of reuse. |
| **Streaming-preset gate scaffolding** | `crates/bevy_naadf/src/e2e/streaming_window.rs:1-1010` | The model for any "boot streaming preset, wait for cold-start drain, then do X" gate. Has `apply_streaming_window_defaults`, the camera pin (`pin_streaming_window_camera`), walk-tick counters (`STREAMING_WALK_TICKS`, `walk_ticks_remaining`), and post-walk hooks (`camera_has_walked` consumed by `streaming_aadf_parity.rs:137-143`). Used by `streaming_aadf_parity` as a base via `apply_streaming_aadf_parity_defaults` (`streaming_aadf_parity.rs:116-124`). | The new edit-gate should layer onto `apply_streaming_window_defaults` the same way `streaming_aadf_parity` does — inherits preset + camera + walk-cold-start, adds an "apply edit at tick N" hook + before/after captures + assertion. | **Reuse (compose, don't fork).** Same composition pattern `streaming_aadf_parity` uses. |
| **`Gate` enum + `apply_gate_defaults` dispatcher** | `crates/bevy_naadf/src/cli.rs:397-499` (`enum Gate`); `cli.rs:278-369` (`apply_gate_defaults`); `cli.rs:505-537` (`as_kebab_str`); `e2e_render.rs:68-103` (`main` short-circuits / dispatchers) | One enum variant per gate, one match-arm in `apply_gate_defaults`, one match-arm in `as_kebab_str`. The new gate is `--gate streaming-edit-visual` (or similar) with a single new variant and a single new arm calling `apply_streaming_edit_visual_defaults`. | Identical wiring shape to every other gate. | **Reuse pattern. Extend enum + dispatcher by one row each.** |
| **CPU edit oracles (apply_block_edit_cpu, apply_voxel_edit_cpu)** | `crates/bevy_naadf/src/aadf/edit.rs:91-177` | `apply_block_edit_cpu(blocks, pointer, raw)` and `apply_voxel_edit_cpu(voxels, pointer, raw)` — CPU mirror of the GPU `apply_block_change` / `apply_voxel_change` writes. Used by `set_voxel` and `set_voxels_batch` to keep `blocks_cpu` / `voxels_cpu` in sync with what the GPU is writing. | These continue to be correct CPU-side mirrors of the writes. Once the change-pointer is spatial, these helpers write at the spatial pointer just as well as the cursor pointer — they're agnostic. | **Reuse unchanged.** |

## 2. Address-derivation map (renderer truth vs current CPU edit-path)

### How the renderer derives the read address (R26 spatial)

`crates/bevy_naadf/src/assets/shaders/ray_tracing.wgsl:307-365`:

```wgsl
// line 307: page-table lookup
let chunk_idx_lookup = streaming_chunk_index(chunk_pos);

// line 343: block-position-in-chunk flat index
let block_pos_flat = flatten_index(block_pos_in_chunk, 4u, 16u);

// line 346: BLOCK read address (R26 spatial)
let block_index = chunk_idx_lookup * BLOCKS_PER_CHUNK_RT + block_pos_flat;
cur_node = blocks[block_index];

// lines 358-363: VOXEL read address (R26 spatial)
let voxel_index_in_block = flatten_index(voxel_pos_in_block, 4u, 16u);
let voxel_start_index = chunk_idx_lookup * VOXEL_U32S_PER_CHUNK_BUDGETED_RT
                      + block_pos_flat * VOXEL_U32S_PER_BLOCK_RT
                      + voxel_index_in_block / 2u;
let cur_voxel_pair = voxels[voxel_start_index];
```

Where `streaming_chunk_index` (in `world_data.wgsl:166`) and its peers
(`chunk_calc.wgsl:142`, `bounds_calc.wgsl:120`, `world_change.wgsl:143`)
all implement the **same** algorithm:

```wgsl
// world_change.wgsl:143-169 — verbatim
fn streaming_chunk_index_wc(chunk_pos: vec3<u32>) -> u32 {
    if (arrayLength(&window_indirection) <= 1u) {
        return chunk_pos.x + chunk_pos.y * sx + chunk_pos.z * sx * sy;
    }
    let chunks_per_seg = 16u;
    let seg_local = chunk_pos / chunks_per_seg;
    let chunk_in_seg = chunk_pos % chunks_per_seg;
    let local_pack = seg_local.x + seg_local.y * 16u + seg_local.z * (16u * 2u);
    let slot = window_indirection[local_pack];
    if (slot == 0xFFFFFFFFu) { return 0xFFFFFFFFu; }
    let chunk_in_seg_idx = chunk_in_seg.x + chunk_in_seg.y * 16u + chunk_in_seg.z * 16u * 16u;
    return slot * 4096u + chunk_in_seg_idx;
}
```

### How the current CPU edit-path derives the change-pointer (cursor-based — WRONG under R26 streaming)

**Production batch path — `crates/bevy_naadf/src/world/data.rs:721-1037` (`set_voxels_batch`):**

```rust
// data.rs:934-937 — voxel pointer from block_hashing.add_block
let hash = self.block_hashing.compute_hash(&payload);
let (voxel_ptr, is_new) = self
    .block_hashing
    .add_block(hash, &payload, &mut self.voxels_cpu);
// ...
batch.changed_voxels.push(voxel_ptr);  // line 939 — goes straight to GPU
```

Inside `block_hashing.add_block` (`aadf/block_hash.rs:341-354`,
`alloc_voxel_slot`):

```rust
fn alloc_voxel_slot(&mut self, voxel_pairs: &[u32], voxels_cpu: &mut Vec<u32>) -> u32 {
    if let Some(reuse) = self.free_voxel_slots.pop_front() {
        let base = reuse as usize;
        voxels_cpu[base..base + BLOCK_VOXEL_PAIRS].copy_from_slice(voxel_pairs);
        return reuse;  // ← cursor offset, NOT spatial
    }
    let ptr = voxels_cpu.len() as u32;  // ← APPEND-TO-END cursor, NOT spatial
    voxels_cpu.extend_from_slice(voxel_pairs);
    ptr
}
```

Block pointer in the same hot path:

```rust
// data.rs:999-1007 — block pointer
let block_ptr = if let Some(old_bptr) = old_block_ptr {
    old_bptr as u32   // reuse the OLD cursor offset
} else {
    let p = self.blocks_cpu.len() as u32;  // ← APPEND-TO-END cursor
    self.blocks_cpu.resize(self.blocks_cpu.len() + 64, 0);
    p
};
// data.rs:1011 — emit verbatim to GPU
batch.changed_blocks.push(block_ptr);
```

**Diagnostic single-voxel path — `crates/bevy_naadf/src/world/data.rs:235-398` (`set_voxel`):**

```rust
// data.rs:277-284
let v_cursor = self.voxels_cpu.len() as u32;  // ← cursor
let b_cursor = self.blocks_cpu.len() as u32;  // ← cursor
let (batch, _new_v, _new_b) = crate::aadf::edit::process_edit_batch(
    &window,
    &[(chunk, 0)],
    v_cursor,
    b_cursor,
);
```

Inside `aadf/edit.rs:250-338` (`process_edit_batch`):

```rust
// edit.rs:300-306 — voxel pointer
let voxel_ptr = v_cursor;
v_cursor += 32;
batch.changed_voxels.push(voxel_ptr);  // ← cursor offset emitted to GPU
// ...
new_blocks[b] = voxel_ptr | (2u32 << 30); // BLOCK_STATE_CHILD

// edit.rs:321-328 — block pointer
let block_ptr = b_cursor;
b_cursor += 64;
batch.changed_blocks.push(block_ptr);    // ← cursor offset emitted to GPU
```

### Divergence

Under **non-streaming** presets `streaming_chunk_index_*` returns the
pass-through flat layout (`chunk_pos.x + cy*sx + cz*sx*sy`), so the
post-R26 renderer reads at `chunk_idx * 64 + block_pos_flat`. The CPU
edit path's `voxels_cpu.len() as u32` returns an **identical** address
**only if every chunk's voxel storage was pre-allocated as a contiguous
`chunk_count * 64`-u32 slab AND the CPU initial-load wrote at the spatial
address**. Per `27-impl-pagetable.md:117-122` and `render/prepare.rs:382-396`,
the chunks/blocks/voxels GPU buffers ARE now sized to the budgeted
`chunk_count * 64` shape, but the CPU mirror `voxels_cpu`/`blocks_cpu` is
still a flat append-only `Vec<u32>` whose first-write-wins layout
*happens to match* spatial addressing only by accident of write order
during `aadf::construct::construct` (which writes block-by-block in
spatial order for the bit-exact W1 oracle).

Under **streaming** presets `streaming_chunk_index_wc` returns
`slot * 4096 + chunk_in_seg_idx` after a page-table lookup — a value
that has **no relationship** to `voxels_cpu.len()`. The CPU edit path
emits cursor offsets; the GPU writes them to a buffer the renderer
indexes via slot * stride. **The write lands at the wrong address.**

Do **not** propose a fix here — that is the design phase. The audit's
job is to surface the existing primitives so the design phase doesn't
reinvent them. Notable existing primitives that already do the right
spatial math:

- `WindowedSlotMap::pack` + `lookup_slot` + `local_of` (`streaming/windowed_slot_map.rs:144-211, 456-471`)
- The CPU-side decoder in `streaming_aadf_parity.rs:321-338` (`chunk_idx_via_indirection`) — already implements the slot-indexed flat address on the CPU
- The R26 SSoT consts in `lib.rs:286-316`

## 3. Edit-path call graph

```
User input (LMB drag with sphere/cube brush + erase/place active)
       │
       ▼
crate::editor::mod.rs:135 (apply_edit_tool)
       │
       ▼
crate::editor::tools.rs:231 (sphere_brush) ── or ── tools.rs:168 (cube_brush)
       │
       ├─→ data.rs:1099 (set_chunks_uniform_batch)  ─── inside-chunk fast path (no W2 writes; just chunks[].x rewrites)
       │
       └─→ data.rs:721 (set_voxels_batch)           ─── PRODUCTION HOT PATH ★ (broken)
                    │
                    │  Stage A: build new_blocks via dedup
                    │  ├─→ block_hash.rs:154 (add_block)
                    │  │       └─→ block_hash.rs:341 (alloc_voxel_slot) ── voxels_cpu.len() as u32 ☠ cursor
                    │  └─→ batch.changed_voxels.push(voxel_ptr)  // emits cursor to GPU
                    │
                    │  Stage B: free OLD voxel slots
                    │  └─→ block_hash.rs:299 (delete_block)
                    │
                    │  Stage C: write new blocks + allocate block_ptr
                    │  ├─→ self.blocks_cpu.len() as u32 ☠ cursor  (data.rs:1004)
                    │  ├─→ aadf::edit.rs:91 (apply_block_edit_cpu) — CPU mirror write at cursor addr
                    │  └─→ batch.changed_blocks.push(block_ptr)   // emits cursor to GPU
                    │
                    └─→ self.pending_edits.batches.push(batch)
                                │
                                ▼
                    render/construction/mod.rs:815 (extract_world_changes)
                                │
                                │  Drains pending_edits → ConstructionEvents
                                │  Runs change_handler::compute_change_groups (flood-fill)
                                │
                                ▼
                    naadf_world_change_node GPU dispatch
                                │
                                ├─ apply_chunk_change (world_change.wgsl:489-510)  — writes chunks[chunk_idx]
                                ├─ apply_block_change (world_change.wgsl:523-562)  — writes blocks[change_pointer + i] ☠ CPU sent CURSOR; renderer reads SPATIAL
                                ├─ apply_voxel_change (world_change.wgsl:575-627)  — writes voxels[change_pointer + i] ☠ same
                                └─ apply_group_change (world_change.wgsl:336-480)  — flood-fill AADF; chunk indices go via streaming_chunk_index_wc
```

Diagnostic / `--edit-mode` single-voxel branch (parallel path, separately broken):

```
e2e_render --gate edit-mode
       │
       ▼
render/construction/mod.rs:8686 (validate_edit_mode)
       │
       ├─→ Builds 4×2×4 test world via aadf::construct::construct
       │
       └─→ data.rs:235 (set_voxel)
                │
                ├─→ aadf::edit.rs:373 (build_chunk_edit_window_from_world)
                ├─→ aadf::edit.rs:432 (set_voxel_in_window)
                │
                └─→ aadf::edit.rs:250 (process_edit_batch)
                        │   v_cursor = voxels_cpu.len() ☠
                        │   b_cursor = blocks_cpu.len() ☠
                        │
                        ├─→ voxel_ptr = v_cursor; v_cursor += 32  (edit.rs:300-301)
                        ├─→ block_ptr = b_cursor; b_cursor += 64  (edit.rs:322-323)
                        └─→ batch.changed_{voxels,blocks}.push(*_ptr)
```

Two separate cursor mirrors:
1. `set_voxels_batch`'s inline dedup via `block_hashing.add_block` (`block_hash.rs:341`).
2. `set_voxel`'s call to `process_edit_batch` with raw `voxels_cpu.len()` / `blocks_cpu.len()` cursors (`edit.rs:250-338`).

Side-note #5 of `27-impl-pagetable.md` flags both. The first is the
load-bearing one (production brush path); the second is diagnostic-only.

## 4. E2E edit-gate scaffolding inventory

| Piece | Path | What it provides | Reuse-ability for streaming-edit gate |
|---|---|---|---|
| `Gate` enum + dispatcher | `cli.rs:397-537` | One enum variant per gate + `apply_gate_defaults` match arm + `as_kebab_str` match arm | **Extend by one variant** for the new gate. |
| Pre-App apply_*_defaults overlay | every gate has one — e.g. `farlands_walkback.rs:206-…`, `oasis_edit_visual.rs:188-214`, `streaming_window.rs:…`, `streaming_aadf_parity.rs:116-124` | `apply_*_defaults(args: &mut AppArgs)` mutates the args struct in-place. Layered composition (gate A defaults call gate B defaults first; see `streaming_aadf_parity.rs:117`). | **Reuse pattern.** The streaming-edit gate composes: layer `apply_streaming_window_defaults` first, then set its own `streaming_edit_visual_mode = true` (new field). |
| Post-App validator | most gates have one — `validate_edit_mode`/`validate_runtime_edit_mode` (`construction/mod.rs:8686, 8823`), `assert_visual_edit_landed` (`oasis_edit_visual.rs:361`), `assert_streaming_aadf_parity` (`streaming_aadf_parity.rs:412`); the assertion is invoked from `bin/e2e_render.rs:126-189` | One match-arm per gate in `bin/e2e_render.rs`'s post-App match. | **Reuse pattern. Extend.** New variant gets its own match arm. |
| Update-schedule wiring | `e2e/mod.rs:494` (`add_e2e_systems`); also `oasis_edit_visual.rs:317-353` for the camera pin (`.after(driver::e2e_driver)`), `streaming_aadf_parity.rs:132-143` for the post-walk snapshot trigger | Per-gate Update systems wired conditionally on `args.<gate>_mode`. | **Reuse pattern.** The new gate's "apply edit at tick N" system mirrors `streaming_window`'s walk-tick counter pattern. |
| Framebuffer capture | `e2e/framebuffer.rs:1-498` (`Framebuffer`, `Rect`, `mean_pixel_delta`, `luminance`, `region_mean`, `save_png`); `e2e/readback.rs:1-38` (`shoot_primary_window`, `E2eScreenshot`) | Generic framebuffer container + per-rect statistical helpers + PNG save. | **Reuse unchanged.** |
| Before/after pixel-diff assertion | `oasis_edit_visual.rs:361-438` (`assert_visual_edit_landed`) + `:443-464` (`region_mean_pixel_delta`) | Mean per-pixel RGB delta over a central rect, with threshold (`OASIS_EDIT_DIFF_FLOOR = 8.0`). | **Reuse (lift to common module, or duplicate).** The new gate's pass condition is "edit landed visibly". |
| SSIM pipeline | `farlands_walkback.rs:1147-1262` (`SsimCheck`, `compute_walkback_identity_checks`, `ssim_one_pair`, `load_png_as_rgb`) | `image_compare::rgb_similarity_structure(MSSIMSimple, …)`. Threshold convention `0.9`. | **Reuse.** SSIM is the right metric for "before vs after edit produced a structural change" (with the polarity flipped — `passed = score < threshold` for "differs", not `>= threshold` for "identical"). Or use mean-delta per `oasis_edit_visual`. |
| Birdseye / streaming camera pose | `oasis_edit_visual.rs:233-242` (`birdseye_pose`), `:317-353` (`pin_oasis_camera`); `streaming_window.rs:…` (`pin_streaming_window_camera`) | Two pose styles — birdseye (`oasis`) and streaming-walk (`streaming_window`). Both run `.after(driver::e2e_driver)`. | **Reuse.** New gate uses `streaming_window`'s camera (already integrates with the residency window correctly). Birdseye conflicts with streaming residency window per `oasis_edit_visual.rs:326-340`. |
| Brush invocation | `oasis_edit_visual.rs:264-301` (`apply_erase_brush`) calls `editor::tools::sphere_brush` | Production-path brush call from inside the e2e Update systems. | **Reuse pattern.** New gate uses the same `sphere_brush` or `cube_brush` at a streaming-coord position. |
| GPU buffer readback | `streaming_aadf_parity.rs:155-279` (`render_world_chunks_readback`); plus `WorldGpu::chunks_buffer`, `construction_gpu.window_indirection_buffer`, `world_gpu.blocks`, `world_gpu.voxels` (see `crates/bevy_naadf/src/render/prepare.rs`) | Render-world synchronous `copy_buffer_to_buffer` + `device.poll(PollType::wait_indefinitely())` + `map_async` → `Vec<u32>`. Snapshot latches via `Mutex<Option<Vec<u32>>>` + atomic request/done flags. | **Extend.** Add `BLOCKS_SNAPSHOT` + `VOXELS_SNAPSHOT` mutexes alongside `CHUNKS_SNAPSHOT` + `INDIRECTION_SNAPSHOT`; extend `render_world_chunks_readback` (or add a sibling system) to also dump the blocks + voxels buffers. The CPU decoder pattern at `streaming_aadf_parity.rs:321-338` already does the slot-to-flat-index translation. |
| Streaming-preset composition | `streaming_aadf_parity.rs:116-124` (`apply_streaming_aadf_parity_defaults`) | Layered overlay: calls `super::streaming_window::apply_streaming_window_defaults(args)` then sets its own mode flag. | **Reuse pattern verbatim.** This is *the* template for "streaming preset + extra observer". |

## 5. Borderline calls

- **`BlockHashingHandler` (cursor-based dedup):** verdict listed as
  "Extend or sidestep" but genuinely borderline. Under R26 streaming the
  dedup is structurally misaligned (spatial addresses are deterministic
  per-chunk; same content in chunk A vs chunk B *must* live at different
  addresses anyway). The design phase has to choose: (a) drop dedup on
  streaming, replace the `voxel_ptr` returned by `add_block` with a
  spatial-derived pointer that uses `block_hashing` only for refcount
  tracking; (b) keep dedup as-is but add a "spatial-pointer adapter"
  on top. Choice (a) is closer to the R26 design's intent (the architect
  removed the hash_map binding-fillers; see `27-impl-pagetable.md` side-
  note #7). What would flip the verdict to "ditch entirely": if the
  design phase decides that **no edit dedup is needed under streaming**
  (each chunk is its own slot; refcounting per-slot doesn't help), the
  ~390 lines of `block_hash.rs` become dead code on the streaming path.
  Worth flagging to the architect explicitly.

- **`process_edit_batch` (`aadf/edit.rs:250-338`):** verdict "Extend OR
  replace". Currently parameterised on `voxel_cursor: u32, block_cursor:
  u32`. The clean R26 replacement would parameterise on a chunk-index
  resolver: `&dyn Fn([u32;3]) -> Option<u32>` (returns spatial chunk_idx
  or `None` for page-fault). What flips this to "replace": if the W2 fix
  needs spatial pointers, the function's signature changes incompatibly
  — extension would mean both an old-cursor and a new-spatial variant
  living side by side, which is worse than a clean replacement +
  migrate-callers (the only caller is `set_voxel`, line 279). Flagged as
  borderline because the side-note (#5 in `27-impl-pagetable.md`) treats
  it as a peer of the `block_hashing` cursor — the design phase might
  conclude both should die together.

- **`set_chunks_uniform_batch` (`data.rs:1099-…`):** verdict
  "not-applicable for the W2 fix" because the inside-chunk uniform-fill
  fast path doesn't write to `blocks` or `voxels` — only to
  `chunks_cpu[chunk_idx]`. **BUT** the `chunk_idx` it computes on the
  CPU also needs to be spatial-derived under streaming. Not flagged in
  the impl log's side-notes. What would flip this to "extend": if a
  streaming-preset test calls a sphere brush that touches a chunk
  entirely from inside (no edge voxels), the fast-path fires and writes
  to a CPU-side `chunks_cpu` index that may not align with the
  GPU-spatial slot-indexed `chunks[chunk_idx]`. Verify by reading lines
  1099-… of `data.rs` — borderline because the brief did not name this
  but the bug class is identical.

- **`small_edit_visual` + `small_edit_repro` gates:** verdict "Reuse
  pattern; replicate specifics". These look like obvious starting
  points BUT both boot non-streaming presets (`Default` /
  `Vox`-fixed-world). Under those presets the W2 path's cursor pointers
  happen to coincide with the spatial address by accident of write
  order during initial construct (see § 2 divergence note). The gates
  pass under non-streaming AND would continue to pass after R26 — they
  do **not** catch the streaming-specific regression. A naive "rename
  small_edit_visual to streaming_edit_visual" would inherit the wrong
  preset and silently re-create a gate that doesn't probe the bug.

- **CPU mirror layout (`voxels_cpu`, `blocks_cpu`) as flat append-only
  `Vec<u32>`:** not directly named in the brief, but borderline as a
  foundational concern. Under R26 streaming the CPU mirror needs to
  match the GPU's slot-indexed spatial layout (`slot * 4096 * 64` u32
  for voxels, `slot * 4096 * 64` for blocks). Currently it's a flat
  vec. The CPU-side spatial readback at `populate_cpu_mirror_from_gpu_producer`
  (`construction/mod.rs:997-…`) copies the GPU's slot-indexed buffer
  into the flat vec — which immediately scrambles the spatial layout
  on the CPU. What would flip this to "applicable": if the design
  phase concludes the CPU mirror needs to mirror the GPU layout
  exactly (not just hold the bytes), the CPU mirror's representation
  has to change. Flagged because it could be the actual root cause —
  see § 6 side notes.

## 6. Side notes / observations / complaints

- **The CPU mirror's layout is itself misaligned under R26 streaming, not
  just the change-pointer math.** The renderer reads at `slot * 4096 + ...`
  spatial addresses; the CPU mirror is a flat `Vec<u32>` whose layout
  depends on the order content was written. For the production batch
  path (`set_voxels_batch`), `apply_block_edit_cpu` at `data.rs:1026-1030`
  writes into `self.blocks_cpu` at the cursor pointer — so even AFTER
  the W2 fix migrates pointers to spatial, the CPU mirror's
  `blocks_cpu[spatial_addr]` may not actually contain the block the
  caller thinks it does (under streaming, the spatial address depends
  on a runtime slot binding that changes as the camera moves; the
  CPU mirror has no notion of slot). This may be the deeper foundational
  problem the side-note #5 of `27-impl-pagetable.md` only partly captures.
  **If the design phase ignores the CPU mirror layout and only fixes
  the change-pointer math, edits will write to the correct GPU address
  but the CPU `ray_traversal` (`data.rs:429`) will diverge from the
  GPU's view — visible as the editor mouse-pick (which uses
  `ray_traversal`) hitting the wrong voxel on the streaming preset.**
  Worth flagging loudly to the architect.

- **The `populate_cpu_mirror_from_gpu_producer` system at
  `construction/mod.rs:997-…` does a GPU→CPU dump of the slot-indexed
  buffer into the flat-layout CPU mirror.** This is per-frame load-
  bearing for the editor's `ray_traversal`. If the design phase decides
  the CPU mirror must change layout, this readback either needs to
  go away (CPU does its own spatial math via the indirection table) or
  needs to do a re-layout copy (slot-indexed → spatial → flat). Either
  way, this site is on the path.

- **There is no `cpu_and_wgsl_chunk_index_agree` unit test** despite
  multiple WGSL comments referencing it (`lib.rs:276`,
  `chunk_calc.wgsl:284`). The design phase's verification plan can
  add this test as part of the W2 fix — it would catch any future
  drift between the WGSL `streaming_chunk_index_*` family and the CPU
  resolver the W2 fix introduces. Cheap; high-leverage.

- **The brief asks for "find pre-existing functionality" but the
  deepest pre-existing functionality (the WGSL `streaming_chunk_index_wc`)
  is what the CPU side is **missing**.** The codebase has FOUR copies
  of the same algorithm in WGSL (`chunk_calc.wgsl:142`, `world_change.wgsl:143`,
  `bounds_calc.wgsl:120`, `world_data.wgsl:166`) — that itself is a
  smell (per `feedback-ssot-vs-agentic-divergence` in CLAUDE.md). The
  W2 fix should also collapse the WGSL copies (after the CPU mirror
  is added) into a single `#import`-shareable function. Out of scope
  for the brief but worth noting in case the design phase wants to do
  it in the same dispatch.

- **The shaders' `world_change.wgsl` is already R26-clean per side-note
  #6.** The fix is entirely CPU-side. This is unusual relative to most
  of the R26 work and means the design phase's risk surface is smaller
  than the impl-log's side-notes suggest at first read. No shader
  contracts change.

- **Side-note #5 cites `edit.rs:237-258` for `process_edit_batch`.** The
  actual function body is `edit.rs:250-338` (250 is the `pub fn`
  signature, 338 is the closing brace). The cursor mutation sites are
  300-301 (voxels) and 322-323 (blocks). Drift of ~10-13 lines from the
  side-note's number; harmless but the brief warned not to treat the
  side-note's line numbers as facts.

- **The `oasis_edit_visual` gate documents at lines 326-340 that
  birdseye Y conflicts with the streaming residency window** ("the
  birdseye pose's Y (~world_top + 250 ≈ 762) places the camera in
  segment row Y=2, outside the residency window"). This means the new
  gate CANNOT just copy `oasis_edit_visual`'s birdseye pose — it must
  inherit `streaming_window`'s camera pose. The design phase needs to
  pick a brush position that's visible from the streaming-walk camera
  + within the residency window.

- **Existing gates inconsistently expose SSIM vs mean-delta as the
  assertion metric.** `farlands_walkback` uses SSIM at threshold 0.9;
  `oasis_edit_visual` uses mean-RGB-delta at threshold 8.0. The design
  phase should pick one for the new gate — the polarity inversion (SSIM
  "differs", not "matches") is awkward, so mean-delta may be cleaner for
  the "edit must be visible" semantic. But SSIM is more robust to TAA /
  GI noise. Borderline; flag for design pick.

- **Subjective: the audit was easier than expected because R26 already
  did most of the conceptual work** — the SSoT constants are in place,
  the renderer's spatial-address scheme is clean, the page-table CPU
  primitive (`WindowedSlotMap`) is well-encapsulated. The W2 fix is
  primarily plumbing the CPU edit path to use what's already there. The
  one real foundation question is whether the CPU mirror layout itself
  needs to change (see first bullet). Otherwise the fix is mechanical.
