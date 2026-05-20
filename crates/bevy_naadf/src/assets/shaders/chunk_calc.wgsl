// Phase-C W1 — `chunkCalc.fx` ported to WGSL (`15-design-c.md` §4.1).
//
// Faithful port of NAADF's `Content/shaders/world/data/chunkCalc.fx` (265 lines)
// — the GPU side of paper Algorithm 1 (§3.2). Four entry points:
//
//   1. `calc_block_from_raw_data` (`numthreads(4,4,4)`) — Algorithm 1: per-block
//      open-addressing hash + dedup + atomic insert. Writes `chunks`,
//      `blocks`, `voxels`, mutates `hash_map` + `block_voxel_count`.
//   2. `compute_voxel_bounds` (`numthreads(64,1,1)`) — groupshared 4³ voxel-AADF
//      sweep (`ComputeBounds4` 3-iteration loop, 2-bit AADFs).
//   3. `compute_block_bounds` (`numthreads(64,1,1)`) — same loop over a 4³ block
//      layer (2-bit AADFs).
//   4. `chunk_copy_to_cpu` (`numthreads(64,1,1)`) — GPU→CPU sync stub.
//      Shipped by W1, dispatched by W4 (entity-enabled only).
//
// MonoGame → wgpu deviations (documented per `15-design-c.md` §1.5 / §1.6):
//
// - HLSL `InterlockedCompareExchange(target, expect, value, original_out)`
//   becomes WGSL `atomicCompareExchangeWeak(target, expect, value)` returning
//   `{ old_value: u32, exchanged: bool }`. The HLSL writes the *prior* value
//   into the `original_out` arg; the WGSL port reads `.old_value`. The HLSL
//   convention is "original_out == expect ⇒ CAS succeeded"; the WGSL exposes
//   `.exchanged` directly, so we use that.
// - HLSL `InterlockedOr(target, 0, out)` (the pending-pointer busy-wait at
//   `chunkCalc.fx:88-92`) becomes WGSL `atomicLoad(&target)`. The `Or 0` was
//   a HLSL idiom for "read with sequential consistency"; `atomicLoad` is the
//   direct semantic equivalent.
// - HLSL `RWStructuredBuffer<HashValue> hashMap` with per-field atomic access
//   is split: the WGSL `HashValueSlot` declares `voxel_pointer: atomic<u32>` +
//   `use_count: atomic<u32>` + `hash_raw: u32`. Per `15-design-c.md` §5.2 +
//   `01-context.md` "vec3-then-scalar WGSL hazard": only the CAS target +
//   counter are atomic; `hash_raw` is written non-atomically AFTER the slot is
//   claimed (single-writer at claim time → safe).
// - HLSL `chunks[chunkPos] = uint2(state, 0);` under `#ifdef ENTITIES` is
//   omitted — W4 owns the `R32Uint` → `Rg32Uint` widening (`15-design-c.md`
//   §1.7); W1 writes the single-channel `state` directly via
//   `textureStore(chunks, chunkPos, vec4<u32>(state, 0u, 0u, 0u))`.
//
// Shared imports (the `bounds_common.wgsl` helper functions and the
// `cached_cell` workgroup-shared array) are inlined here because Bevy's WGSL
// composition `#import` surface is unpredictable across naga versions; the
// helpers are duplicated identically in `world_change.wgsl` when W2 lands.
// `bounds_common.wgsl` ships as the canonical reference + the W3
// `bounds_calc.wgsl` future reuse site (§4.2). Edits to the algorithm MUST
// land in all copies — the test `bounds_common_inline_matches_ref` (in
// `render::construction::shader_drift_guard`) pins this.

// ─── Bindings ─────────────────────────────────────────────────────────────────
//
// `@group(0)` = `construction_world_layout` per `15-design-c.md` §1.3:
//   0: chunks_rw       — `array<vec2<u32>>` (web-WebGPU migration; was
//                        `texture_storage_3d<rg32uint, read_write>`)
//   1: blocks_rw       — `array<u32>` (rw storage)
//   2: voxels_rw       — `array<u32>` (rw storage)
//   3: block_voxel_count_rw — `array<atomic<u32>>` (2 elements: [0]=voxels
//                              cursor, [1]=blocks cursor)
//   4: segment_voxel_buffer — `array<u32>` (ro storage)
//   5: hash_map_rw     — `array<HashValueSlot>` (rw storage, atomic per-field)
//   6: params          — `ConstructionParams` uniform

