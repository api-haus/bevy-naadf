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
- [ ] Step 6a — checkpoint commit
- [ ] Step 6b — research dispatch (verification + diagnosis) → `02-verification.md`
- [ ] Step 6c — design dispatch (architect) → `03-design.md`
- [ ] Step 6d — impl-gate dispatch → `04-impl-gate.md`
- [ ] Step 6e — **user verifies edit-gate pre-fix capture** (mandatory per e2e-gate discipline)
- [ ] Step 6f — impl-fix dispatch → `05-impl-fix.md`
- [ ] Step 6g — verification: new edit-gate PASSes; `farlands-walkback` 3× 7/7 PASS; `cargo build` + `cargo test` green
- [ ] Step 7 — user signs off

## Worktree

- **Path:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world`
- **Branch:** `feat/streaming-world`
- **HEAD at orchestration start:** `9be5df3` (checkpoint: R26 CPU page-table impl + post-impl audit findings)
