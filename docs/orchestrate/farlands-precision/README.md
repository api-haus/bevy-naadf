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
- [x] SSIM automation + v1 diagnosis (`11-ssim-and-v1-diagnosis.md`); SSIM 0/10 PASS — diagnosed steady-state dispatch-rate cap + gate-design flaw
- [x] V2 architecture v1 (`12-architecture-v2.md`); fresh-eyes review (`13-review-v2.md` brief, `14-review-v2-findings.md`) → FAIL F1-F4
- [x] V2 architecture v2-revised (`12b-architecture-v2-revised.md`) — F1 (a), F2 β, F3 LazyLock, F4 (a), Q7 gate-side
- [x] Checkpoint commit `bb227f3` (pre-v2-impl)
- [x] V2 impl dispatch (`15-impl-v2.md`); build PASS, tests 311/311 PASS, e2e gate runs, SSIM 0/10 (hard-required 0/7) — design honored but SSIM verdict NOT MET
- [x] Palette recalibration (`16-palette-recalibration.md`); SSIM 5/10 PASS (hard-required 3/7)
- [x] Cold-start determinism diagnosis (`18-coldstart-determinism.md`) — only dist-50000 is true cold-start; subsequent distances inherit warm post-walkback residency state
- [x] Checkpoint commit `e7329cf` (pre-state-reset fix)
- [ ] Cold-start gate fix (`19-coldstart-reset-impl.md`) — Residency reset + cross-world PENDING_* queue flush + 64-tick post-settle GPU-drain delay; build PASS, tests 311/311 PASS, e2e gate runs, **SSIM 3/10 PASS (hard-required 2/7)**; structural per-distance state-leak between dist-5M/dist-50M observed (NOT gate-side fixable per the brief's scope); ESCALATION recommended
- [ ] User runs the live binary and visually confirms the walk-back symptom is gone

## Open items

- **dist-50000/01 app-boot half-noise** — first cold-start runs against
  still-compiling pipelines / building bind groups / allocating
  `WorldGpu`. The 64-tick post-settle GPU-drain delay covers the W3
  bounds chain re-converge envelope for SUBSEQUENT distances (which
  reuse already-compiled pipelines) but not for the very first boot.
  Possible follow-ups: pre-boot pipeline warmup phase, GPU-
  completion-gated predicate (poll `wgpu::SubmissionIndex`), or drop
  dist-50000 from hard-required SSIM checks.

- **Cross-distance state leak at dist-5M / dist-50M** — pre-fix, dist-5M
  and dist-50M inherited the prior distance's warm spawn state so both
  `/01` and `/03` showed the same converged scene (SSIM 0.92).
  Post-fix, each distance runs its own cold-start at `/01` AND another
  after teleport-back at `/03`. Both captures now show precision-wall-
  style artefacts despite the camera being at SPAWN (coords ~2048
  voxels, well below the 2^23 wall). Candidates: WorldGpu.blocks /
  WorldGpu.voxels buffers not zeroed on reset; W3 bounds chain stale
  data from prior far-position dispatches. The brief explicitly
  disallowed streaming-code changes; fixing this requires a render-
  world buffer zero on reset OR a longer post-settle delay (already
  64 ticks; further bumping showed no improvement).

- **Row 3 walkback dist-5M regression** (0.92 PASS → 0.14 FAIL) is a
  subset of the above cross-distance state leak.

- **Escalation recommended**: `delegate-reviewer` with failing PNG
  triple attached (`dist-50000/01-spawn-initial.png`,
  `dist-50000000/01-spawn-initial.png`, and
  `dist-5000000/03-spawn-after-walkback.png`) to investigate the
  cross-distance render-world state leak. The gate-side
  architectural fix is structurally complete; the residual is
  render-world state outside this dispatch's scope.

## User-decided constraints
- **Scope:** precision-only at the cast site. Do NOT touch residency/eviction. The "never returns to fine" symptom is presumed to resolve as a side-effect once seg_origin's contribution to noise is precision-correct (slots near origin re-admit with small seg_origin → no aliasing → fine voxels).
- **No new e2e gate.** This is the kind of issue fixed once and never resurfaced. A large-coordinate system is planned that supersedes this code path.
- **Verification:** compile (`cargo build --workspace`), unit/integration (`cargo test --workspace --lib`), then user runs the binary for the live visual check.