struct HashValueSlot {
    voxel_pointer: atomic<u32>,
    use_count: atomic<u32>,
    hash_raw: u32,
    // No `vec3`-then-scalar hazard: 3 × u32, total 12 B, no following vec.
    // WGSL `array<HashValueSlot>` strides this to 16 B; the Rust mirror is
    // 16 B too (see `gpu_types::GpuHashValueSlot`).
    _pad: u32,
};

struct ConstructionParams {
    // Row 0 (offset 0): size_in_chunks (vec3) + pad to 16.
    size_in_chunks: vec3<u32>,
    _pad0: u32,
    // Row 1 (offset 16): group_size_in_groups (vec3) + pad to 16.
    group_size_in_groups: vec3<u32>,
    _pad1: u32,
    // Row 2 (offset 32): 4 × u32.
    bound_group_queue_max_size: u32,
    hash_map_size: u32,
    segment_size_in_chunks: u32,
    max_group_bound_dispatch: u32,
    // Row 3 (offset 48): chunk_offset (vec3) + bounds_chunk_index_offset (u32).
    chunk_offset: vec3<u32>,
    // streaming-world Phase 2.10 — per-segment scoping offset for the
    // `compute_voxel_bounds` + `compute_block_bounds` passes (was `_pad2`
    // before Phase 2.10; bit-equivalent when 0). Semantics: chunk-base index
    // for the segment being bounded (= `slot.0 * 4096` on streaming;
    // 0 otherwise). The bounds entry points add this to their computed
    // chunk/block index so a single per-segment dispatch (4096 chunks /
    // 262144 blocks) targets exactly that slot's region of the flat
    // chunks/blocks/voxels buffers. See
    // `docs/orchestrate/streaming-world/03m-impl-bounds-and-w3.md`.
    bounds_chunk_index_offset: u32,
    // Row 4 (offset 64): 4 × u32.
    frame_index: u32,
    changed_chunk_count: u32,
    changed_block_count: u32,
    changed_voxel_count: u32,
};

// `chunkCalc.fx:13-20` HashValue struct.
// W4 (`15-design-c.md` §1.7) — chunk pair carries `(state, entity_y)`.
// Web-WebGPU migration: chunks is `array<vec2<u32>>` (was
// `texture_storage_3d<rg32uint, read_write>`) — the spec disallows
// `read_write` on `rg32uint`. The chunk_calc write site stores into `.x`
// only (`.y = 0` here; the entity pointer is W4-owned in
// `entity_update.wgsl`).
@group(0) @binding(0)
var<storage, read_write> chunks: array<vec2<u32>>;
@group(0) @binding(1)
var<storage, read_write> blocks: array<u32>;
@group(0) @binding(2)
var<storage, read_write> voxels: array<u32>;
@group(0) @binding(3)
var<storage, read_write> block_voxel_count: array<atomic<u32>>;
@group(0) @binding(4)
var<storage, read> segment_voxel_buffer: array<u32>;
@group(0) @binding(5)
var<storage, read_write> hash_map: array<HashValueSlot>;
@group(0) @binding(6)
var<uniform> params: ConstructionParams;

// `chunkCalc.fx:40` — the 65-entry hash-coefficient table (`31^(64-i) mod 2^32`).
// Declared as a separate storage buffer because WGSL uniforms can't be 65
// arbitrary u32s (uniform stride is 16 B per element for arrays). A ro storage
// is the idiomatic mirror — same access semantics as the C# `uint hashCoefficients[65]`
// effect parameter (single per-frame write, many reads). The CPU side
// (`hashing::hash_coefficients`) populates it identically to
// `BlockHashingHandler.cs:50-55`.
@group(0) @binding(7)
var<storage, read> hash_coefficients: array<u32>;
// streaming-world Phase 2.6 — window indirection table
// (`02c-design-windowed-slot-map.md` § E). `array_length(&window_indirection)
// > 1u` is the streaming-active gate (non-streaming presets bind a 1-u32
// placeholder).
@group(0) @binding(8)
var<storage, read> window_indirection: array<u32>;

