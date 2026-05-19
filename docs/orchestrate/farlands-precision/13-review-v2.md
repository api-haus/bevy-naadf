# v2 architecture — fresh-eyes review brief

You are a fresh-eyes reviewer for a /delegate orchestration's design phase. You have **deliberately not** been given the full orchestration context or the design rationale — your value is catching assumptions the architect silently baked in. You read this brief + the design artefact, nothing else.

## Artefact under review

`/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/docs/orchestrate/farlands-precision/12-architecture-v2.md`

Read it end-to-end. **Do NOT read other orchestration docs** in `docs/orchestrate/farlands-precision/` — those contain the architect's rationale and would defeat the fresh-eyes pass.

You MAY read source files in `crates/bevy_naadf/src/streaming/`, `crates/bevy_naadf/src/render/construction/mod.rs`, and `crates/bevy_naadf/src/e2e/farlands_walkback.rs` to verify the design's claims about file:line refs and the existing code structure.

## What the design fixes

Two bundled fixes for `bevy-naadf` streaming-world's procedural-streaming preset:

1. **Load-bearing — runtime dispatch rate cap.** Today, `extract_streaming_state` clone-overwrites `StreamingExtractRender.admissions_this_frame` per render-world frame. Render world runs at ~half main-world cadence (vsync 60 vs main ~117 fps); admissions queued by main-world frames between render cycles get clobbered before extract ever sees them. Effective dispatch rate is ~2 slots/frame instead of the configured 4. Symptom: walking back to spawn after a far excursion leaves slots stuck with the prior-bound far-segment data (or with cleared/sky content); user sees coarse / never-refining chunks at all distances including 50k voxels where precision can't be involved.

2. **Gate-side**: the e2e gate's `AdvanceDistance` arm transitions to `SettleAtSpawn` instead of `InitialWarmup`; cold-start doesn't re-enter per distance run, so each `01-spawn-initial.png` inherits prior-distance walkback state.

## Success criteria

The design is acceptable iff:

1. The proposed accumulator pattern actually closes the extract-barrier rate gap. After the v2 fix, the runtime dispatch rate is ≥ `max_segments_per_frame` per render frame — uncapped by the main/render cadence ratio.
2. The v1 binding-generation invariant is preserved end-to-end. ACKs land in `apply_dispatch_acks` with the correct generation; the new queue does NOT break the generation-tag's bound-state check or introduce a path where a stale-generation ACK silently gets applied to the current binding.
3. The HashMap iteration non-determinism named in Q6 of the architect's `## Decisions` is resolved with code-level proof, not hand-wave. Specifically: when slot S has queued entries for both `(S, gen=N)` (stale) and `(S, gen=N+1)` (current), the producer must NOT end with slot S's chunks_buffer containing the gen=N segment's noise. Walk the race; verify the design's chosen resolution actually closes it.
4. The composition_tests simulation update keeps the simulation a faithful spec of production. Specifically: any new test the design proposes should pin a scenario the v1 simulation could not express (e.g., main-frame-rate > render-frame-rate); existing tests should still pass after the simulation refactor.
5. The gate-side change at `farlands_walkback.rs:684-693` (transition to `InitialWarmup` per distance) doesn't introduce a worse failure mode (e.g., infinite re-warmup loop if cold-start never analytically settles).
6. The risk verdict the architect issued is genuinely accurate — i.e., implementation does NOT need a post-impl reviewer pass UNLESS your fresh-eyes pass surfaces a gap the architect missed.

## What you do NOT need to verify

- Whether the diagnosis that motivated this design is correct. Trust the diagnosis as given.
- The precision-class fix (out of scope; already in HEAD, separate concern).
- TAA invalidation (out of scope, separate handoff).
- The producer node's 11+ early-return paths at `mod.rs:3128-3175` (out of scope, separate hardening).

## Specific things to scrutinise

- The architect's answer to Q1 (where the queue lives) — does the chosen approach respect Bevy's ECS conventions and avoid resource-init ordering bugs? Sibling accumulator at `PENDING_DISPATCHED_ONCE_SLOTS` is the model; is the architect's choice consistent with it or genuinely improved?
- Q2 (HashMap key + value): is the dedup correct? Is `(SlotIndex, u32 = generation)` the right key, or does it admit duplicates the architect missed?
- Q3 (where the cap moves): is the queue's worst-case size genuinely bounded? Walk through "main fires unlimited admissions; render runs at slowest possible cadence; what's the steady-state queue size?"
- Q4 + Q6: the race walks. These are the load-bearing correctness arguments — verify them step by step against the actual code. If the architect's race walk doesn't close cleanly, FLAG IT.
- Q5: composition_tests update. Does the proposed multi-cadence test shape genuinely model the bug? Could the simulation pass while production still fails?
- Q7: gate-side change. Read `farlands_walkback.rs:684-693` and verify the proposed transition doesn't introduce a loop.

## Deliverable (Write to disk)

Append to `docs/orchestrate/farlands-precision/14-review-v2-findings.md` (create), sections in order:

1. `## Verdict (<ISO date>)` — one line: PASS / PASS-with-amendments / FAIL. Then one paragraph summary.
2. `## Findings` — per-finding bullet list. For each finding: ID (F1, F2, …), severity (high / med / low), file:line of the design artefact + the underlying code-grounded reason, and recommended amendment. If no findings, say so.
3. `## Race walks reviewed` — sub-section per race (Q4 race, Q6 race, possibly others you traced). For each: PASS / FAIL verdict + the step that proves it.
4. `## Recommendation` — Single sentence: "proceed to impl as-is" / "proceed to impl with amendments F1, F3" / "re-architect — find F2 is unresolvable in current shape".

## Hard rules

- Write the deliverable BEFORE returning.
- Verify every file:line claim with Read or Grep.
- Do not write a code patch; you are not the implementer.
- Return one line: "Review complete; verdict <PASS/PASS-with-amendments/FAIL>; N findings (high: X / med: Y / low: Z); written to docs/orchestrate/farlands-precision/14-review-v2-findings.md."
