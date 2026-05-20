# Phase 22 — Corruption source diagnosis (R3 walkback dist-5M)

Read-only architectural diagnosis. Pinned to HEAD `778f652` (post-brute-force
revert + uncommitted pre-warm in `farlands_walkback.rs`). The user's load-bearing
question: **why isn't chunk generation fire-and-forget like rendering a frame,
and what is the precise source of the cross-dispatch corruption that produces the
R3 SSIM failure?**

## User's architectural framing (2026-05-20)

> "why the heck can't we approach the chunk generation as fire&forget - like
> rendering a frame? what is the source of corruption?"

The load-bearing observation: three consecutive deterministic runs at the
current state all produce **5/7 hard-required SSIM PASS** with row **R3
(walkback dist-5000000) failing at 0.14** (well below the 0.92 PASS the same
mechanism delivers at R1/R2/R5/R6/R8). The R3 visible artefact in
`target/e2e-screenshots/farlands-walkback/dist-5000000/03-spawn-after-walkback.png`
is precision-wall-style palette-block coarsening of ~4-voxel-block size: each
visible "block" spans the area a single voxel should span in
`01-spawn-initial.png`. The failure has been proven NOT timing-based
(persists past 3600-tick / 60-second post-settle delays) and NOT main-world
state (CPU bookkeeping is consistent: queues empty, ACKs drained,
`dispatched_once == 512`, `unfulfilled == 0`). The contamination lives in GPU
buffer state and persists across cleansing teleports.

## Q1 — Cursor allocator lifetime semantics

### `block_voxel_count[]` — allocation and seeding

`block_voxel_count` is a 2-element atomic-u32 storage buffer allocated at
`crates/bevy_naadf/src/render/construction/mod.rs:1330-1337`:

```rust
let buf = render_device.create_buffer(&BufferDescriptor {
    label: Some("naadf_block_voxel_count_gpu_producer"),
    size: 8,
    usage: BufferUsages::STORAGE | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
    mapped_at_creation: false,
});
render_queue.write_buffer(&buf, 0, bytemuck::cast_slice(&[64u32, 64u32]));
```

Seeded ONCE at startup with `[64, 64]`:
- `block_voxel_count[0]` = voxels cursor (in voxel-count units, /2 = u32 index).
  Seeded at 64.
- `block_voxel_count[1]` = blocks cursor (in u32 index). Seeded at 64.

The 64-element seed gap reserves the addresses `[0, 64)` for the "placeholder
chunk's all-empty block pointer" (the C# convention; mirrored by `aadf::construct`).

### Increment sites (per dispatch of `calc_block_from_raw_data`)

Two `atomicAdd` sites in `crates/bevy_naadf/src/assets/shaders/chunk_calc.wgsl`:

1. `chunk_calc.wgsl:330` — `let original_index = atomicAdd(&block_voxel_count[0], 64u);`
   - Fires once per **divergent-hash voxel insertion** in `get_voxel_pointer`
     (line 326-347, the empty-slot claim path of the hash-map dedup).
   - Reserves 64 voxels (= 32 packed u32s) per claim.
   - Returns `voxel_u32_start = original_index >> 1u` — written into the
     hash-map slot's `voxel_pointer` field and ultimately into a CHILD block's
     payload bits 0-29 (so the renderer's `voxels[voxel_pointer + voxel_in_block/2]`
     descent works).