// streaming-world Phase 2.6 — translate a window-local chunk-coord through
// the indirection table to its slot-indexed position in chunks_buffer.
fn streaming_chunk_index_cc(chunk_pos: vec3<u32>) -> u32 {
    if (arrayLength(&window_indirection) <= 1u) {
        return chunk_pos.x
             + chunk_pos.y * params.size_in_chunks.x
             + chunk_pos.z * params.size_in_chunks.x * params.size_in_chunks.y;
    }
    let chunks_per_seg: u32 = 16u;
    let seg_local = vec3<u32>(
        chunk_pos.x / chunks_per_seg,
        chunk_pos.y / chunks_per_seg,
        chunk_pos.z / chunks_per_seg,
    );
    let chunk_in_seg = vec3<u32>(
        chunk_pos.x % chunks_per_seg,
        chunk_pos.y % chunks_per_seg,
        chunk_pos.z % chunks_per_seg,
    );
    let local_pack = seg_local.x + seg_local.y * 16u + seg_local.z * (16u * 2u);
    let slot = window_indirection[local_pack];
    if (slot == 0xFFFFFFFFu) {
        return 0xFFFFFFFFu;
    }
    let chunk_in_seg_idx = chunk_in_seg.x
        + chunk_in_seg.y * chunks_per_seg
        + chunk_in_seg.z * chunks_per_seg * chunks_per_seg;
    return slot * 4096u + chunk_in_seg_idx;
}

// ─── boundsCommon.fxh helpers (inlined per file header note) ──────────────────

const MASK_MX: u32 = 0x3Du;
const MASK_PX: u32 = 0x3Eu;
const MASK_MY: u32 = 0x37u;
const MASK_PY: u32 = 0x3Bu;
const MASK_MZ: u32 = 0x1Fu;
const MASK_PZ: u32 = 0x2Fu;

// `groupshared uint cachedCell[64]` (`boundsCommon.fxh:13`).
var<workgroup> cached_cell: array<u32, 64>;

fn check_matching_bounds(
    neighbour: u32,
    cur_voxel: u32,
    shift_offset: u32,
    shift_count: u32,
    shift_mask: u32,
) -> u32 {
    var mask: u32 = 0u;
    let n0 = (neighbour >> (shift_offset + shift_count * 0u)) & shift_mask;
    let c0 = (cur_voxel  >> (shift_offset + shift_count * 0u)) & shift_mask;
    if (n0 >= c0) { mask = mask | (1u << 0u); }
    let n1 = (neighbour >> (shift_offset + shift_count * 1u)) & shift_mask;
    let c1 = (cur_voxel  >> (shift_offset + shift_count * 1u)) & shift_mask;
    if (n1 >= c1) { mask = mask | (1u << 1u); }
    let n2 = (neighbour >> (shift_offset + shift_count * 2u)) & shift_mask;
    let c2 = (cur_voxel  >> (shift_offset + shift_count * 2u)) & shift_mask;
    if (n2 >= c2) { mask = mask | (1u << 2u); }
    let n3 = (neighbour >> (shift_offset + shift_count * 3u)) & shift_mask;
    let c3 = (cur_voxel  >> (shift_offset + shift_count * 3u)) & shift_mask;
    if (n3 >= c3) { mask = mask | (1u << 3u); }
    let n4 = (neighbour >> (shift_offset + shift_count * 4u)) & shift_mask;
    let c4 = (cur_voxel  >> (shift_offset + shift_count * 4u)) & shift_mask;
    if (n4 >= c4) { mask = mask | (1u << 4u); }
    let n5 = (neighbour >> (shift_offset + shift_count * 5u)) & shift_mask;
    let c5 = (cur_voxel  >> (shift_offset + shift_count * 5u)) & shift_mask;
    if (n5 >= c5) { mask = mask | (1u << 5u); }
    return mask;
}

fn add_bounds_voxels_or_blocks(
    local_index: u32,
    mask: u32,
    direction_offset: i32,
    bounds_location: u32,
    state_location: u32,
    state_mask: u32,
    cur_cell: u32,
) -> u32 {
    let neighbour_idx = u32(i32(local_index) + direction_offset);
    let neighbour = cached_cell[neighbour_idx];
    var out = cur_cell;
    if (((neighbour >> state_location) & state_mask) == 0u) {
        if ((check_matching_bounds(neighbour, cur_cell, 0u, 2u, 0x3u) & mask) == mask) {
            out = cur_cell + (1u << bounds_location);
        }
    }
    return out;
}

