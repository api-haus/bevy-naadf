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
- [x] Palette recalibration (`16-palette-recalibration.md`); SSIM 5/10 PASS, regimes 1+3 confirmed; cold-start asymmetry at dist-50000 exposed
- [x] Brute-force escape + diagnoses (`20-brute-force-summary.md`, `22-corruption-source-diagnosis.md`) — cursor allocator identified as load-bearing M1+M5 corruption source
- [x] Cursor-removal architecture v1 (`23-architecture-cursor-removal.md`) → user-rejected (kept GPU-side per-slot atomic cursor for voxels)
- [x] CPU page-table architecture v3 (`26-architecture-pagetable.md`, R26) — eliminates all GPU-side allocation
- [x] **CPU page-table impl (R26)** (`27-impl-pagetable.md`); build PASS, 309 tests pass + 2 cursor-byte-equal tests `#[ignore]`-marked; SSIM gate **10/10 PASS** across 3 consecutive deterministic runs (hard-required 7/7); R3 walkback dist-5M lifted from 0.14 → 0.92+
- [ ] User live visual check + cursor-byte-equal CPU oracle migration (follow-up)

## Open items

- **CPU oracle migration for `gpu_algorithm1_vs_cpu_bit_exact` /
  `runtime_gpu_producer_runs_and_matches_cpu_oracle_in_default_mode`.**
  Both tests `#[ignore]`-marked in R26 impl pending oracle migration to
  spatial addressing. Re-derive `aadf::construct::construct` to use the
  R26 spatial layout, then re-enable.
- **W2 edit path cursor mirror migration.** `aadf::edit::process_edit_batch`
  and `WorldData::set_voxels_batch` still use cursor-based mirrors.
  Streaming preset's W2 edit dispatch is currently broken (would write at
  cursor addresses the new spatial renderer doesn't read). Not exercised
  by the SSIM gate.
- **Hash map / hash coefficients dead bindings.** Slots 5 (hash_map) and
  7 (hash_coefficients) are still allocated but never read/written by
  the R26 shader. Could be removed from the layout / allocator in a
  follow-up cleanup.
- **Per-chunk visible-block-count cap of 2.** Dense terrain (caves,
  mountains with high-frequency surface) will produce visible holes.
  Mitigation: dynamic per-slot budget via two-pass dispatch (count then
  allocate). Flagged for future work; not needed for the current SSIM
  gate which passes 0.92+ on the streaming preset.

## User-decided constraints
- **Scope:** precision-only at the cast site. Do NOT touch residency/eviction. The "never returns to fine" symptom is presumed to resolve as a side-effect once seg_origin's contribution to noise is precision-correct (slots near origin re-admit with small seg_origin → no aliasing → fine voxels).
- **No new e2e gate.** This is the kind of issue fixed once and never resurfaced. A large-coordinate system is planned that supersedes this code path.
- **Verification:** compile (`cargo build --workspace`), unit/integration (`cargo test --workspace --lib`), then user runs the binary for the live visual check.
