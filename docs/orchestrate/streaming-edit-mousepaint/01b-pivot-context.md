# 01b — Pivot Phase Context Bundle

**Date:** 2026-05-20
**Supersedes for THIS PHASE:** `01-context.md`'s framing of the bug. The audit + W2 prior-orchestration pointers + required-reading list from `01-context.md` STILL apply; only the bug framing and the deliverable shape are pivoted.

## Why the pivot

`/delegate` Phase 1 ran consolidated R→A→I, produced a working analytical gate `--gate streaming-mouse-pick` that catches a "no stamp at all" failure mode at a single camera pose / single-cube scene. The user visually confirmed the captures DO show "no stamp" at that pose.

Then the user ran independent manual QA on the live binary and reported a **qualitatively broader** symptom:

> "the brushes that I can paint do exhibit a set of their own problems
>
> but mainly — edits made with mouse cursor malform chunks around them, while leaving approximately half of the correct imprint
>
> the test underneath must be hardened — first brush erases a neat big cube, then multiple spheres and cube edits must cleanly land and i eyeball it"

The Phase 1 gate cannot discriminate this symptom — it only sees "stamp" vs "no stamp" at one camera pose. A fix that only partially worked (e.g. fixed the "no stamp" but left partial imprints + neighbor damage) would PASS the Phase 1 gate. So Phase 2 (the fix) is paused.

## User's Q&A decisions (2026-05-20)

These are the load-bearing decisions for the pivot phase dispatch. Cite them in agent briefs verbatim.

- **Q (capture cadence):** "How granular should the hardened multi-edit gate's captures be?"
- **A:** **Initial + final only.** Two captures: initial state, final state after all edits. Per-edit-step captures were offered but the user chose the smaller/faster set. The agent must NOT add per-step captures unless it surfaces a strong reason to.

- **Q (gate scope):** "Scope of the hardened gate's multi-edit scenario?"
- **A:** **User-named scenario only.** Strictly: erase-big-cube → multi-sphere edits → multi-cube edits. The unspecified "additional brush problems" the user mentioned STAY OUT — separate follow-up scope after this orchestration lands.

- **Q (dispatch shape):** "How should the investigation phase relate to the gate-authoring phase?"
- **A:** **Combined into one dispatch.** One impl-capable agent does both: investigation (independent of Phase 1's direction-D framing) THEN gate design + implementation THEN pre-fix capture. Strict "NO fix, NO threshold calibration vs post-fix, NO extension of Phase 1's framing" constraint.

## Required reading (in order, for the pivot Phase A agent)

The pivot agent must read these in this order before doing anything else:

1. **`01b-pivot-handoff.md`** — the verbatim handoff that created this pivot. The authoritative source of: symptom, sequence, forbidden moves, repro environment. Read first.
2. **`01-context.md`** — Phase 1's framing of the bug + W2 prior-orchestration pointers + the original handoff content. The framing is partially superseded by the pivot but the cross-cutting context (audit cross-cutting observations §A–D, W2 streaming-widening template, code starting points) is still load-bearing.
3. **`00-reuse-audit.md`** — re-implementation audit. Cross-cutting observations §A–D and side-notes are signal. The four streaming asymmetries in `ray_traversal` (§A) are highly relevant to the "malformed neighbor chunks" symptom.
4. **`02-debug.md`** — Phase 1's full trace (~1200 lines, 7 sections: Investigation / Design / Decisions / Assumptions / Self-review / Implementation log / Side notes). Read for evidence-of-what-was-explored. **Do NOT treat the chosen direction D as a settled diagnosis.** The user's manual-QA pivot is explicit grounds for revisiting whether ANY of A/B/C/D addresses the broader symptom.
5. **`docs/orchestrate/streaming-edit-w2/05-impl-fix.md`** — load-bearing prior orchestration. §8.1 / §8.5 / §8.10 are the streaming widening template; §8.2 / §8.4 / §8.7 are the GPU-dispatch concern that is **out of scope** for this orchestration (per `01-context.md` and the pivot handoff — Phase 1 noted §8.2/§8.4/§8.7 may already be moot at current HEAD, but verifying that is NOT this dispatch's job).
6. **Code starting points** (symptom surfaces here, NOT "fix sites"): `crates/bevy_naadf/src/editor/{mod.rs,tools.rs}` (note `editor::pick_and_dispatch_brush` is Phase 1's extracted pure helper), `crates/bevy_naadf/src/world/data.rs` (`ray_traversal`, `get_voxel_type`, the `*_batch` write functions as comparison reference), `crates/bevy_naadf/src/streaming/{residency.rs,windowed_slot_map.rs,chunk_index.rs}`.
7. **E2e infrastructure**: `crates/bevy_naadf/src/e2e/streaming_mouse_pick.rs` (Phase 1's NEW gate — observe what it measures and what it does NOT measure; the hardened gate may extend/replace/sit-beside it), `crates/bevy_naadf/src/e2e/{streaming_edit.rs,oasis_edit_visual.rs}` (existing edit gates — capture cadence templates).
8. **Pre-fix Phase 1 captures** (for orientation, NOT as the new gate's basis): `target/e2e-screenshots/streaming-mouse-pick/streaming_mouse_pick_{before,after}.png`. The new gate's captures must come from a fresh multi-edit scenario.

## Forbidden moves (inherited + pivot-specific)

From `01-context.md` + `01b-pivot-handoff.md`:

- **No `cargo run --bin bevy-naadf`** as a verification step. Deterministic gates only (per project CLAUDE.md).
- **No fix lands** in this dispatch. Pivot Phase A is investigation + gate authoring + pre-fix capture ONLY. The fix is Phase B after user visually verifies the new captures.
- **No persistent-memory writes** about gate methodology, direction-D, or in-progress orchestration state (per project CLAUDE.md: methodology → skill files, orchestration state → handoffs + group files, memory → validated framework-level catches).
- **No `git push`** (global rule).
- **No commit without explicit user instruction** — checkpoints happen via the orchestrator's commit dispatch only.
- **No chasing W2 GPU-dispatch overwrite** (§ 8.2 / § 8.4 / § 8.7 of `streaming-edit-w2/05-impl-fix.md`). Out of scope; Phase 1 noted it may already be resolved. Verifying is NOT this dispatch's job.
- **No trust of Phase 1's chosen direction D** as the validated fix design. The user's manual-QA pivot is grounds for revisiting whether any of A/B/C/D actually addresses the broader symptom. Phase 1's design was self-reviewed but never user-validated and never implemented.
- **Pivot-specific: drop direction-D framing as a bias source.** Investigate fresh. The brief explicitly instructs this; do NOT extend Phase 1's hypothesis just because the trace is comprehensive. A comprehensive wrong-direction trace is still wrong-direction.

## Repro / env (from pivot handoff)

- **Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/`
- **Branch:** `feat/streaming-world`
- **HEAD at pivot resume:** `c479ac4` (Phase 1 deliverable checkpoint)
- **Repro on streaming preset:** load live binary on streaming-enabled scene (the `farlands-walkback` pose is one such scene per the original handoff), F2 to enter edit mode, attempt to brush via mouse-cursor. User observes malformed chunks + half-imprint around the edit.