fn compute_bounds_4(
    local_index: u32,
    pos_in_volume: vec3<i32>,
    state_location: u32,
    state_mask: u32,
    cur_cell_in: u32,
) -> u32 {
    var cur_cell = cur_cell_in;
    workgroupBarrier();
    for (var i: i32 = 0; i < 3; i = i + 1) {
        if (pos_in_volume.x > 0) {
            cur_cell = add_bounds_voxels_or_blocks(
                local_index, MASK_MX, -1, 0u, state_location, state_mask, cur_cell);
        }
        if (pos_in_volume.x + 1 < 4) {
            cur_cell = add_bounds_voxels_or_blocks(
                local_index, MASK_PX, 1, 2u, state_location, state_mask, cur_cell);
        }
        cached_cell[local_index] = cur_cell;
        workgroupBarrier();

        if (pos_in_volume.y > 0) {
            cur_cell = add_bounds_voxels_or_blocks(
                local_index, MASK_MY, -4, 4u, state_location, state_mask, cur_cell);
        }
        if (pos_in_volume.y + 1 < 4) {
            cur_cell = add_bounds_voxels_or_blocks(
                local_index, MASK_PY, 4, 6u, state_location, state_mask, cur_cell);
        }
        cached_cell[local_index] = cur_cell;
        workgroupBarrier();

        if (pos_in_volume.z > 0) {
            cur_cell = add_bounds_voxels_or_blocks(
                local_index, MASK_MZ, -16, 8u, state_location, state_mask, cur_cell);
        }
        if (pos_in_volume.z + 1 < 4) {
            cur_cell = add_bounds_voxels_or_blocks(
                local_index, MASK_PZ, 16, 10u, state_location, state_mask, cur_cell);
        }
        cached_cell[local_index] = cur_cell;
        workgroupBarrier();
    }
    return cur_cell;
}

// ─── chunkCalc.fx defines + groupshared state ─────────────────────────────────
//
// R26 (CPU page-table + GPU stateless lookup,
// `docs/orchestrate/farlands-precision/26-architecture-pagetable.md`) —
// physical-pool strides. ALL addresses in blocks/voxels are derived purely
// from these constants times (chunk_idx, block_in_chunk, voxel_in_block).
// CPU side (`crates/bevy_naadf/src/lib.rs`) mirrors these via the same SSoT
// constants; the `cpu_and_wgsl_chunk_index_agree` unit test pins parity.

const BLOCKS_PER_CHUNK: u32 = 64u;           // 4*4*4 blocks per chunk
const VOXEL_U32S_PER_BLOCK: u32 = 32u;       // 64 voxels / 2 voxels-per-u32
const CHUNKS_PER_SLOT: u32 = 4096u;          // 16^3 chunks per segment
// R26 Option E — per-chunk voxel budget (= 2 mixed blocks worth).
const VOXEL_U32S_PER_CHUNK_BUDGETED: u32 = 64u;
const MIXED_BLOCKS_PER_CHUNK_BUDGETED: u32 = 2u;

const EMPTY_BLOCK: u32 = 0x0u;
const BLOCK_STATE_CHILD: u32 = 2u;
const BLOCK_STATE_UNIFORM_EMPTY: u32 = 0u;
const BLOCK_STATE_UNIFORM_FULL: u32 = 1u;

// R26 — the hash-map / probe / PENDING busy-wait pathway is GONE. The
// open-addressing dedup was an artifact of the cursor allocator (the dedup
// curtailed cursor growth). Under R26 every block writes to its
// spatial-address; identical content writes the same bytes to the same
// address (no dedup needed).
//
// Legacy constants kept (PROBE_CAP, PENDING_BIT, PENDING_WAIT_CAP) — not
// referenced by the new shader path but kept for binary-stable definitions
// while the hash_map binding is layout-shared.

// `groupshared uint referenceBlock` / `bool isAllBlocksEqual` —
// classification flags (NOT allocators). `reference_block` holds thread-0's
// classification for divergence detection; `is_all_blocks_equal` is a 1-bit
// workgroup vote (= 1 iff every thread's classified block matched
// `reference_block`).
var<workgroup> reference_block: u32;
// `bool` is non-host-shareable in storage; use a u32 here (0/1) to model the
// HLSL `bool` cleanly under workgroup storage rules.
var<workgroup> is_all_blocks_equal: atomic<u32>;
// R26 Option E — per-chunk mixed-block budget classifier. Counts the
// number of mixed blocks emitted by the workgroup BEFORE the spatial-address
// voxel write. The first MIXED_BLOCKS_PER_CHUNK_BUDGETED mixed blocks emit
// their voxel content at spatial addresses; subsequent mixed blocks are
// degraded to UNIFORM_EMPTY (state=0, type=0) by the block-write step,
// preserving the rendered scene at coarse granularity. NOT AN ALLOCATOR —
// the WRITE address remains spatial; this counter only decides
// "promote-to-empty when over budget".
var<workgroup> mixed_block_counter: atomic<u32>;
// Each thread's mixed-rank (= the atomic-incremented count for THIS block
// among mixed blocks of the workgroup). Index = local_index.
var<workgroup> mixed_block_rank: array<u32, 64>;

