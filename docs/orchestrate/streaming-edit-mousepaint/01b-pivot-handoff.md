# Handoff: streaming-edit-mousepaint — gate hardening pivot

## Why this handoff exists

A `/delegate` orchestration ran a reuse audit + Phase 1 of consolidated R→A→I against the original handoff (`docs/orchestrate/streaming-edit-mousepaint-handoff.md`). Phase 1 produced an analytical gate + pre-fix captures that the user visually confirmed as showing **one** failure mode. Before Phase 2 (the fix) dispatched, the user surfaced via manual QA that the symptom they actually see in the live binary is **broader and qualitatively different** from what Phase 1's gate measures. The orchestration did NOT diagnose the broader symptom and did NOT land a fix — it is paused at the gate-hardening pivot. User is doing additional visual verification and will return.

## Symptom

The user's manual-QA report (verbatim):

> "the brushes that I can paint do exhibit a set of their own problems
>
> but mainly — edits made with mouse cursor malform chunks around them, while leaving approximately half of the correct imprint
>
> the test underneath must be hardened — first brush erases a neat big cube, then multiple spheres and cube edits must cleanly land and i eyeball it"

So: on the streaming preset, mouse-cursor brush operations produce **partial imprints with neighbor chunk damage** (not "no edit" — about half of the correct edit lands, surrounded by malformed neighbor chunks). There is also an unspecified additional cluster of brush problems the user hasn't enumerated.

Original handoff symptom (from the parent session, still in scope as the entry point) — `docs/orchestrate/streaming-edit-mousepaint-handoff.md`: "mouse-hover over voxels does not register (no highlight), and clicking to paint with the brush tool does no visible work" on the streaming preset. The two symptom descriptions may be the same bug at different camera poses / scenes, or different bugs — the next session must NOT assume.

## Where to start reading

Orientation only. None of these point at "where the fix goes" — they point at where the symptom surfaces.

