# 02 — Consolidated dispatch group file (debug)

The `delegate-consolidated` agent appends sections under headings here as it
phases through Research → Architect → Implement-the-gate (Phase 1) and
Architect-refine → Implement-the-fix (Phase 2). The orchestrator reads this
file only as needed to compose the next brief or surface visual-QA / flagged
risks / circuit-breaker triggers to the user.

## Sections (filled in by the consolidated agent)

- `## Investigation (Phase 1, <ISO date>)` — verify the four asymmetries, verify the f8a1e3f→f0b587e drift impact, verify the audit's claims with Read/Grep, enumerate hypotheses not in the audit, map the GPU pipeline that owns the spatial-voxels buffer, identify the segment-admission system, identify the e2e crate's existing capture primitives.
- `## Design (Phase 1, <ISO date>)` — architectural direction pick (A/B/C/hybrid) with rationale grounded in the investigation. Also: e2e gate design (camera pose, synthetic-cursor injection mechanism, what the captures show, success criterion shape).
- `## Decisions & rejected alternatives (Phase 1, <ISO date>)` — explicit per-decision: which direction (A/B/C) won, what was rejected and why; which synthetic-cursor mechanism (window-resource injection vs callable-helper extraction vs pure-function refactor) won, what was rejected and why.
- `## Assumptions made (Phase 1, <ISO date>)` — every load-bearing assumption (e.g. "I assume `Residency.window.is_in_window` is callable from the main world without a render-world sync").
- `## Self-review (Phase 1, <ISO date>)` — adversarial pass on the design. Anything rated high-risk gets escalated to a fresh-eyes `delegate-reviewer` BEFORE Phase 1's implementation runs.
- `## Implementation log (Phase 1, <ISO date>)` — gate authoring ONLY. File-by-file diff summary, gate command invocation, pre-fix screenshot paths (absolute), build/test verification.
- `## Side notes / observations / complaints (Phase 1, <ISO date>)` — anything surprising, smelly, out-of-brief-scope. Equal footing — surface anything the orchestrator should know.

(Phase 2 sections follow with `(Phase 2, ...)` headers.)
