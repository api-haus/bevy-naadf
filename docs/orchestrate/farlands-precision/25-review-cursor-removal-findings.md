# Phase 25 — Fresh-eyes review of `23-architecture-cursor-removal.md`

## Verdict (2026-05-20)

**PASS-with-amendments.** The design correctly identifies the cursor-driven
cross-dispatch state-leak and the proposed slot-relative spatial addressing
for blocks + per-slot bump cursor for voxels is structurally sound and
satisfies the "fire-and-forget per slot" property. The new
`chunks_buffer.x` encoding for CHILD chunks (bits 0-29 unused) is
renderer-recoverable via the proposed `streaming_chunk_index_and_load`
paired helper, and the memory-budget claim (~890 MiB reduction) checks
out against `prepare.rs:365-391`. The verification plan is appropriate.
However the design contains one HIGH-severity internal contradiction
about `compute_voxel_bounds` (Q5 chosen disable vs file-by-file no-change),
one MED-severity gap in the file-by-file touch list (the Rust dispatcher
that actually fires `compute_voxel_bounds` is never touched), and several
LOW-severity documentation / off-by-one issues that the impl agent will
need clarified. Resolving F1 and F2 before impl is mandatory; the rest
can be folded into the impl dispatch.

## Findings

### F1 — Q5 decision contradicts the file-by-file touch list (HIGH)