- `docs/orchestrate/streaming-edit-mousepaint/00-reuse-audit.md` — reuse audit, enumerates the candidates the next session will likely revisit. Cross-cutting observations § A-D and Side notes are signal.
- `docs/orchestrate/streaming-edit-mousepaint/01-context.md` — canonical context bundle. Includes the original handoff verbatim, the W2 prior-orchestration pointers, the required reading list.
- `docs/orchestrate/streaming-edit-mousepaint/02-debug.md` — Phase 1's full trace (~1200 lines): Investigation / Design / Decisions / Assumptions / Self-review / Implementation log / Side notes. Read it for evidence-of-what-was-explored, NOT as a settled diagnosis. Phase 1 picked a direction; the user's manual-QA pivot may invalidate that direction's framing.
- `docs/orchestrate/streaming-edit-w2/05-impl-fix.md` — load-bearing prior orchestration. § 8.1 / § 8.5 / § 8.10 are the streaming widening template; § 8.2 / § 8.4 / § 8.7 are a separately-flagged GPU-dispatch concern that Phase 1 noted may already be moot.
- Code starting points (symptom surfaces here, not "fix sites"): `crates/bevy_naadf/src/editor/{mod.rs,tools.rs}`, `crates/bevy_naadf/src/world/data.rs` (`ray_traversal`, `get_voxel_type`, the `*_batch` write functions as comparison reference), `crates/bevy_naadf/src/streaming/{residency.rs,windowed_slot_map.rs,chunk_index.rs}`.
- E2e infrastructure: `crates/bevy_naadf/src/e2e/streaming_mouse_pick.rs` (Phase 1's new gate — observe what it measures and what it does NOT measure), `crates/bevy_naadf/src/e2e/{streaming_edit.rs,oasis_edit_visual.rs}` (existing edit gates for reference).
- Pre-fix captures from Phase 1 (still on disk): `target/e2e-screenshots/streaming-mouse-pick/streaming_mouse_pick_{before,after}.png`. These show "no stamp" at a specific camera pose / single-cube scenario. They are NOT the multi-edit scenario the user wants.

## Already tried (do not revisit)

- **Audit identified four streaming asymmetries in `ray_traversal`** — bounds + sparse-CPU-mirror read. Evidence: audit doc Cross-cutting § A with file:line refs verified by Read.
- **Phase 1 extracted `editor::pick_and_dispatch_brush` as a pure helper** — so the production `apply_edit_tool` and the e2e gate both call into the same callable surface. Evidence: `cargo test --workspace --lib` 328/328 pass post-extraction, no behavioural change.
- **Phase 1 authored `--gate streaming-mouse-pick`** that catches the "no brush stamp at all" symptom deterministically — streaming Δ ≈ 5.4 vs non-streaming Δ ≈ 46.1, 8× separation, no flakiness across 3+2 runs.
- **User visually confirmed Phase 1's pre-fix captures** show "no stamp" at the specific camera pose / scene the gate uses. **Falsified as comprehensive proof of editing** — user's subsequent manual QA revealed the broader symptom (partial imprint + neighbor damage + other brush problems) which the single-edit gate cannot discriminate. Re-running Phase 1's gate post-fix would PASS for a fix that only partially worked.
- **Phase 1 noted `--gate streaming-edit` (W2's content-decode gate) now PASSes** at `c479ac4` — pre-W2-fix it was failing per `streaming-edit-w2/05-impl-fix.md`. The W2 GPU-overwrite scope may already be moot, but the next session should not rely on that — verify with a multi-run check.
- **Pre-fix screenshots are not flaky** — 3 streaming runs identical Δ ∈ [5.33, 5.56].

## Forbidden moves

- **No `cargo run --bin bevy-naadf`** as a verification step. Per `CLAUDE.md` project rule — deterministic gates only.
- **No fix lands before a hardened gate captures the full symptom.** The single-cube gate is insufficient; the next session must author a multi-edit gate (per user: erase-big-cube → multiple sphere + multiple cube edits) and the user must visually confirm those captures show the actual manual-QA artefact before fix work resumes.
- **No persistent-memory writes about gate methodology, direction-D, or any in-progress orchestration state.** Per the updated `CLAUDE.md` "Persistence layers" rule: methodology goes in skill files; orchestration state goes in handoffs and group files; memory is reserved for validated framework-level catches. Mid-orchestration pivots do not earn memory.
- **No `git push`.** Per global rule.
- **No commit without explicit user instruction.** The current HEAD is `c479ac4` (Phase 1 checkpoint); subsequent work creates new checkpoints when the user asks.
- **Do NOT chase the W2 GPU-dispatch overwrite (§ 8.2 / § 8.4 / § 8.7 of `streaming-edit-w2/05-impl-fix.md`)** as part of this orchestration. Separate follow-up scope; Phase 1 noted it may already be resolved at current HEAD.
- **Do NOT trust Phase 1's chosen direction (D — GPU→CPU snapshot resource) as the validated fix design.** Phase 1's design was self-reviewed but never user-validated and never implemented. The user's manual-QA pivot is grounds for revisiting whether the framing (any of A/B/C/D) actually addresses the broader symptom.

## Deliverable

The next session's reply must contain, in this order:

1. **Investigation of the actual manual-QA symptom** — what does "malforms chunks around the edit + half-correct imprint" look like in code? Is it a CPU/GPU sync issue at chunk boundaries, a brush-AABB miscalculation under streaming, a residency-window-edge case, a R26-spatial-address miscompute, or something else entirely? Independent investigation; do NOT extend Phase 1's direction-D framing without first verifying it covers this symptom.
2. **Hardened multi-edit gate design + implementation** — per the user's spec: erase-big-cube → multi-sphere edits → multi-cube edits. Captures pre-fix screenshots. **User visually verifies** before any fix work resumes.
3. **Diagnosis based on what the hardened gate + investigation reveal** — file:line evidence, not extension of prior hypotheses.
4. **Proposed fix** — only after #1-#3 are user-confirmed.
5. **Verification** — gate runs (≥3 on suspect side, ≥2 on reference side per global rule), regression sanity gates (`streaming-edit`, `oasis-edit-visual`, `farlands-walkback`, baseline), build + test green.

## Repro / env

- **Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/`
- **Branch:** `feat/streaming-world`
- **HEAD:** `c479ac4` (Phase 1 deliverable checkpoint)
- **Orchestrate dir:** `docs/orchestrate/streaming-edit-mousepaint/` — contains audit + context + Phase 1 group file (`02-debug.md`, ~1200 lines, all 7 required sections).
- **Original handoff:** `docs/orchestrate/streaming-edit-mousepaint-handoff.md` — the parent session's symptom report; entry point.
- **Repro on streaming preset:** load the live binary on a streaming-enabled scene (the `farlands-walkback` pose is one such scene per the original handoff), F2 to enter edit mode, attempt to brush via mouse-cursor. User reports malformed chunks + half-imprint around the edit, plus an unspecified set of additional brush problems.
- **Phase 1 captures (for reference, NOT as the new gate's basis):** `target/e2e-screenshots/streaming-mouse-pick/streaming_mouse_pick_{before,after}.png`.
