# streaming-edit-mousepaint — orchestration index

Fixes realtime mouse-cursor editing (hover-highlight + brush-click) on the streaming preset. The W2 fix (`docs/orchestrate/streaming-edit-w2/`) landed the brush-write streaming widening but missed the symmetric widening on the mouse-pick read path; reuse audit confirmed `WorldData::ray_traversal` has four streaming-incompatible touch-points (only one was fixed by W2 impl-fix item 10).

**STATUS:** Pivot phase — resumed after user manual-QA falsified Phase 1's gate as comprehensive proof of editing.

## Files

- `00-reuse-audit.md` — re-implementation audit (delegate-auditor, written Phase 0).
- `01-context.md` — canonical context bundle from Phase 1's framing. Historical — still required reading because the audit cross-cuts + the original symptom + the W2 prior orchestration pointers live here.
- `01b-pivot-handoff.md` — copy of `/tmp/streaming-edit-mousepaint-pivot-handoff.md`. **CANONICAL context for the pivot phase.** Supersedes `01-context.md`'s framing of the bug; cross-cutting context still applies.
- `01b-pivot-context.md` — pivot phase context bundle with user Q&A decisions, dispatch shape, forbidden moves. Every pivot-phase agent reads this first.
- `02-debug.md` — Phase 1's consolidated dispatch trace (~1200 lines, all 7 sections). Read for evidence-of-what-was-explored, NOT as settled diagnosis.
- `03-gate-hardening.md` — pivot phase group file. Combined investigation + hardened-gate authoring.
- `04-fix.md` — created lazily after hardened gate captures are user-verified.

## Execution mode

**Distributed mode (resumed after pivot).** The original orchestration ran consolidated R→A→I in Phase 1 and produced a gate the user falsified via manual QA. The pivot phase splits the work back into distributed phases:

1. **Pivot Phase A — investigation + hardened-gate authoring** (single combined dispatch, code-mutating impl agent, NO fix). Investigates the broader manual-QA symptom independently (drops Phase 1's direction-D framing as bias). Designs + implements multi-edit gate per user spec (erase big cube → multi-sphere → multi-cube). Captures **initial + final** pre-fix screenshots only. Writes to `03-gate-hardening.md`.
2. **Hard gate** — user visually verifies the new captures show the actual manual-QA artefact (partial imprint + neighbor damage). If captures are smeary / wrong-timing / wrong-content, capture-mechanism redirect loop.
3. **Pivot Phase B — diagnosis + fix design + implementation** (separate dispatch). Reads gate + investigation findings + Phase 1 trace; produces an independent diagnosis grounded in what the hardened gate shows; lands the fix; re-runs hardened gate post-fix (must PASS); runs regression gates (`streaming-edit`, `oasis-edit-visual`, `farlands-walkback`, baseline).
4. **Hard gate** — user visual verification of the fix on the live binary.

Justification for distributed mode (Step 2.5 evidence): (1) hard gate between phases is unmovable (a returned sub-agent cannot be resumed), (2) streaming code is high-stakes / not trivially reversible, (3) Phase 1's consolidated self-review missed the broader symptom — split phases re-introduce the gate the user needs.

## Sequenced scope

This orchestration fixes **mouse-pick / click-registers + partial-imprint + neighbor-chunk-malformation**. The W2 impl-fix's open GPU-dispatch overwrite (§ 8.2 / § 8.4 / § 8.7) remains a **separate follow-up**. Per pivot handoff, do NOT chase it here. The unspecified "additional brush problems" the user mentioned also stay out of this orchestration's gate scope — separate follow-up after this one lands.

## Phase checklist

- [x] Step 1 — Restate and scope (Phase 0)
- [x] Step 2 — Re-implementation audit (`00-reuse-audit.md`)
- [x] Step 2.5 — Mode selection: Phase 1 consolidated; pivot phase distributed
- [x] Step 3 — Method presentation (Phase 0 + pivot resume)
- [x] Step 4 — Architectural Q&A (Phase 0 + pivot Q&A 2026-05-20: capture cadence = initial+final, gate scope = user-named scenario only, dispatch shape = combined)
- [x] Step 5 — Shared-context files (pivot adds `01b-pivot-handoff.md`, `01b-pivot-context.md`, `03-gate-hardening.md`)
- [x] Step 6 — Phase 1 consolidated dispatch — direction D picked; `--gate streaming-mouse-pick` catches "no stamp" symptom; captures at `target/e2e-screenshots/streaming-mouse-pick/`
- [x] Hard gate — user visually verified Phase 1's pre-fix captures show ONE failure mode ("no stamp")
- [!] **PIVOT (2026-05-20):** user manual QA on live binary surfaced a broader symptom — "edits with mouse cursor malform chunks around them, while leaving ~half of the correct imprint" + additional brush issues. Phase 1 gate is insufficient as comprehensive proof. Phase 2 (fix) paused. Handoff at `/tmp/streaming-edit-mousepaint-pivot-handoff.md` (copy: `01b-pivot-handoff.md`).
- [ ] Step 6 (pivot) — Checkpoint commit
- [ ] Step 6 (pivot) — Pivot Phase A dispatch (investigate + hardened gate authoring + pre-fix captures, NO fix)
- [ ] Hard gate — user visual verification of hardened gate's initial+final captures
- [ ] Step 6 (pivot) — Pivot Phase B dispatch (diagnose + fix + post-fix gate + regression gates)
- [ ] Hard gate — user visual verification of fix on live binary
- [ ] Exit