Design file:line: `23-architecture-cursor-removal.md:696-699` (Q5 chosen:
disable `compute_voxel_bounds` on streaming) vs `23-…md:197-200` (#1
chunk_calc.wgsl `compute_voxel_bounds`: "No change to the addressing
math; only the comment block updates").

These cannot both be true. Code-grounded reason: `chunk_calc.wgsl:511-516`
computes `block_base = bounds_chunk_index_offset * 64u` then
`voxel_index = block_index * 64u + local_index` and reads/writes
`voxels[voxel_index / 2u]` — a fully **spatial** voxel address per
(chunk_idx, block_in_chunk, voxel_in_block). Post-R1 the voxel buffer
is **bump-allocated** at `slot * BUDGET + bump_offset`, NOT at the
spatial `chunk_idx * 4096` address. So if the dispatch fires, it
reads from spatial addresses (which contain bump-allocated payload
for the LOW-numbered slots — overlap-aliased data, not the right voxels
for the chunk_idx the bounds pass is computing for) and writes back
"bounds-updated" data that CORRUPTS the bump-allocated regions for
slots whose spatial address happens to land inside the voxels buffer
(slots 0-7 of the 128 MiB / 16 MiB-per-slot-spatial layout). For
slots 8-511 the writes are OOB and silently dropped (correctness-safe
but wasted GPU work).

Recommended amendment: extend the `mod.rs` touch list (#6) with an
explicit line "skip `chunk_calc::dispatch_compute_voxel_bounds(...)` at
`mod.rs:3425-3430` when streaming is active (gate on
`streaming_extract.streaming_mode_active` or equivalent)". Either that
or pick Q5 option (ii) and rewrite the shader to read voxel storage
via the block-encoded voxel pointer. The design picks (i) explicitly,
so the dispatcher gate is the fix — but it MUST be in the touch list,
not implied.

### F2 — `mod.rs` touch list omits the bounds-dispatch gate (MED)

Design file:line: `23-…md:335-355` (#6 mod.rs touch list).

Code-grounded reason: `mod.rs:3425-3430` and `mod.rs:3433-3438`
unconditionally dispatch `compute_voxel_bounds` and `compute_block_bounds`
per-segment on streaming. The design only mentions a comment update at
`mod.rs:3420-3438` (line 668-672 of the design). The voxel-bounds
dispatch must be conditionally skipped per F1. The block-bounds dispatch
stays (correct per design's Q5 final paragraph) but the touch list
should explicitly state "block_bounds dispatch unchanged, voxel_bounds
dispatch removed/gated for streaming".

Recommended amendment: add a sub-bullet to #6 listing the precise
edit at `mod.rs:3425-3430`.

### F3 — Edit-path cursor mirror race with chunk_calc bump (MED)

Design file:line: `23-…md:734-758` (Q7 `world_change.wgsl` path).

Code-grounded reason: under the OLD cursor allocator, the CPU mirror of
`block_voxel_count` (in `aadf/edit.rs:237-249, 250-258`) was the
authoritative cursor — the CPU advanced it in `process_edit_batch` and
the GPU producer was seeded to continue from the same value. There was
ONE cursor, and the CPU + GPU shared a synchronised mental model.

Under R1, chunk_calc's bump cursor is **GPU-side only** (the design's
`atomicAdd(&slot_voxel_cursors[slot_idx], 32u)` at `chunk_calc.wgsl`
line 330 replacement). The CPU mirror at `aadf/edit.rs` is now a
**second, separate** mirror tracking ONLY the edit-staging path's
allocations. If a slot is freshly admitted (chunk_calc fires, bumps the
GPU cursor) and the SAME frame an edit lands on that slot needing a
new voxel slot, the CPU mirror starts at 0 (the reset value) while
the GPU cursor is at, say, 16 * 8 * 32 = 4096 u32. The CPU stages an
edit at offset 0, the GPU writes the edit at offset 0 — clobbering
chunk_calc's mixed-block voxel data.

Two resolution paths:
- (a) CPU readback of `slot_voxel_cursors[slot]` after chunk_calc
  submits, before the next edit stage. Adds a per-edit-frame GPU→CPU
  round-trip latency (one-frame lag at minimum), but is correct.
- (b) CPU mirror the GPU semantics exactly: on every chunk_calc
  admission, the CPU re-simulates chunk_calc's get_voxel_pointer logic
  (count mixed blocks via CPU mirror of noise output, bump CPU cursor
  by 32 × mixed_block_count). Faster but requires a CPU mirror of the
  noise output (which the CPU NAADF construct path does have for
  non-streaming, but the streaming preset's GPU-only producer was
  designed to avoid the CPU mirror entirely).

The design's Q7 line 753-756 says "CPU mirror of `block_voxel_count`
just becomes a per-slot mirror. Minimal diff: ~20-40 lines in
`aadf/edit.rs`" — this understates the synchronisation problem.

Recommended amendment: add a section explicitly addressing CPU/GPU
cursor synchronisation for the edit path under the new bump-cursor
model. Either resolve (a) or (b) and document the choice. If the
streaming preset does not currently support runtime edits (the W2
chain is documented as "disabled in streaming"), say so explicitly
and out-of-scope the edit-path resynchronisation entirely. The brief
out-of-scopes the W3 chain ("disabled in streaming per project state")
— similar treatment for W2 would close this finding.

### F4 — Bind-count off-by-one in #6 touch list (LOW)

Design file:line: `23-…md:354` ("extend the `construction_world_layout`
(8 bindings → 9 bindings)").

Code-grounded reason: `chunk_calc.rs:64-97` shows the layout already
has 9 bindings (0 through 8, including `window_indirection` at 8).
The R1 addition makes it 10 bindings (0 through 9), not "8 → 9".

Recommended amendment: change "8 bindings → 9 bindings" to
"9 bindings → 10 bindings". Mechanical.

### F5 — `current_slot()` derivation for non-streaming is under-specified (LOW)

Design file:line: `23-…md:119-121` ("Where `current_slot()` is derived
from the workgroup's chunk position via
`streaming_chunk_index_cc(chunk_pos) / 4096u` for streaming, `0u` for
non-streaming").

Code-grounded reason: `chunk_calc.wgsl:142-168` shows
`streaming_chunk_index_cc` returns flat-coord
`chunk_pos.x + chunk_pos.y * size_in_chunks.x + ...` on non-streaming
when `arrayLength(&window_indirection) <= 1u`. Dividing that by 4096
gives a non-zero, non-meaningful value (e.g. chunk at (0,0,1) in a
256×32×256 world = 65536 / 4096 = 16). The proposed indexer of
`slot_voxel_cursors[current_slot()]` would either index out of bounds
(non-streaming binds a 1-element cursor array) or read garbage.

The design's likely intent: gate the derivation on
`arrayLength(&slot_voxel_cursors) == 1u` (or
`arrayLength(&window_indirection) <= 1u`) and clamp to 0u — same
short-circuit pattern as `streaming_chunk_index_cc` itself. But this
isn't spelled out; the impl agent will have to invent the gate.

Recommended amendment: add an explicit WGSL helper for
`current_slot()`:
```
fn current_slot(chunk_pos: vec3<u32>) -> u32 {
    if (arrayLength(&slot_voxel_cursors) <= 1u) { return 0u; }
    let chunks_per_seg: u32 = 16u;
    let seg_local = vec3<u32>(chunk_pos.x / chunks_per_seg, …);
    let local_pack = seg_local.x + seg_local.y * 16u + seg_local.z * 32u;
    return window_indirection[local_pack];  // = slot index
}
```
This avoids dividing a flat-coord value by 4096 (which is semantically
incorrect on non-streaming).

### F6 — Big-bang transition adds R3 SSIM dependence on impl fidelity (LOW)

Design file:line: `23-…md:708-732` (Q6 big-bang transition).

Code-grounded reason: the R3 SSIM gate (the central impl-success
criterion at `23-…md:903-912`) is a 600s integration test. A big-bang
impl that fails any one of the ~10 ULP-precise changes (the renderer
descent path, the bounds-dispatch gate, the cursor reset timing, the
encoder ordering, the bind-group layout update across both shaders,
etc.) can cause SSIM=0 garbage that's hard to bisect inside one
1000-line patch.

The design's mitigation ("the unit-test suite catches encoding-mismatch
in milliseconds") is correct IF the 4 new unit tests at
`23-…md:870-892` actually cover every load-bearing invariant. The
proposed tests cover:
- slot_voxel_cursor reset on dispatch ✓
- spatial block address per chunk ✓
- voxel overflow sentinel ✓
- renderer treats sentinel as uniform-empty ✓
- compute_block_bounds preserves voxel pointer ✓

They do NOT cover:
- the renderer's CHILD-branch descent under the new encoding (the
  paired-helper `streaming_chunk_index_and_load` correctness).
- the bind-group layout's binding-9 actually getting bound by the
  bind-group descriptor on both code paths (chunk_calc + world_change).
- per-slot bump-cursor reset across MULTIPLE consecutive dispatches
  (test the bump on dispatch 2 doesn't leak from dispatch 1, even
  though the design says the reset zeros it before each dispatch).

These could each fail silently with the SSIM gate as the only
detector. Big-bang remains acceptable, but the test coverage gap is
real.

Recommended amendment: extend the proposed unit-test list with three
more tests:
- `renderer_descent_uses_paired_helper_index` — assert that the
  block-index the renderer computes for a fresh slot matches what
  chunk_calc wrote at `chunk_idx * 64 + ...`.
- `bind_group_layout_has_binding_9` — assert
  `construction_world_layout_descriptor()` returns 10 entries
  including slot_voxel_cursors.
- `slot_voxel_cursor_does_not_leak_across_dispatches` — bump the
  cursor on dispatch 1, run dispatch 2 (different slot) and verify
  dispatch 1's slot cursor is reset to 0 before dispatch 2 (or that
  dispatch 2's cursor is reset to 0 regardless of dispatch 1).

### F7 — Bandwidth ceiling calculation drops a factor (LOW)

Design file:line: `23-…md:576-587` (Q3 bandwidth cost).

Code-grounded reason: the design's "per-segment voxel-write bandwidth
at observed density" computes:
- "8 mixed-blocks per chunk × 16 mixed-chunks per slot × 32 u32 × 4 bytes
  = 16 KiB per segment".

Cross-check: 8 × 16 × 32 × 4 = 16,384 bytes = 16 KiB ✓. So at the
observed density the figure is correct.

Then: "Per-frame at 4 segments/frame admission rate: 16 KiB × 4 = 64 KiB/frame".

But: the per-slot **observed density** is "16 mixed chunks × 8 mixed
blocks per chunk", and the per-segment allocation is 4096 chunks.
So 16 mixed chunks in a slot is a sparsity factor of 16/4096 = 1/256.
The "16 KiB per segment" already accounts for sparsity — fine.

After dropping dedup, the multiplier the design claims is "2-5×" with
a "pessimistic ceiling 10×". 16 KiB × 10 = 160 KiB per segment × 4
segments/frame = 640 KiB/frame. Still trivial vs GPU bandwidth.

Independent worst-case check: at PATHOLOGICAL density (all 4096 chunks
mixed × all 64 blocks mixed × 32 u32 × 4 bytes) = 33 MiB per segment.
× 4 segments/frame = 132 MiB/frame voxel writes. Hits the 256 KiB/slot
budget cap → overflow sentinels fire → bounded-but-degraded rendering.

The design's bandwidth analysis is OK in expectation but the
**budget-cap fires under pathological terrain**. The design
acknowledges this (line 530-539) and the chosen sentinel handling is
sound; this is a LOW-severity flag because the design has a fallback
path, not a HIGH-severity one because the budget will be exceeded
in normal play.

Recommended amendment: none required — design is already sound.
Listed for completeness.

### F8 — `block_voxel_count_init` fixture count off-by-one (LOW)

Design file:line: `23-…md:610-628` (#8 tests migration ~6 fixtures).

Code-grounded reason: grepping `block_voxel_count_init` finds 7
occurrences in `crates/bevy_naadf/src/render/construction/mod.rs`:
- 4475 (validate_gpu_construction)
- 5355 (a diagnostic/report function — not a test fixture per se)
- 6229 (scaled)
- 6748 (multi-segment)
- 7465 (tile)
- 8028 (oasis)
- 9611 (W1 oracle)

The 5355 occurrence is in a diagnostic helper that allocates production
sizes for a report; if R1 is shipped, this code path will allocate
old-size buffers and produce a misleading report. Worth migrating
even though it's not a unit test.

Recommended amendment: note the 7th occurrence (mod.rs:5355) in the
test migration plan; treat it as the same shape as the test fixtures.

## Cross-checks performed

1. **`chunk_calc.wgsl:330` cursor-bump location** — verified at line 330
   `atomicAdd(&block_voxel_count[0], 64u)`. Matches design's claim.
2. **`chunk_calc.wgsl:457` cursor-bump location** — verified at line 457
   `atomicAdd(&block_voxel_count[1], 64u)`. Matches design.
3. **`chunk_calc.wgsl:447-477` chunks_buffer write** — verified at
   lines 447-477 the path is `state = new_base | (BLOCK_STATE_CHILD <<
   30u); chunks[chunk_idx] = vec2(state, 0u)`. Matches design.
4. **`chunk_calc.wgsl:497-552` compute_voxel_bounds spatial address** —
   verified at lines 511-516 `block_base = bounds_chunk_index_offset *
   64u; voxel_index = block_index * 64 + local`. **This is a SPATIAL
   address.** F1 hinges on this.
5. **`chunk_calc.wgsl:569-573` compute_block_bounds spatial address** —
   verified at lines 569-573 `block_index = chunk_index * 64u + local`.
   Matches design's claim that the renderer's spatial address aligns.
6. **`chunk_calc.wgsl:585-595` compute_block_bounds preserves voxel
   pointer** — verified at lines 585-595. For `state != 0u`
   (UNIFORM_FULL or CHILD), `cached_cell[local_index] = orig_block`
   preserves bits 0-29 intact. Design's claim holds.
7. **`ray_tracing.wgsl:317` CHILD branch test** — verified at line 317
   `(cur_node >> 31u) != 0u`. CHILD state = bit 31 set; matches design.
8. **`ray_tracing.wgsl:319-321` block-address compute** — verified at
   lines 319-321 `(cur_node & 0x3FFFFFFFu) + flatten_index(...)`. The
   design's replacement (spatial `chunk_idx * 64 + ...`) targets this.
9. **`ray_tracing.wgsl:331-333` voxel-address compute** — verified at
   lines 331-333. The block-encoded voxel pointer (bits 0-29 of the
   BLOCK value) stays — only the chunks_buffer pointer is removed.
10. **`world_data.wgsl:230-236` streaming_chunk_load signature** —
    verified at lines 230-236 returns `vec2<u32>` without the chunk
    index. Design's paired-helper need is real.
11. **`world_data.wgsl:166-200` streaming_chunk_index** — verified at
    lines 166-200. Non-streaming branch at 167-171 returns flat-coord.
    Streaming branch at 192-199 returns `slot * 4096 + chunk_in_seg`.
12. **`world_change.wgsl:122-123` binding-3** — verified
    `block_voxel_count` at binding 3. Layout change required mirrors
    chunk_calc.
13. **`world_change.wgsl:530, 582` change_pointer usage** — verified
    apply_block_change at line 530 reads `change_pointer =
    changed_blocks_dynamic[edit_base]` then writes `blocks[
    change_pointer + local_index]`. Pure CPU-supplied — design's Q7
    shape is correct.
14. **`prepare.rs:365-391` blocks_alloc_len / voxels_alloc_len** —
    verified at lines 365-391. Current `gpu_producer_enabled` path
    allocates `chunk_count * 64` blocks + `chunk_count * 128` voxels.
    Design's new sizing reduces voxels to `512 * 65536 = 128 MiB`
    while keeping blocks at 512 MiB. Net reduction: 1 GiB → 128 MiB
    voxels = 896 MiB saved. Matches design's "~890 MiB" within
    rounding.
15. **`construction/chunk_calc.rs:61-100` construction_world_layout
    descriptor** — verified at lines 61-100. Currently 9 bindings
    (sequential 0-8 with window_indirection at 8). Design's claim
    "8 → 9" is off-by-one (should be "9 → 10"). F4.
16. **`mod.rs:1326-1339` cursor seed** — verified at lines 1326-1339
    `write_buffer(&buf, 0, bytemuck::cast_slice(&[64u32, 64u32]))`.
    Matches design.
17. **`mod.rs:2280-2290` W2 placeholder** — verified at lines 2282-2290
    binds `block_voxel_count` as 8-byte placeholder for W2. Matches
    design.
18. **`mod.rs:3235-3463` per-segment dispatch loop** — verified at lines
    3235-3463. `for (world_seg, slot, slot_gen) in admissions.iter()`,
    each iteration builds a fresh encoder + submits. Per-dispatch
    cursor reset (before encoder build) is correctly scoped.
19. **`mod.rs:3425-3430` compute_voxel_bounds dispatch** — verified
    fires unconditionally per-segment on streaming. F1 + F2 hinge.
20. **`mod.rs:3433-3438` compute_block_bounds dispatch** — verified
    fires unconditionally per-segment. Stays in R1 per design's Q5
    final paragraph (line 700-706).
21. **`mod.rs:4475, 5355, 6229, 6748, 7465, 8028, 9611`
    block_voxel_count_init fixtures** — verified 7 occurrences. F8.
22. **`aadf/edit.rs:237-258 process_edit_batch`** — verified at lines
    237-258 takes/returns `(voxel_cursor, block_cursor)`. CPU mirror
    pattern. F3 hinges.
23. **`streaming/noise_dispatch.rs:990-1040`
    clear_streaming_bound_slots** — verified at lines 990-1040. Clears
    32 KiB of `chunks_buffer` per slot (not blocks/voxels). Design's
    "becomes redundant" claim is correct: chunk_calc itself
    overwrites every chunk in the slot. Safe to leave for cleanup
    follow-up.
24. **`lib.rs:248, 254, 264` world size constants** — verified
    `WORLD_SIZE_IN_SEGMENTS = (16, 2, 16)`, segment_size_in_groups = 4,
    `WORLD_SIZE_IN_CHUNKS = (256, 32, 256)`. 16*2*16 = 512 slots,
    4096 chunks/slot, 2,097,152 total chunks. Matches design's table.
25. **Overflow sentinel collision check** — verified.
    `VOXEL_BUDGET_PER_SLOT_U32 = 65536`, max addr =
    `512 * 65536 - 32 = 33,554,400 ≈ 2^25`. Sentinel `0x3FFFFFFFu =
    2^30 - 1 = 1,073,741,823`. No collision risk.

## Recommendation

**Proceed to impl with amendments F1, F2, F3 resolved first.** F1 is
the load-bearing contradiction — the design tells the impl agent to
"disable compute_voxel_bounds on streaming" AND "leave compute_voxel_bounds
unchanged" simultaneously. Pick one; the rest of the design assumes (i)
and the dispatcher gate at `mod.rs:3425-3430` is the necessary edit. F2 is
the touch-list correction that makes F1's resolution actionable. F3
needs an explicit answer for the W2 edit-path cursor mirror — if W2 is
out-of-scope for streaming (as W3 already is), say so in the design;
otherwise the impl agent will silently break the edit path under
streaming. F4-F8 are mechanical / documentation fixes that can be
folded into the impl dispatch's first draft without re-architecting.
