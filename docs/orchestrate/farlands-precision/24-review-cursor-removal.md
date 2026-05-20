# Cursor-removal architecture — fresh-eyes review brief

You are a fresh-eyes reviewer for a /delegate orchestration's architectural design phase. You have **deliberately not** been given the full orchestration context or the design rationale — your value is catching assumptions the architect baked in. Read this brief + the design artefact + the source files. NOT the other orchestration docs.

## Artefact under review

`/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/docs/orchestrate/farlands-precision/23-architecture-cursor-removal.md`

Read it end-to-end.

**Do NOT read** `docs/orchestrate/farlands-precision/22-corruption-source-diagnosis.md`, `21-brute-force-summary.md`, `15-impl-v2.md`, `10-consolidated-fix.md`, `16-palette-recalibration.md`, `11-ssim-and-v1-diagnosis.md`, `01-context.md`, or any other orchestrate doc. Those contain prior rationale and would defeat the fresh-eyes pass.

You MAY read source files in `crates/bevy_naadf/src/` — and SHOULD — to verify every file:line claim in the design.

## What the design changes

The current production code has a CURSOR ALLOCATOR for GPU blocks + voxels storage: `chunk_calc.wgsl:447-477` calls `let new_base = atomicAdd(&block_voxel_count[1], 64u)` per mixed chunk, returning a global pointer into a 134M-u32 blocks buffer. The pointer is written into `chunks[chunk_idx].x = state_bits | (new_base & 0x3FFFFFFFu)`; the renderer at `ray_tracing.wgsl:319-321` follows that pointer to `blocks[]`. The cursor never resets at runtime (only one-shot seed at `mod.rs:1330-1337`). Over a long traversal (the gate's 5M walkback test), the cursor exhausts the buffer; subsequent allocations either OOB-wrap or alias prior live allocations; spawn-area chunks' pointers now decode to addresses other chunks claimed → visible corruption in `dist-5000000/03-spawn-after-walkback.png` (SSIM 0.14, well below the gate's 0.9 threshold).

The design proposes to REMOVE the cursor allocator and use slot-relative deterministic addressing for blocks. Each chunk's blocks live at `blocks[slot * BLOCKS_PER_SLOT + chunk_in_seg * 64 + block_pos]` — derived from `(slot, chunk_in_segment, spatial_position)`, not from a global cursor. The chunks_buffer.x field stops carrying a pointer; it carries only state bits + (per the architect) an "AADF-or-first-voxel-type-or-unused" payload. Voxels use a per-slot bump cursor that resets per dispatch (bounded, no cross-dispatch leak).

## Success criteria for the design

The design is acceptable iff:

1. **The cursor-driven cross-dispatch state-leak is genuinely eliminated.** No global atomic counter that accumulates across dispatches survives in any form. Per-dispatch local bumps are fine; what's forbidden is any counter that doesn't reset between dispatches.

2. **Slot-relative addressing is deterministic from `(slot, chunk_in_seg, block_pos)` alone.** No hidden state. Re-binding slot S to a different world segment overwrites the slot's region without coordinating with any other slot's region.

3. **The chunks_buffer.x encoding the design proposes is renderer-recoverable** — i.e., the renderer can reconstruct the necessary descent information from the new .x encoding without needing the dropped cursor pointer. Walk the renderer code at `ray_tracing.wgsl:319-321` and the descent path; verify the new encoding gives the renderer everything it needs.

4. **The voxel storage scheme** — whether slot-relative pre-allocation, bump-cursor reset per dispatch, or hybrid — is correct against the same criterion as blocks: no cross-dispatch accumulation.

5. **Memory budget claim verifiable.** The architect claims net GPU memory decreases by ~890 MiB. Verify against `crates/bevy_naadf/src/render/prepare.rs:365-391` and the design's new sizing. Realistic for typical desktop GPUs (≥4 GiB available)?

6. **v1 generation tag + v2 admissions queue + palette + SSIM gate are preserved.** The design must not silently break any of those. Specifically: any change to `chunks_buffer` writes must still respect the v2 admissions queue's per-slot per-generation dispatch contract.

7. **Test migration plan covers all `block_voxel_count_init` fixtures.** Grep for `block_voxel_count_init` in `crates/bevy_naadf/src/`; the design must address each affected test category (delete / migrate / unaffected).

8. **Bounds-pass rehabilitation claim holds.** The design claims `compute_block_bounds` writes at the slot-relative addresses that now become canonical. Verify by reading `chunk_calc.wgsl:511-516` and `:569-573`. Do the existing writes actually produce the value the renderer will need post-restructure, or does the bounds pass need its own modification?

## Specific things to scrutinise

- **Q1 chunks_buffer.x encoding** — the architect picked "state bits + AADF-or-first-voxel-type-or-unused (no pointer)". Verify this is sufficient for the renderer. Specifically, does the renderer need to know the "first voxel type" or just "is this chunk mixed", to descend? Read the `ray_tracing.wgsl` descent code carefully.

- **Q3 dedup decision (dropped)** — verify the bandwidth-cost claim. Compute against the GPU's memory bandwidth budget. If terrain has VERY high spatial coherence (e.g., uniform_full chunks all over a plain), dropping dedup multiplies block writes proportional to mixed-chunk-density. Is that acceptable at the design's claimed densities?

- **Q5 bounds-pass rehabilitation** — `voxel_bounds disabled on streaming` is fine if voxel_bounds isn't load-bearing; verify by reading what the renderer does with voxel-level AADFs (or whether it skips them anyway in streaming).

- **Q6 transition strategy (big-bang)** — the architect chose a) big-bang over b) staged. Big-bang is riskier; verify the design's mitigations (cleanly-bounded scope, tests still cover the new addressing, SSIM gate validates post-impl) are sufficient. Or flag if you think staged is safer.

- **The "bump-cursor reset per dispatch" voxel storage** — verify "per dispatch" is genuinely scoped to a single segment's chunk_calc invocation. If "per dispatch" means anything broader (per frame, per encoder), the cross-dispatch state-leak isn't eliminated, just narrowed.

## What you do NOT need to verify

- Whether R3 is genuinely a bug. Trust the bug exists.
- Precision Shape A-full / large-coord rewrite (separate concern).
- TAA / renderer-side state outside the cursor pointer path.
- The 50k pre-warm in `farlands_walkback.rs` (out of scope; preserves R1).
- The W3 chain (disabled in streaming per project state, separate concern).

## Deliverable (Write to disk)

Append to `docs/orchestrate/farlands-precision/25-review-cursor-removal-findings.md` (create), sections in order:

1. `## Verdict (2026-05-20)` — one line: PASS / PASS-with-amendments / FAIL. One paragraph summary.
2. `## Findings` — F1, F2, … bullets. Per finding: severity (high/med/low), design-file:line of the suspect claim + the underlying code-grounded reason, recommended amendment. If no findings, say so.
3. `## Cross-checks performed` — what you verified against source code. Numbered list.
4. `## Recommendation` — single sentence: "proceed to impl as-is" / "proceed to impl with amendments F1, F3" / "re-architect — find Fn is unresolvable in current shape".

## Hard rules

- Write the deliverable BEFORE returning.
- Verify every file:line claim in the design with Read or Grep.
- No code patches; you are not the implementer.
- Return one line: "Review complete; verdict <PASS/PASS-with-amendments/FAIL>; N findings (high: X / med: Y / low: Z); written to docs/orchestrate/farlands-precision/25-review-cursor-removal-findings.md."