// ─── R26 — spatial-address voxel write (replaces GetVoxelPointer cursor) ──────
//
// Under R26 (`26-architecture-pagetable.md`) there is NO GPU-side cursor
// allocator and NO hash-map dedup. Each block's voxel address is determined
// PURELY by the spatial coords (chunk_idx, block_in_chunk) — the
// page-table (window_indirection, uploaded by the CPU each frame) resolves
// `chunk_idx` from `chunk_pos`; chunk_calc then writes the block's voxel
// payload to `voxels[chunk_idx * VOXEL_U32S_PER_CHUNK_BUDGETED +
// rank * VOXEL_U32S_PER_BLOCK + i]` for the FIRST
// `MIXED_BLOCKS_PER_CHUNK_BUDGETED` mixed blocks in the workgroup.
//
// Q6 Option E (budget cap): chunks with > MIXED_BLOCKS_PER_CHUNK_BUDGETED
// mixed blocks have their excess blocks degraded to UNIFORM_EMPTY. The
// `mixed_block_counter` (workgroup-shared atomic) tracks per-chunk mixed
// rank; if rank ≥ budget, the block is degraded.
//
// The hash-map binding is preserved for layout compatibility but never read.

// R26 — pure-spatial voxel write for the rank-th mixed block in a chunk.
// `chunk_idx` is the page-table-resolved address (`streaming_chunk_index_cc`).
// `mixed_rank` is `[0, MIXED_BLOCKS_PER_CHUNK_BUDGETED)`; the caller MUST
// have rejected the write for ranks ≥ budget.
fn write_voxel_block_spatial(
    chunk_idx: u32,
    mixed_rank: u32,
    voxel_raw_start: u32,
) {
    let v_base = chunk_idx * VOXEL_U32S_PER_CHUNK_BUDGETED
               + mixed_rank * VOXEL_U32S_PER_BLOCK;
    for (var i: u32 = 0u; i < VOXEL_U32S_PER_BLOCK; i = i + 1u) {
        voxels[v_base + i] = segment_voxel_buffer[voxel_raw_start + i];
    }
}

// ─── Entry point 1: calc_block_from_raw_data — `chunkCalc.fx:117-181` ─────────