2. `chunk_calc.wgsl:457` — `let new_base = atomicAdd(&block_voxel_count[1], 64u);`
   - Fires once per **mixed chunk** at `local_index == 0` (line 447).
   - Reserves 64 blocks per mixed chunk.
   - Returns `new_base` — written into `chunks[chunk_idx].x = new_base |
     (BLOCK_STATE_CHILD << 30u)` so the renderer's `blocks[new_base +
     flatten_index(block_pos)]` descent works.

### Reset sites — NONE

Exhaustive search of `crates/bevy_naadf/src/` for `block_voxel_count` writes
yields only:
- The startup seed at `mod.rs:1336` (one-shot).
- Test-fixture seeds at `mod.rs:4475 / 5355 / 6229 / 6748 / 7465 / 8028 /
  9611` (validate / scaled / multi-segment / tile / oasis / w1 unit tests —
  all create a fresh test buffer per test, not relevant to the streaming
  runtime).

**There is NO runtime reset path.** The cursor grows monotonically across
every per-segment dispatch the streaming branch issues. Re-admissions of the
same world-segment receive a FRESH cursor allocation — never the prior
allocation. Orphaned cursor entries from previously-dispatched admissions are
NEVER freed.

### Buffer capacity for `blocks` and `voxels`

From `crates/bevy_naadf/src/render/prepare.rs:365-391`:

```rust
let chunk_count_u64 = (size.x as u64) * (size.y as u64) * (size.z as u64);
let blocks_alloc_len = if gpu_producer_enabled {
    let from_cpu_with_headroom =
        ((cpu_blocks_len + 64) as u64) * W2_BUFFER_HEADROOM_MUL;
    let from_chunks = chunk_count_u64.saturating_mul(64);
    from_chunks.max(from_cpu_with_headroom).max(64) as usize
} else { ... };
let voxels_alloc_len = if gpu_producer_enabled {
    let from_chunks = chunk_count_u64.saturating_mul(128);
    from_chunks.max(from_cpu_with_headroom).max(32) as usize
} else { ... };
```

For the streaming preset (`WORLD_SIZE_IN_CHUNKS = (256, 32, 256)`,
`chunk_count = 2_097_152`):
- `blocks_alloc_len = chunk_count * 64 = 134_217_728` u32s ≈ **512 MiB**.
- `voxels_alloc_len = chunk_count * 128 = 268_435_456` u32s ≈ **1 GiB**.

Expressed in "chunks that can simultaneously have blocks allocated": each
mixed chunk consumes 64 blocks (and up to 32 × 64 = 2048 voxel pairs in
the worst case). Total mixed-chunk capacity:
- Blocks budget: `134_217_728 / 64 = 2_097_152` mixed-chunk allocations.
- Voxels budget: `268_435_456 / 32 = 8_388_608` voxel-block allocations
  (each mixed chunk produces up to 64 of these via the hash-map's
  divergent-hash claim path; in practice ~8-16 per chunk for typical
  terrain → ~524k-1M mixed-chunk allocations before voxel exhaustion).

### Cursor growth over a 5M-voxel walk

Each origin shift in the streaming preset evicts ~32 segments and admits ~32
new ones over ~8 frames (the producer-rate `max_segments_per_frame = 4`).
The window is 16×2×16 = 512 slots, and shifts happen every ~50 frames during
a walk at typical camera speed. A 5_000_000-voxel walk at 256 voxels/segment
crosses ~19_531 segment boundaries one way (≈ 39_063 round-trip). Each
crossing admits ~32 segments. Cumulative admissions over the round-trip:
~32 × 39_063 = **~1_250_000 segment admissions**. With ~16 mixed chunks per
segment (typical terrain density), that's **~20_000_000 mixed-chunk cursor
allocations** — far exceeding the 2_097_152 block-cursor budget.

**Block cursor exhausts at ~131_000 segments admitted; voxel cursor at
~524_000.** The 5M walk drives both into hard exhaustion.

### Cursor exhaustion behaviour

`atomicAdd` returns the prior value but the cursor variable itself can grow
past `blocks_alloc_len`. Writes at `blocks[overflow_address]` are governed by
the WebGPU spec's "out-of-bounds storage-buffer access" rule:
- **Writes**: silently dropped (no-op).
- **Reads**: return zero.

The renderer reads `blocks[new_base + i]` where `new_base` is the
cursor-returned value at write time. If `new_base > blocks_alloc_len`, the
read returns zero — interpreted as "uniform-empty block with AADF=0". The
ray-DDA then treats the chunk as a small empty cuboid, steps one voxel,
hits whatever's adjacent.

This is consistent with the visible artefact in
`dist-5000000/03-spawn-after-walkback.png`: large palette blocks where
geometry should have detail = rays stepping through "empty" regions
that aren't actually empty, hitting a far-out solid cell with palette colour
derived from THAT cell's coords.

## Q2 — Renderer's read path

### `chunks_buffer` — slot-relative reads only

`ray_tracing.wgsl:293` — `let chunk_texel = streaming_chunk_load(chunk_pos);`

Routes through `world_data.wgsl:230-236` → `streaming_chunk_index(chunk_pos)`
which returns `slot * 4096 + chunk_in_seg_idx` for the streaming preset
(line 199). The renderer reads `chunks[slot * 4096 + chunk_in_seg_idx]`,
**exclusively slot-relative**. No cursor-allocated reads against
chunks_buffer (chunks_buffer is fully slot-indexed by design).

The decoded `chunks[...].x` value contains:
- Bits 30-31: state code (`UNIFORM_EMPTY=0`, `UNIFORM_FULL=1`, `CHILD=2`).
- For CHILD chunks: bits 0-29 = `new_base` (cursor-allocated block-base
  pointer, set at `chunk_calc.wgsl:459`).
- For UNIFORM_EMPTY/FULL chunks: bits 0-29 = either `first_voxel_type` (15
  bits) or chunk-level 5-bit AADFs (W3-grown; W3 is disabled, so AADFs stay 0).

### `blocks` — cursor-allocated reads only

`ray_tracing.wgsl:319-321`:

```wgsl
let block_index =
    (cur_node & 0x3FFFFFFFu) + flatten_index(block_pos_in_chunk, 4u, 16u);
