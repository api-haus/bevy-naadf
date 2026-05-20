# streaming-edit-w2 orchestration

## Goal

Investigate and fix the W2 streaming-edit-path regression that surfaced as a
side-note from the R26 page-table impl
(`docs/orchestrate/farlands-precision/27-impl-pagetable.md` § "Side notes"
#5 + #6): the CPU edit-dispatch path produces cursor-based GPU buffer
addresses, but the post-R26 renderer reads from spatial addresses
(`chunk_idx * 64 + block_pos_flat` for blocks; `chunk_idx * 64 +
block_pos_flat * 32 + voxel_pair` for voxels), so on streaming presets edits
write to addresses the renderer doesn't read. Per the user's Q&A decisions
(2026-05-20), scope is **deep**: the fix includes both the CPU change-pointer
math AND the CPU mirror layout (`voxels_cpu` / `blocks_cpu`) so the editor's
mouse-pick `ray_traversal` remains coherent on streaming. The new e2e edit-gate
uses **content-decode of GPU buffers** (analytical, deterministic — no SSIM
threshold). The existing `farlands-walkback` SSIM gate must continue to PASS
7/7 hard-required across three consecutive runs (no R3 regression).

## Execution mode

**Distributed.** E2e-gate authoring discipline mandates a hard user-verification
gate between gate-authoring (captures) and fix-implementation; consolidated
mode runs uninterrupted and cannot accommodate that split. R3-regression risk
is high (prior 30-dispatch session's entire deliverable), making explicit phase
gates load-bearing over self-review.

## Agent groups

| Group | Owns | Group file |
|---|---|---|
| `audit` | Re-implementation audit (already complete) | `00-reuse-audit.md` |
| `context` | Canonical context bundle | `01-context.md` |
| `research` | Empirically verify the symptom; trace the W→R address divergence | `02-verification.md` |
| `design` | Diagnosis + fix plan + edit-gate spec (architect) | `03-design.md` |
| `impl-gate` | Implement the new edit-gate; pre-fix capture only; NO fix yet | `04-impl-gate.md` |
| `impl-fix` | Apply the W2 fix; run new edit-gate (must PASS) + `farlands-walkback` (3× 7/7 PASS) + cargo build/test | `05-impl-fix.md` |
| `review` | OPT-IN — only invoked if a phase escalates a flagged risk | n/a |

## Phase checklist

- [x] Step 0 — handoff read; worktree state captured
- [x] Step 1 — scoping
- [x] Step 2 — re-implementation audit (`00-reuse-audit.md`)
- [x] Step 2.5 — mode selected (distributed)
- [x] Step 3 — method preview presented
- [x] Step 4 — architectural Q&A (scope: deep; gate metric: content-decode)
- [x] Step 5 — shared-context files (`README.md`, `01-context.md`)
- [x] Step 6a — checkpoint commits (multiple — one per substantive dispatch)
- [x] Step 6b — research dispatch (empirical verification) → `02-verification.md`
- [x] Step 6c — design dispatch (architect) → `03-design.md`
- [x] Step 6d — impl-gate dispatch (rounds 1-4) → `04-impl-gate.md`
- [x] Step 6e — user verifies edit-gate pre-fix capture (4 rounds: gate authored → camera-walk fix → 50k pre-warm → walkback + birdseye + cube)
- [x] Step 6f — impl-fix dispatch → `05-impl-fix.md`; diagnose-first dispatch on residual gate FAIL → `06-diagnosis.md`
- [x] Step 6g — verification: `streaming-edit` gate PASSes; `farlands-walkback` 3× 10/10 SSIM PASS; `cargo build` + `cargo test` green (328/328)
- [x] Step 7 — user signed off ("yes, le cube is le visible")

## Final outcome

**W2 streaming-edit regression: FIXED.** CPU edit path now produces R26-spatial change-pointers; CPU mirror layout migrated to lazy-extend slot-major (per architect § 4 chosen rep (i)); `BlockHashingHandler` dedup dropped on streaming; `process_edit_batch` signature replaced (closure resolver); `ray_traversal` migrated. The W2 verification test at `world/data.rs:1984` (formerly `:1733-1893`) now PASSes.

**New regression gate: `streaming-edit`** — content-decode of GPU `WorldGpu::blocks` + `WorldGpu::voxels` at the brush's spatial address after a walkback-then-birdseye-then-cube workflow. PASSes post-fix; FAILs pre-fix (proven by the impl-gate dispatch's pre-fix run).

**R3 unaffected.** `farlands-walkback` 3× 10/10 SSIM PASS post-fix (worst SSIM 0.9220, threshold 0.90).

## Follow-ups (out of scope for this orchestration; documented in side-notes)

- `pack_chunk_pos` 11-bit X/Z overflow at `aadf/edit.rs:203-205` (max chunk coord 2047) — the walkback routes around it but any far-from-spawn edit (chunk_x or chunk_z ≥ 2048) will hit AADF-flood-fill corruption via truncated chunk_pos. Diagnosis at `06-diagnosis.md` Hypothesis 8.
- Spawn-chunk cold-start corruption — separate latent bug; the walkback is the accepted circumvention.
- Manual-QA mouse-hover/painting on streaming reported as broken — may or may not be fixed by the W2 `ray_traversal` migration (item 10 of design § 8); needs user manual re-verification on the live binary.
- The four WGSL `streaming_chunk_index_*` copies remain duplicated (design § 12.1).
- `BlockHashingHandler` is now half-dead on non-streaming (refcount-only); could be retired entirely if non-streaming switches to spatial too (design § 12.2).
- `register_block` cursor-mirror site (design § 12.3) — not on the streaming-edit hot path but cursor-based; future audit.
- The 1 GiB blocks+voxels readback wall-clock concern (design § 12.4) — not a correctness issue but a CI-time concern.
- The `cpu_and_wgsl_chunk_index_agree` SSoT-pinning test landed inside `streaming/chunk_index.rs` (impl-fix § 5).

## Worktree

- **Path:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world`
- **Branch:** `feat/streaming-world`
- **HEAD at orchestration start:** `9be5df3` (checkpoint: R26 CPU page-table impl + post-impl audit findings)
- **HEAD at orchestration close:** see final checkpoint commit (this README's last edit followed by a checkpoint).