@compute @workgroup_size(4, 4, 4)
fn calc_block_from_raw_data(
    @builtin(local_invocation_id) local_id: vec3<u32>,
    @builtin(workgroup_id) group_id: vec3<u32>,
    @builtin(local_invocation_index) local_index: u32,
    @builtin(global_invocation_id) global_id: vec3<u32>,
) {
    let seg = params.segment_size_in_chunks;
    let chunk_index_in_segment =
        group_id.x + group_id.y * seg + group_id.z * seg * seg;
    let voxel_index_in_segment = chunk_index_in_segment * 2048u + local_index * 32u;

    let chunk_pos = group_id + params.chunk_offset;

    // All-same check (no hash — the R26 dedup is structural, not value-based).
    let first_voxel_type_comp = segment_voxel_buffer[voxel_index_in_segment];
    let first_voxel_type = first_voxel_type_comp & 0x7FFFu;
    var is_all_same: bool =
        (first_voxel_type_comp & 0xFFFFu) == (first_voxel_type_comp >> 16u);
    for (var i: u32 = 0u; i < 32u; i = i + 1u) {
        let voxel_comp = segment_voxel_buffer[voxel_index_in_segment + i];
        if (first_voxel_type_comp != voxel_comp) {
            is_all_same = false;
        }
    }

    // Per-block classification: uniform (full/empty) or mixed (CHILD).
    var block: u32;
    if (is_all_same) {
        let state = select(
            BLOCK_STATE_UNIFORM_FULL,
            BLOCK_STATE_UNIFORM_EMPTY,
            first_voxel_type == 0u,
        );
        block = first_voxel_type | (state << 30u);
    } else {
        // R26 — bits 0-29 of CHILD blocks are UNUSED (renderer derives voxel
        // address spatially). Set to 0 for cleanliness. The renderer's
        // descent uses (chunk_idx, block_in_chunk, mixed_rank) for the
        // voxel address; the only meaning of the block word's bits 0-29
        // for CHILD blocks is now the AADF decoration written by
        // `compute_voxel_bounds` below (which targets the SAME slot-relative
        // block address as our blocks[] write).
        block = (BLOCK_STATE_CHILD << 30u);
    }

    // Workgroup-shared seeds. Thread 0 initializes the classifier counter.
    if (local_index == 0u) {
        reference_block = block;
        atomicStore(&is_all_blocks_equal, 1u); // assume equal
        atomicStore(&mixed_block_counter, 0u);
    }
    workgroupBarrier();

    // `chunkCalc.fx:154-155` — divergence sentinel.
    if (block != reference_block || !is_all_same) {
        atomicStore(&is_all_blocks_equal, 0u);
    }

    workgroupBarrier();

    // R26 Option E — block-position-indexed voxel storage with budget cap.
    //
    // Each block writes its voxel content at the spatial address
    // `voxels[chunk_idx * VOXEL_U32S_PER_CHUNK_BUDGETED +
    //         local_index * VOXEL_U32S_PER_BLOCK + i]`, but ONLY IF
    // `local_index < MIXED_BLOCKS_PER_CHUNK_BUDGETED` (= 2). This matches
    // the renderer's spatial derivation:
    //     `voxels[chunk_idx * 64 + block_pos_flat * 32 + voxel_pair_u32]`
    // for `block_pos_flat ∈ [0, 2)`. Block positions 2..63 cannot have voxel
    // content stored under R26 Option E; if such a block is mixed, it is
    // DEGRADED to UNIFORM_EMPTY.
    //
    // This deterministic scheme replaces the atomic-rank assignment (which
    // would have required a lookup table from local_index → rank for the
    // renderer to recover the storage address). The cost: the renderer's
    // CHILD descent must check that `block_pos_flat < 2`; for higher
    // positions, the block has been promoted to UNIFORM_EMPTY at chunk_calc
    // time and the renderer's `(block_value >> 31) != 0` test (mixed check)
    // returns false naturally.
    let in_voxel_budget: bool = local_index < MIXED_BLOCKS_PER_CHUNK_BUDGETED;
    if (!is_all_same && !in_voxel_budget) {
        // Mixed but out-of-budget — promote to UNIFORM_EMPTY. The
        // workgroup-shared counter tracks degraded blocks for diagnostic
        // log readback (currently writes into a workgroup-local counter; a
        // future follow-up could surface it via a global storage buffer).
        block = (BLOCK_STATE_UNIFORM_EMPTY << 30u);
        atomicAdd(&mixed_block_counter, 1u);
    }
    workgroupBarrier();

    // Resolve chunk_idx via the page-table once per workgroup.
    // (Same chunk_pos for every thread — bandwidth-equivalent to a single
    // resolution.)
    let chunk_idx_local = streaming_chunk_index_cc(chunk_pos);

    // Thread 0 writes the chunks[chunk_idx] state pair.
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
            // R26 — bits 0-29 of CHILD chunks are UNUSED. The renderer
            // resolves block address spatially via `chunk_idx * 64 +
            // block_pos`; no pointer to encode.
            state = (BLOCK_STATE_CHILD << 30u);
        }
        if (chunk_idx_local != 0xFFFFFFFFu) {
            chunks[chunk_idx_local] = vec2<u32>(state, 0u);
        }
    }

    workgroupBarrier();

    // R26 — every thread writes its block at the spatial address
    // `blocks[chunk_idx * BLOCKS_PER_CHUNK + local_index]`. NO atomic
    // allocator. NO cursor. The block payload was either:
    //   - classified UNIFORM_FULL/EMPTY above (state in bits 30-31; type in
    //     bits 0-14), OR
    //   - classified CHILD with bits 0-29 = 0 (under R26).
    // If is_all_blocks_equal == 1, the chunk is uniform; we still write
    // the same uniform block to all 64 positions (idempotent — the
    // renderer's descent into uniform chunks doesn't read blocks anyway,
    // but the write keeps the buffer consistent for re-admission).
    if (chunk_idx_local != 0xFFFFFFFFu) {
        blocks[chunk_idx_local * BLOCKS_PER_CHUNK + local_index] = block;
    }

    // R26 — write voxel content for mixed blocks whose block_pos is in
    // the per-chunk voxel budget. Address derivation is pure-spatial:
    // `voxels[chunk_idx * 64 + local_index * 32 + i]`. The renderer
    // reads at the same address; same arithmetic both sides.
    if (!is_all_same && in_voxel_budget && chunk_idx_local != 0xFFFFFFFFu) {
        write_voxel_block_spatial(
            chunk_idx_local,
            local_index,                // = rank, by spatial-address convention
            voxel_index_in_segment,
        );
    }
}