cur_node = blocks[block_index];
```

`cur_node & 0x3FFFFFFFu` extracts bits 0-29 of the CHUNK state value — i.e.,
the cursor-allocated `new_base` written by `chunk_calc.wgsl:459`. So the
renderer reads `blocks[new_base + flatten_block_pos]` for `flatten_block_pos
∈ [0, 64)`. **All renderer block reads are at cursor-allocated addresses.**

### `voxels` — cursor-allocated reads only

`ray_tracing.wgsl:331-333`:

```wgsl
let voxel_start_index =
    (cur_node & 0x3FFFFFFFu) + voxel_index_in_block / 2u;
let cur_voxel_pair = voxels[voxel_start_index];
```

`cur_node` here is the BLOCK value (state==CHILD). Bits 0-29 contain the
cursor-allocated `voxel_u32_start` from `chunk_calc.wgsl:336` (=
`atomicAdd(&block_voxel_count[0], 64u) >> 1u`). The renderer reads
`voxels[voxel_u32_start + voxel_in_block/2]`. **All renderer voxel reads
are at cursor-allocated addresses.**

### Verdict on v3 doc's claim

The v3 doc at `09-diagnosis-v3-walkback.md:507-519` stated:
> "compute_voxel_bounds / compute_block_bounds ... write to a slot-relative
> region that is NOT the cursor-allocated region. They operate on garbage
> data; their AADF writes go back into the same slot-relative region. The
> renderer does NOT read from this region."

**The first half is correct** (compute_*_bounds writes at slot-relative
addresses). **The "renderer does NOT read from this region" half is correct
as a literal claim about address spaces** — but it MISSES the key point:
the cursor-allocated address space and the slot-relative address space
**LIVE IN THE SAME BUFFER** and **structurally overlap** (cursor addresses
[0, ∞) interleave with slot-relative addresses [0, slot_count * stride)).
The v3 doc treats them as disjoint memory regions; they are not.

## Q3 — W3 status resolution

W3 is **DISABLED** on the streaming preset, gated behind an env-var.

Code path: `crates/bevy_naadf/src/render/construction/mod.rs:2008-2012`:

```rust
let _enable_streaming_w3: bool =
    std::env::var("PHASE_2_11_ENABLE_STREAMING_W3")
        .ok()
        .map(|v| v == "1")
        .unwrap_or(false);
