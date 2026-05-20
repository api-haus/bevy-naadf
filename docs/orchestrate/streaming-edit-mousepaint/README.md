# streaming-edit-mousepaint — orchestration index

Fixes realtime mouse-cursor editing (hover-highlight + brush-click) on the streaming preset. The W2 fix (`docs/orchestrate/streaming-edit-w2/`) landed the brush-write streaming widening but missed the symmetric widening on the mouse-pick read path; reuse audit confirmed `WorldData::ray_traversal` has four streaming-incompatible touch-points (only one was fixed by W2 impl-fix item 10).

## Files

- `00-reuse-audit.md` — re-implementation audit (delegate-auditor, written).
- `01-context.md` — canonical context bundle. Every non-review agent reads this first.
- `02-debug.md` — consolidated dispatch's group file (Phase 1 + Phase 2 trace).

## Execution mode

**Consolidated, Research → Architect → Implement (freeform debugging shape).** Justification: all four Step 2.5 criteria hold (bounded context, single cohesive scope, low blast radius, tight design↔impl coupling). User confirmed in Step 4 Q&A.

E2e-gate discipline splits the consolidated mode into two phases:

- **Phase 1** — single `delegate-consolidated` dispatch: investigate → design the fix → design the new mouse-pick e2e gate → **implement the gate ONLY (no fix code)** → capture pre-fix screenshots.
- **Hard gate** — user visually verifies captures show the broken hover/click on streaming. If captures are smeary / mis-timed / wrong-camera-pose / wrong-scene, re-dispatch to fix the gate's capture mechanism BEFORE landing the fix.
- **Phase 2** — single `delegate-consolidated` dispatch: re-read the now-existing gate + Phase 1 design + visual-verification outcome → implement the fix → re-run gate post-fix → confirm PASS.

## Architectural direction

Deferred to the architect (Phase 1's design stage). Three viable directions named by the audit:
- (A) Densify CPU mirror on segment admission (mirror GPU spatial-voxels back to CPU on bind).
- (B) Reroute mouse-pick through GPU compute/readback (1-frame latency on hover).
- (C) Hybrid (e.g. snapshot voxels GPU→CPU as a read-only main-world resource on admission).

Architect picks based on actual code-read inside the consolidated dispatch.

## Sequenced scope

This orchestration fixes **mouse-pick / click-registers**. The W2 impl-fix's open GPU-dispatch overwrite (§ 8.2 / § 8.4 / § 8.7 — content-decode FAIL after click lands) is a **separate follow-up** orchestration once clicks register. Audit side-note #3 lays out the sequencing.

## Phase checklist

- [x] Step 1 — Restate and scope
- [x] Step 2 — Re-implementation audit (`00-reuse-audit.md`)
- [x] Step 2.5 — Mode selection (consolidated R→A→I freeform)
- [x] Step 3 — Method presentation
- [x] Step 4 — Architectural Q&A
- [x] Step 5 — Shared-context files (`01-context.md`, `02-debug.md`)
- [x] Step 6 — Checkpoint commit (Phase 1) — `8acad1a`
- [x] Step 6 — Phase 1 dispatch (investigate + design + implement gate only) — direction D picked; `--gate streaming-mouse-pick` deterministically catches the bug; pre-fix captures at `target/e2e-screenshots/streaming-mouse-pick/`
- [ ] **Hard gate (now) — user visual verification of pre-fix captures**
- [ ] Step 6 — Checkpoint commit (Phase 2)
- [ ] Step 6 — Phase 2 dispatch (implement fix + post-fix gate run)
- [ ] Hard gate — user visual verification of fix (live binary)
- [ ] Exit