// ─── Entry point 2: compute_voxel_bounds — `chunkCalc.fx:193-217` ─────────────
//
// vox-gpu-rewrite W5.3-fix Stage 1 — `block_index` is computed from a flat
// workgroup id that combines all three dispatch axes. The dispatch helper
// (`render/construction/chunk_calc.rs::dispatch_compute_voxel_bounds`) packs
// the 1D mixed-block count into a 3D dispatch shape (x, y, z) so the total
// `x * y * z` workgroups can exceed wgpu's per-axis 65535 limit. C# is 1D
// because DirectX 11's `(blockCount/64, 1, 1)` for a CPU-readback-informed
// `blockCount` fits the 65535 cap on the kinds of workloads C# emits at
// build-time; the Rust port has no mid-frame CPU readback and must cover the
// full-world worst case (chunks × 64 ≈ 2.1M blocks for the fixed world), so
// 3D distribution is the only way to dispatch the full set in one pass
// without per-axis violation. Extra workgroups past the real mixed-block
// count read zero blocks (the buffer is sized to the worst case and
// zero-initialised past the actual cursor); compute_bounds_4 on zero blocks
// is a correct no-op (the AADF bits stay zero).

// R26 — `compute_voxel_bounds` dispatches one workgroup per "mixed-block slot"
// (= per (chunk, block_in_chunk_in_budget) pair), with `block_in_chunk_in_budget`
// in [0, MIXED_BLOCKS_PER_CHUNK_BUDGETED) = [0, 2). The total dispatch shape
// under R26 is `chunks_per_slot * MIXED_BLOCKS_PER_CHUNK_BUDGETED = 4096 * 2
// = 8192` workgroups per slot (compared to OLD's 4096 * 64 = 262144).
//
// `params.bounds_chunk_index_offset` is the chunk-base index for the segment
// being bounded (= `slot.0 * 4096` on streaming, 0 otherwise). The workgroup
// id encodes `(chunk_in_seg_idx, block_in_chunk_in_budget)`:
//   chunk_in_seg_idx = global_workgroup_index / 2
//   block_in_budget  = global_workgroup_index % 2
// where global_workgroup_index = group_id.x + group_id.y * num_workgroups.x +
//                                group_id.z * num_workgroups.x * num_workgroups.y.

@compute @workgroup_size(64, 1, 1)
fn compute_voxel_bounds(
    @builtin(workgroup_id) group_id: vec3<u32>,
    @builtin(num_workgroups) num_workgroups_in: vec3<u32>,
    @builtin(local_invocation_index) local_index: u32,
) {
    let global_idx = group_id.x
        + group_id.y * num_workgroups_in.x
        + group_id.z * num_workgroups_in.x * num_workgroups_in.y;

    // `params.bounds_chunk_index_offset` = slot.0 * 4096 on streaming, 0
    // elsewhere. We dispatch over `chunks_per_slot * MIXED_BLOCKS_PER_CHUNK_BUDGETED`
    // workgroups per slot under R26.
    let chunk_in_seg_idx = global_idx / MIXED_BLOCKS_PER_CHUNK_BUDGETED;
    let block_in_budget  = global_idx % MIXED_BLOCKS_PER_CHUNK_BUDGETED;
    let chunk_idx = params.bounds_chunk_index_offset + chunk_in_seg_idx;

    // Voxel address under R26 Option E: chunk_idx * 64 + block_in_budget * 32
    // + voxel_pair. local_index ∈ [0, 64) selects one of 64 voxels (= 32
    // packed u32 pairs).
    let voxel_pair_idx = chunk_idx * VOXEL_U32S_PER_CHUNK_BUDGETED
                       + block_in_budget * VOXEL_U32S_PER_BLOCK
                       + (local_index / 2u);
    let cur_voxel_pair = voxels[voxel_pair_idx];
    let cur_voxel: u32 = select(
        (cur_voxel_pair >> 16u),
        (cur_voxel_pair & 0xFFFFu),
        (local_index % 2u) == 0u,
    );
    let orig_voxel = cur_voxel;
    let state = cur_voxel >> 15u;

    let voxel_pos_in_block = vec3<i32>(
        i32(local_index % 4u),
        i32((local_index / 4u) % 4u),
        i32((local_index / 16u) % 4u),
    );

    cached_cell[local_index] = cur_voxel;
    let updated = compute_bounds_4(local_index, voxel_pos_in_block, 15u, 0x1u, cur_voxel);
    cached_cell[local_index] = updated;

    // `chunkCalc.fx:210-211` — preserve full-voxel encoding (the state bit set
    // means "full"; the AADF write doesn't apply). The C# does this *after* the
    // `ComputeBounds4` loop, restoring `cachedCell[localIndex] = origVoxel`.
    if (state == 1u) {
        cached_cell[local_index] = orig_voxel;
    }

    workgroupBarrier();

    // Pack two voxels per u32 (`chunkCalc.fx:215-216`). Only even threads write.
    if (local_index % 2u == 0u) {
        let lo = cached_cell[local_index];
        let hi = cached_cell[local_index + 1u];
        voxels[voxel_pair_idx] = lo | (hi << 16u);
    }
}