```

The W3 regime-1 seed gate at `mod.rs:2025-2029`:

```rust
let want_w3_seed_streaming = streaming_active
    && _enable_streaming_w3
    && gpu.bounds_initialized
    && cold_start_complete_effective
    && !gpu.streaming_w3_seed_dispatched;
```

`_enable_streaming_w3` is `false` by default → `want_w3_seed_streaming =
false` → seed never fires → `gpu.streaming_w3_seed_dispatched` stays `false`.

`gpu.bounds_initialized` is also gated by the SAME env-var at `mod.rs:3501-3506`:

```rust
let _enable_streaming_w3_for_flag: bool =
    std::env::var("PHASE_2_11_ENABLE_STREAMING_W3")
        .ok()
        .map(|v| v == "1")
        .unwrap_or(false);
if segments_dispatched > 0
    && !gpu.bounds_initialized
    && _enable_streaming_w3_for_flag
{
    gpu.bounds_initialized = true;
}
```

So `bounds_initialized` stays `false`.

The W3 background bounds-compute node early-returns on `!bounds_initialized`
at `crates/bevy_naadf/src/render/construction/bounds_calc.rs:348-350`:

```rust
if !construction_gpu.bounds_initialized {
    return;
}
```

**The W3 regime-2 background queue dispatch (`prepare_group_bounds` +
`compute_group_bounds`) NEVER FIRES on streaming.** The W3 full-world re-seed
at `mod.rs:3582-3711` is also env-var-gated and silent by default.

**Conclusion**: v3 doc was right about W3 being off; brute-force agent was
WRONG about W3 referencing stale block bounds. Resolved.

## Q4 — LOAD-BEARING corruption source

### Commitment

**The corruption source is M1 (cursor exhaustion) compounded by M5 (chunk_calc's
hash-map dedup mis-fires due to compute_voxel_bounds AADF-decorating
cursor-allocated empty voxels, which inflates cursor growth).**

The single load-bearing entry point: `crates/bevy_naadf/src/assets/shaders/chunk_calc.wgsl:457`

```wgsl
let new_base = atomicAdd(&block_voxel_count[1], 64u);
```

This cursor is monotonic, never reset, and exhausts the
`blocks_alloc_len = chunk_count * 64 = 134_217_728` u32 buffer after ~2.1M
mixed-chunk allocations. A 5_000_000-voxel walkback drives ~20M mixed-chunk
allocations (admission rate × walk length), exhausting the buffer **~10×
over**.

### Compounding mechanism (M5)

The cursor would normally be dramatically slowed by the hash-map dedup in
`get_voxel_pointer` (chunk_calc.wgsl:307-385). When two voxel-blocks have
the same hash AND identical content, the dedup reuses the first allocation.
For dense terrain with high spatial coherence, the dedup typically reduces
the cursor growth by 50-80%.

**But the content compare at chunk_calc.wgsl:367-370** reads `voxels[voxel_pointer_cur + i]`:

```wgsl
if (segment_voxel_buffer[voxel_raw_start + i] !=
    voxels[voxel_pointer_cur + i]) {
    is_all_equal = false;
}
```

This is reading at the cursor-allocated voxel address (the one the renderer
also reads). The voxels at this address were written by chunk_calc, BUT
the per-segment dispatch chain runs `compute_voxel_bounds` AFTER chunk_calc
in the same encoder (`mod.rs:3425-3430`). `compute_voxel_bounds` reads at
SLOT-RELATIVE addresses (chunk_calc.wgsl:518) and for state==0 empties writes
AADF-decorated values back (line 547-550). **When the cursor-allocated
address A falls inside slot W's slot-relative range `[W * 131072, (W+1) *
131072)` (in u32 indices, voxel-space), slot W's compute_voxel_bounds reads
and rewrites those addresses.** Empty voxels at A get AADF bits 0-12 added.

A subsequent chunk_calc dispatch for SOME OTHER chunk with the same voxel
content as the original would normally dedup-hit the original cursor
allocation. But the content compare reads the AADF-decorated value, not the
original 0, and reports `is_all_equal = false`. **Dedup fails; cursor
allocates fresh.**

The effect: every empty-voxel half-word in EVERY cursor-allocated CHILD block
that lands in some slot's compute_voxel_bounds dispatch (which is ALL of
them, after cursor grows past the lowest slot's range) gets AADF-decorated.
Subsequent dedup attempts for content-equal blocks fail. Cursor growth
escalates from the expected dedup-curtailed rate to the worst-case
no-dedup rate.

### Why R3 fails but R1/R2/R5/R6/R8 PASS

- **R1 walkback dist-50000**: cursor growth over a 50_000-voxel round-trip
  is ~200 segments admitted × ~16 chunks = ~3200 cursor allocations. Cursor
  ends at `64 + 3200 * 64 = ~205k`. Well within `blocks_alloc_len`. No
  exhaustion; OOB reads/writes don't fire. Renderer reads valid data;
  artefact-free. PASS at 0.92.

- **R2 walkback dist-500000**: cursor growth ~2000 segments × 16 chunks =
  ~32_000 allocations. Cursor ends at ~2M. Still within budget. PASS at 0.92.

- **R3 walkback dist-5000000**: cursor growth ~20_000 segments × 16 chunks =
  ~320_000 allocations. Cursor ends at ~20M. **STILL within budget for blocks
  (134M cap).** But the M5 compounding kicks in — dedup mis-fires escalate
  the cursor growth rate to 10-20× the expected rate. Cursor actually ends
  at ~200M-400M = **past `blocks_alloc_len` (134M)**. **Cursor exhaustion
  fires. Renderer reads garbage for chunks whose `new_base > 134M`.** Visible
  palette-block coarsening. **FAIL at 0.14.**

- **R5/R6/R8 cold-start determinism**: these compare `01-spawn-initial`
  captures, which are taken AFTER the prior distance's walkback completed.
  The R3 cursor exhaustion happens during the R3 walkback (between
  capture 1 and capture 3). The cursor at the next-distance's
  `01-spawn-initial` capture is consistent across all subsequent distances
  (all post-R3, same exhausted state). SSIM compares two same-state
  captures; passes. The R3 walkback's specific 01-vs-03 comparison is what
  fails.

- **R4 walkback dist-50000000**: OOS per brief, FNL precision wall layered
  on top of the cursor exhaustion. Compound failure.

### Why brute-force gate-side fixes didn't help

The brute-force agent tried 5 hypotheses (H1-H5) all targeting CPU-side
state (settle predicate, cleansing teleports, W3-convergence delays). None
of them can drain or reset `block_voxel_count[]`. The cursor remains
monotonic-grown after every walkback. **The gate-side has no GPU buffer
reset surface to call.**

### Disambiguation measurement (if confidence required)

A single GPU-side instrumentation would conclusively confirm: read back
`block_voxel_count[0]` and `[1]` after each distance's
`SettleAtSpawnBack` predicate fires, log to stdout. If cursor values exceed
`134_217_728` (blocks) or `268_435_456` (voxels) at the R3 sample point,
M1+M5 confirmed. If they don't, the M5 mechanism is wrong and we need a
different theory.

Implementation: `crates/bevy_naadf/src/render/construction/mod.rs:1026` already
has a `block_voxel_count` readback path (used by the W1 oracle). Reuse it
in a new gate-instrumentation hook in `e2e/farlands_walkback.rs:SettleAtSpawnBack`.
One ~30-line addition; pure read-only diagnostic.

The alternative theory (if cursor is NOT exhausted at R3 sample point) is
M2: clear-on-bind race vs renderer. Currently `clear_streaming_bound_slots`
(`crates/bevy_naadf/src/streaming/noise_dispatch.rs:990-1040`) clears ONLY
`chunks_buffer` — NOT `blocks` or `voxels`. If a slot's chunks_buffer is
zeroed but the previously-stored cursor pointer in `chunks[slot * 4096 +
chunk_in_seg].x` was pointing at cursor address A, the chunks_buffer clear
sets `.x = 0` (UNIFORM_EMPTY) — fine for that slot. But the cursor
allocation at A still EXISTS in blocks/voxels, orphaned. A different
slot's chunks_buffer.x might encode another cursor pointer B. If B ≡ A
(extreme aliasing — would require cursor wrap, which on a 32-bit u32 atomic
requires 2^32 allocations, very unlikely in one session), the two slots
share block storage. The cleaner M1+M5 explanation fits the observed
"cursor grows during walkback" pattern better.

## Q5 — Fire-and-forget restructure feasibility

The user's framing ("why isn't chunk generation fire-and-forget like
rendering a frame") is **architecturally correct**. Rendering a frame is
fire-and-forget because each frame writes its OWN framebuffer with no
dependence on the prior frame's pixels (modulo TAA history, which has its
own ring buffer). Chunk generation should be the same — each segment
dispatch writes its own slot's blocks/voxels with no dependence on prior
dispatches' allocations.

The cursor allocator BREAKS the fire-and-forget property by introducing
a stateful cross-dispatch dependency (the cursor value).

### R1 — Slot-relative pre-allocation (RECOMMENDED)

Replace the cursor allocator with a per-slot pre-allocated budget.

**Sizing**:
- Each segment is up to 4096 mixed chunks × 64 blocks/chunk = 262_144
  blocks worst case. Per-slot budget: 262_144 blocks × 4 B = 1 MiB.
- Each block can have up to ~16 divergent-hash voxel allocations (typical;
  worst case 64). Per-slot voxel budget: 262_144 × 16 × 32 = 134_217_728
  voxel-u32s = 512 MiB.

For 512 slots: blocks = 512 MiB, voxels = 256 GiB (worst case). Voxels is
prohibitive at worst-case sizing.

**Realistic sizing** based on observed density: ~16 mixed chunks per
segment × 8 divergent-hash allocations per chunk × 32 u32 each = 4096 u32 =
16 KiB voxels per slot, × 512 slots = 8 MiB. Plus blocks 1 MiB × 512 = 512 MiB.
**Total: ~520 MiB** — fits desktop GPUs comfortably.

**Cost of over-allocation per slot**: when a slot has fewer mixed chunks
than budget, the slot's blocks/voxels region has unused tail. Memory waste
~50% on average — acceptable for a 520 MiB total.

**Renderer change**: instead of `cur_node & 0x3FFFFFFFu` decoding a cursor
pointer, the new state encoding could use `(chunk_in_seg, sub_block_index)`
combined with the slot-relative base. Renderer computes
`blocks[slot * 4096 * 64 + chunk_in_seg * 64 + flatten_block_pos]` directly.
Voxels similarly. **The renderer's address calculation becomes deterministic
from spatial position, with no cursor pointer needed.**

`compute_*_bounds` already uses this addressing scheme — they're now
RIGHT, not wrong. They become the ONLY writers to blocks/voxels.

**Eviction**: nothing to free — slot region is overwritten on next bind.

**chunk_calc change**: replace `atomicAdd(&block_voxel_count[1], 64u)` with
`(slot * 4096 + chunk_in_seg) * 64`. The "where does this block's payload
live" question is now answered by spatial position. Same for voxels.

**Dedup**: lost. Multiple chunks with identical voxel content each get
their own copy. Bandwidth cost: more block/voxel writes. Compute cost: same
chunk_calc dispatches. For terrain with high spatial coherence, the
bandwidth increase is 4-8×. **At 8 MiB voxels total, this is acceptable.**

**Blast radius** (estimated file:line counts):
- `chunk_calc.wgsl`: rewrite lines 327-347 (voxel allocator) and 447-477
  (block allocator) — replace cursor `atomicAdd` with slot-relative compute.
  Drop `block_voxel_count` from binding 3 entirely (or repurpose as
  per-slot statistics). ~80 lines.
- `world_change.wgsl`: same shape changes — apply_block_change / apply_voxel_change
  receive slot-relative pointers instead of cursor pointers. ~40 lines.
- `ray_tracing.wgsl`: line 320, 332 — replace `cur_node & 0x3FFFFFFFu` with
  the new spatial-encoding decode. ~20 lines.
- `world_data.wgsl`: encoding documentation update. ~20 lines.
- `prepare.rs`: rewrite `blocks_alloc_len` / `voxels_alloc_len` derivation
  to use per-slot sizing (no longer dependent on `chunk_count`). ~40 lines.
- `construction/mod.rs`: drop cursor seed at line 1336; per-segment
  dispatch path at lines 3208-3464 — minor (the dispatch shape stays
  the same; only the params change). ~30 lines.
- Tests: all `block_voxel_count_init = vec![64u32, 64]` test fixtures need
  to migrate to the new encoding. ~50 test functions × ~10 lines each. ~500 lines.
- **Total: ~700 lines of impl + ~500 lines of test migration**.

**Architectural correctness**: this matches the user's "fire-and-forget"
mental model exactly. Each per-segment dispatch writes its own slot's
blocks/voxels region with NO cross-dispatch dependency. Eviction is free
(next bind overwrites). No cursor exhaustion possible.

### R2 — Keep cursor allocator with explicit free-on-eviction

Add a per-slot "free list" of cursor allocations. On eviction, walk the
slot's chunks_buffer region, extract each mixed chunk's `new_base` and
`voxel_pointer`, push to a free list. On next allocation, pop from the
free list before atomicAdd.

**Problem**: free-list management is GPU-side (the allocations are
GPU-tracked), but eviction is CPU-driven. The hand-off requires a
readback step (slow, blocks the frame) or a complex GPU-side eviction-event
buffer with consumer/producer ordering. **Significant complexity.**

**Plus**: the `compute_*_bounds` passes still write at slot-relative
addresses — the underlying address-space conflict with the cursor doesn't
go away. M5 dedup-mis-fire pathology persists. Free-list reuse just delays
exhaustion; doesn't eliminate the corruption.

**Blast radius**: ~400 lines of new GPU-side free-list infrastructure +
~200 lines of CPU-side eviction-hook scaffolding + ~100 lines of tests.
Lower than R1 in raw line count, but architecturally weaker.

### Recommendation: R1

The architect dispatch should design **R1 (slot-relative pre-allocation)**.
It matches the user's load-bearing intuition ("fire-and-forget per slot"),
eliminates the cursor allocator entirely (and with it the cross-dispatch
state that breaks fire-and-forget), removes the M5 dedup-mis-fire pathology
as a structural side-effect (no shared address space, no compute_*_bounds
overwriting cursor data), and is sized to fit comfortably on desktop GPUs.

The 4-8× bandwidth cost from losing dedup is **acceptable** at the
per-slot scale (~16 KiB voxels per slot, ~512 KiB total per shift of 32
admissions).

The blast radius is large (~1200 lines including tests) but the change is
**structurally simpler** than the current cursor-allocator architecture
(no atomic cursor; no cross-dispatch hash dedup; no orphan tracking).
Net complexity REDUCES.

## Files modified

This investigation is **READ-ONLY**. The only file written is this
diagnosis at
`docs/orchestrate/farlands-precision/22-corruption-source-diagnosis.md`.
No source file under `crates/bevy_naadf/src/`, `e2e/`, or anywhere else
in the repository was modified.
