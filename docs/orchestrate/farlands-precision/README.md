# farlands-precision — orchestration index

## Goal
Diagnose and fix the bug where voxels become 2× coarser at distance from origin under `--grid-preset procedural-streaming` and never refine back on walk-back. User explicitly asked the orchestrator to scrutinize the handoff's hypothesis (i32→f32 cast at `noise_terrain.wgsl:96-105` losing precision past `2^23`) — verify independently before committing, then fix.

## Mode
**Consolidated.** Bounded context, single cohesive scope, low blast radius (shader-level fix, reversible), tight design↔impl coupling. Soon-to-arrive large-coordinate system will supersede this; no e2e gate scaffolded.

## Files
- `00-reuse-audit.md` — read-only reuse audit (done; written by `delegate-auditor`).
- `01-context.md` — context bundle for the consolidated agent. Inlines goal, audit summary, required reading, the FNL precision gotcha, forbidden moves.
- `05-consolidated-log.md` — the consolidated agent writes its design, self-review, and implementation log here.
- `06-diagnosis-farlands.md` *(optional sidecar)* — the consolidated agent may write a short diagnosis sidecar to `docs/orchestrate/streaming-world/06-diagnosis-farlands.md` for the existing streaming-world topic, per the original handoff's request.

## Agent groups
- `audit` — `delegate-auditor`, read-only reuse search. Done.
- `consolidated` — `delegate-consolidated`, single 1M-context Opus agent. Designs the precision-preserving fix → self-reviews against the "noise must still vary per segment" trap → implements → runs `cargo build --workspace` + `cargo test --workspace --lib` → logs to `05-consolidated-log.md`.

## Phase checklist
- [x] Reuse audit (`00-reuse-audit.md`)
- [x] Architectural Q&A (mode + scope)
- [x] Context bundle (`01-context.md`)
- [x] Checkpoint commit `fc97cec` (pre-consolidated dispatch)
- [x] Consolidated dispatch v1 — precision Shape A-lite (`05-consolidated-log.md`); build + lib tests PASS
- [x] User live visual check on precision fix — **FALSIFIED**: no visible change in symptom
- [x] Diagnostic v2 (`07-diagnosis-v2.md`) — wrong symptom fit; deferred residency check
- [x] E2e gate authoring (`08-e2e-gate-walkback.md`) — 12 PNG captures across 4 distances
- [x] User visual verification of captures — confirmed (a) precision wall actually at ~5M not designed ~50M; (b) walkback-staleness is a separate bug present at ALL distances incl. 50k where precision can't be involved; (c) spawn-initial non-determinism is a gate bug
- [x] Diagnostic v3 (`09-diagnosis-v3-walkback.md`) — root cause found: `apply_dispatch_acks` missing the bound-state guard that `composition_tests.rs:215-217` simulation already has
- [x] Checkpoint commit `14c3748` (pre-fix dispatch)
- [x] Consolidated fix dispatch — walk-back generation tag + gate warmup budget bump (`10-consolidated-fix.md`); build + lib tests PASS (304/304), e2e gate PASS (12/12 PNGs, 0 notes)
- [ ] User re-runs e2e gate + live binary; visual verification of fix

## User-decided constraints
- **Scope:** precision-only at the cast site. Do NOT touch residency/eviction. The "never returns to fine" symptom is presumed to resolve as a side-effect once seg_origin's contribution to noise is precision-correct (slots near origin re-admit with small seg_origin → no aliasing → fine voxels).
- **No new e2e gate.** This is the kind of issue fixed once and never resurfaced. A large-coordinate system is planned that supersedes this code path.
- **Verification:** compile (`cargo build --workspace`), unit/integration (`cargo test --workspace --lib`), then user runs the binary for the live visual check.