// ─── Entry point 3: compute_block_bounds — `chunkCalc.fx:219-241` ─────────────
//
// vox-gpu-rewrite W5.3-fix Stage 1 — same flat-id pattern as
// `compute_voxel_bounds`. See its comment block above for the rationale.

@compute @workgroup_size(64, 1, 1)
fn compute_block_bounds(
    @builtin(workgroup_id) group_id: vec3<u32>,
    @builtin(num_workgroups) num_workgroups_in: vec3<u32>,
    @builtin(local_invocation_index) local_index: u32,
) {
    // streaming-world Phase 2.10 — per-segment scoping; see the matching
    // comment on `compute_voxel_bounds` above. Adds the slot's chunk-base
    // directly to the workgroup-id-derived `chunk_index` so a per-segment
    // dispatch of 4096 workgroups targets exactly that slot's chunks.
    let chunk_index = params.bounds_chunk_index_offset
        + group_id.x
        + group_id.y * num_workgroups_in.x
        + group_id.z * num_workgroups_in.x * num_workgroups_in.y;
    let block_index = chunk_index * 64u + local_index;

    let cur_block = blocks[block_index];
    let orig_block = cur_block;
    let state = cur_block >> 30u;

    let block_pos_in_chunk = vec3<i32>(
        i32(local_index % 4u),
        i32((local_index / 4u) % 4u),
        i32((local_index / 16u) % 4u),
    );

    cached_cell[local_index] = cur_block;
    let updated = compute_bounds_4(local_index, block_pos_in_chunk, 30u, 0x3u, cur_block);
    cached_cell[local_index] = updated;

    if (state != 0u) {
        cached_cell[local_index] = orig_block;
    }

    workgroupBarrier();

    blocks[block_index] = cached_cell[local_index];
}

// ─── Entry point 4: chunk_copy_to_cpu — DEFERRED to W4 ────────────────────────
//
// Per `15-design-c.md` §4.1 the design specifies W1 "ship the WGSL but DO NOT
// dispatch (W4 will)". The C# `chunkCopyToCpu` entry point
// (`chunkCalc.fx:183-191`) needs two additional bindings the production
// `construction_world_layout` does NOT carry (a `gpu_cpu_sync_buffer` rw
// storage + a small uniform with the `copyOffset`/`copyMaxCount`/`sizeInChunks
// X/Y` scalars). Adding those bindings to `construction_world_layout` would
// force every Phase-C compute pass (W1, W2, W3) to declare them even though
// only `chunk_copy_to_cpu` uses them.
//
// The clean seam: W4 ships `chunk_copy_to_cpu` either as a separate WGSL file
// or as an extended layout in its own merge — the same way W4 ships the
// `Rg32Uint` chunk-format widening. W1 documents the deferral here.
//
// The CPU equivalent of the GPU→CPU sync is already available without this
// shader: `WorldData.chunks_cpu` is the CPU mirror, populated by the CPU
// `aadf::construct::construct` path; W4 only needs `chunkCopyToCpu` when the
// production producer flips to GPU (regime-1 startup is the GPU-only path).
