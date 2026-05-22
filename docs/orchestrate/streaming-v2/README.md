# streaming-v2 — orchestration index

Reapply the streaming voxel functionality from old `feat/streaming-world` onto refactored `main`. Redesign-and-reapply, not cherry-pick. Foundation-rot consolidation approved during reapply (deliberate faithful-port-rule divergence, see `01-context.md` § 6).

**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/`
**Branch:** `feat/streaming-v2` (based on `main @ 95c643e`)
**Old branch preserved as design canon:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/` (HEAD `6b3cccc` after Phase A preservation commit)

## Execution mode

**Distributed.** Phase 2's WRITE-path semantics decision (S1 A/B/C) requires a mid-run hard gate that consolidated mode forbids. Bulk of work is breadth-first (parallel-safe streaming module add + e2e gate adoption + WGSL widening) rather than design↔impl-coupled — distributed's structural fit.

## Files

- `README.md` — this index.
- `00-reuse-audit.md` — Phase 0 re-implementation audit (22 rows, 5 borderline, 12 side-notes). Read first by every subsequent agent.
- `01-context.md` — canonical context bundle. Required reading for every non-review agent.
- `02-port-surface.md` — Phase 1: per-file disposition mapping. **Created lazily by Phase 1 architect.**
- `03-write-path-design.md` — Phase 2: WRITE-path semantics architecture (S1 A/B/C). **Created lazily by Phase 2 architect.**
- `04-impl-3a-streaming-core.md` — Phase 3a: `streaming/*` module + CLI + GPU noise dispatch. **Lazy.**
- `04-impl-3b-write-path.md` — Phase 3b: WRITE-path redesign. **Lazy.**
- `04-impl-3c-read-path.md` — Phase 3c: editor brushes + `ray_traversal` 4-pt widening + WGSL widening. **Lazy.**
- `04-impl-3d-e2e-gates.md` — Phase 3d: streaming e2e gates with `Gate` trait adoption. **Lazy.**
- `05-regression.md` — Phase 4: e2e sweep + final user-visual gate. **Lazy.**

## Agent groups

| Group | Owner | Reads | Writes |
|---|---|---|---|
| audit | `delegate-auditor` (sonnet) | brief + old-branch design canon | `00-reuse-audit.md` |
| port-mapping | `delegate-architect` (opus) | `01-context.md` + `00-reuse-audit.md` + old-branch streaming code | `02-port-surface.md` |
| write-path-design | `delegate-architect` (opus) | `01-context.md` + `00-reuse-audit.md` + `02-port-surface.md` + old-branch `streaming-edit-w2/`, `streaming-edit-mousepaint/` Phase A | `03-write-path-design.md` |
| impl-3a | `general-purpose` (opus) | `01-context.md` + `02-port-surface.md` + relevant old-branch code | `04-impl-3a-streaming-core.md` + code under `crates/bevy_naadf/src/streaming/*` + `cli.rs` + `assets/shaders/noise_*.wgsl` |
| impl-3b | `general-purpose` (opus) | `01-context.md` + `03-write-path-design.md` | `04-impl-3b-write-path.md` + code under `world/data.rs` + `aadf/edit.rs` + maybe `world_change.wgsl` |
| impl-3c | `general-purpose` (opus) | `01-context.md` + `02-port-surface.md` + `03-write-path-design.md` | `04-impl-3c-read-path.md` + code under `editor/*` + `world/data.rs` ray_traversal + WGSL widening |
| impl-3d | `general-purpose` (opus) | `01-context.md` + `02-port-surface.md` + `e2e/gate.rs` | `04-impl-3d-e2e-gates.md` + code under `e2e/streaming_*.rs` + new `GateKind` variants |
| regression | `general-purpose` (opus) | `01-context.md` + all `04-*.md` impl logs | `05-regression.md` |

## Phase checklist

- [x] Step 1 — Restate and scope
- [x] Step 2 — Re-implementation audit (`00-reuse-audit.md`)
- [x] Step 2.5 — Mode selection: distributed
- [x] Step 3 — Method presentation
- [x] Step 4 — Architectural Q&A (rot consolidation: aggressive · R26: defer-decide-after-write-path · PR shape: phased per stage · old worktree: checkpoint-commit)
- [x] Step 5 — Shared-context files (`README.md` + `01-context.md`)
- [x] Preservation checkpoint commit on OLD worktree (`feat/streaming-world @ 721c320`)
- [x] Phase 1 — port-surface mapping (`02-port-surface.md` — ~102 rows, 7 decisions, 12 assumptions, 14 side-notes) — committed at `5de51f8`
- [x] Phase 2 — WRITE-path semantics architecture (`03-write-path-design.md` — recommends Option B, snapshot resource) — committed at `059f651`
- [x] **HARD GATE** — user picked Option B (snapshot resource); deliberate divergence approved per faithful-port rule
- [x] Phase 3a — scaffold (WGSL widening + bind group + Residency stub + W2 docblock + 3 noise WGSL files) — `04-impl-3a.md`, committed at `4325b1a`. 183/183 tests, baseline bit-identical.
- [x] Phase 3b — module + WorldDataSnapshot scaffold + streaming_window gate (10 streaming/*.rs files + GridPreset::ProceduralStreaming + StreamingPlugin body + Gate trait first consumer) — `04-impl-3b.md`, committed at `777326f`. 266/266 tests, streaming preset cold-starts cleanly. 3 architectural debts surfaced.
- [x] Phase 3c-substrate — READ-path widening + brush plumbing + mouse-pick gate (substrate) (`pick_and_dispatch_brush` extraction, Option<&Residency>+Option<&WorldDataSnapshot> threading, populate_slot/evict_slot/read_chunk API, StreamingMousePickGate, OasisAssert mode-gated dispatch — 3b debt 1 partial resolution) — `04-impl-3c.md`, committed at `b81892d`. 270/270 tests, mouse-pick gate FAILS pre-fix with deterministic signal across 3 runs (correct behavior — gate detecting the absent snapshot population).
- [x] Phase 3c-tail blocked-diagnostic — smell-driven escape identified noise_terrain pipeline infrastructure gap; recommended 3-way split — `04-impl-3c-tail.md`, committed at `50663ee`. No source edits.
- [x] Phase 3c-tail-A — noise_terrain pipeline infrastructure (NaadfPipelines + ConstructionGpu + ConstructionBindGroups fields, prepare_construction alloc block, MIXED_BLOCKS_PER_CHUNK_BUDGETED constant) — `04-impl-3c-tail-A.md`, committed at `556c3fb`. 270/270 tests, baseline bit-identical, streaming-window end-to-end with `dispatched_once=0` as expected.
- [x] Phase 3c-tail-B — GPU producer streaming-admission arm (+328 / -17 LOC in `producer.rs`; Q1 dispatch_offset cross-shader semantic + Q2 32× workgroup multiplier accept-the-cost decisions documented in `04-impl-3c-tail-B.md` § 7) — committed at `<TBD by orchestrator commit>`. 270/270 tests, baseline bit-identical, streaming-window `dispatched_once > 0` across 3 runs (141 / 179 / 171 at f=150), streaming-mouse-pick still FAILs deterministically (snapshot empty — 3c-tail-C's job).
- [x] Phase 3c-tail-C — per-admission GPU→CPU readback + StreamingPlugin wiring + ray_traversal block/voxel descent under streaming (~700 LOC across 5 files: `streaming/noise_dispatch.rs`, `streaming/snapshot.rs`, `streaming/mod.rs`, `render/construction/{readback,producer,mod}.rs`, `world/data.rs`). Analytical clause of streaming-mouse-pick now PASSES deterministically (3/3 runs: hover_hit=Some(world_pos≈(2049, 254, 2048)), brush_fired=true). Framebuffer clause STILL fails (rect Δ ≈ 7.34-7.47 < 8.00 floor) — root cause is the WRITE-path under streaming (`set_voxels_batch` returns empty edits because `build_chunk_edit_window_from_world` reads the empty `chunks_cpu`); fix is 3d's territory per the brief's explicit constraint. — `04-impl-3c-tail-C.md`, committed at `<TBD by orchestrator commit>`. 272/272 tests (+2 streaming-readback unit tests).
- [x] Phase 3d — always-streaming reframing (dual-mode dead-code cleanup: `world_meta.streaming_active` + window_indirection binding 8 + `upload_window_indirection` system + WGSL branches dropped) + WRITE-path semantics under Option B (`build_chunk_edit_window_from_world` snapshot consultation, `set_voxels_batch` / `set_chunks_uniform_batch` streaming-aware signature + lazy-grow `chunks_cpu` + snapshot-sourced `old_state`). 272/272 tests, baseline bit-identical, **streaming-mouse-pick FULL PASS deterministically across 3 runs** (rect Δ=12.58/13.12/17.47, voxels_cpu Δ=3104/3104/3136, pending_edits Δ=1). Remaining e2e gates (streaming_edit + streaming_multi_edit + streaming_aadf_parity) DEFERRED to 3d-tail per brief explicit scope-out. — `04-impl-3d.md`, committed at `<TBD by orchestrator commit>`.
- [ ] Phase 3d-tail — remaining streaming e2e gates (streaming_edit + streaming_multi_edit + streaming_aadf_parity) — consult `03-write-path-design.md` § 10 + § 11
- [x] Phase 3d-tail (multi-concern dispatch 2026-05-21) — `--streaming` CLI flag on production binary + per-voxel deterministic color jitter (±10% brightness, position-hashed) + `--oasis-edit-visual` brush 4× (radius 30 → 120) + perf observation system for `--streaming-mouse-pick` (no fix). 272/272 tests, baseline / vox-e2e / vox-gpu-oracle / oasis-edit-visual / streaming-mouse-pick (×5) all PASS. Perf-obs headline: cold-start hitch is OUTSIDE the per-frame render graph (render_cpu_total ≤ 0.08ms even during 1.5-second hitches). — `04-impl-3d-tail.md`, committed at `<TBD by orchestrator commit>`.
- [x] Phase 3e — **port-as-is replacement of the snapshot/readback WRITE+READ path** (`04-impl-3e-port-as-is.md`). Deleted the invented `WorldDataSnapshot` resource + per-admission GPU→CPU readback (`StreamingSnapshotReadback`, ~1.5 GiB/cycle perf-budget violation) and ported the OLD `feat/streaming-world` `streaming-edit-w2` solution: `streaming_chunk_index` spatial-pointer WRITE/READ path, `Residency`-threaded brushes/editor/`ray_traversal`/`set_voxels_batch`/`set_chunks_uniform_batch`. 263/263 tests, baseline + `--oasis-edit-visual` PASS. `--streaming-mouse-pick` FAILs (×3, deterministic) — `ray_traversal -> None` on un-edited streaming terrain; faithful-port outcome (OLD's vestigial-CPU-mirror is empty until the WRITE path grows it). Cold-start perf-obs: `dt_p50` settles ~4.3 ms, `dt_max` ~107-131 ms — **no GiB-class readback hitches**; budget restored. — committed at `<TBD by orchestrator commit>`.
- [x] Phase 3f — **bounded per-pick GPU→CPU readback** for the streaming editor mouse-pick (`04-impl-3f-bounded-pick-readback.md`). Net-new `streaming/pick_readback.rs` (~430 LOC): a cross-frame `map_async` state machine that copies **one 16-byte G-buffer pixel** out of the existing `FrameGpu::first_hit_data` per pick (no shader change, no new GPU buffer). `pick_and_dispatch_brush` falls back to the read-back hit when the streaming CPU mirror is empty over un-edited terrain. 271/271 tests (+8 readback-primitive unit tests), `baseline` + `--oasis-edit-visual` PASS. `--streaming-mouse-pick` ×3: **analytical clause `hover_hit + brush_fired` PASSES deterministically** (`Some(RayHit{voxel_pos:(2049,252,2048),type:1}), brush_fired=true` ×3) — the bounded pick resolves over un-edited streaming terrain. Framebuffer clause FAILs ×3 (rect Δ 7.27-7.66 < 8.00 floor) — isolates a **remaining streaming WRITE-path GPU-render issue** (`change_handler.rs` flat-index BFS under streaming = `01-context.md` S2, + the gate fires the pick mid-cold-start so the captures straddle terrain convergence); reported precisely, gate not edited. Cold-start perf-obs: `dt_p50` ~4.20-4.25 ms steady-state, `dt_max` ~172-181 ms (pipeline compile, **not** the GiB-class readback hitch); per-pick transfer is 16 bytes — budget respected. — committed at `<TBD by orchestrator commit>`.
- [x] Phase 3g — **diagnosis of the streaming brush WRITE→render gap** (`04-impl-3g-write-render-diagnosis.md`). DIAGNOSE-FIRST, NO FIX APPLIED — routed. The framebuffer clause fails because the streaming GPU `chunks`/`blocks`/`voxels` buffers are written by **three-to-four mutually-incompatible addressing schemes**: the CPU edit WRITE path (`streaming_chunk_index`) is **slot-major** (`slot·4096+chunk_in_seg_idx`); the GPU apply path (`world_change.wgsl::streaming_chunk_index_wc`) + the GPU renderer (`world_data.wgsl`) are **flat full-world**; the GPU producer is itself split (`chunks[]` flat-window-local, bounds dispatches slot-major, block/voxel content append-allocated). Phase 3d collapsed the GPU side to flat ("always-streaming") but left the CPU resolver + `lib.rs:131-149` SSoT + `cpu_and_wgsl_chunk_index_agree` test all slot-major; Phase 3e port-as-is'd the OLD slot-major CPU path back in — coherent on OLD's slot-major GPU, incoherent on NEW's post-3d flat GPU. The brush edit's `apply_*_change` writes land at addresses the renderer never reads — provably (`slot·4096+240 = 1052544` has no integer slot solution). Prior suspect `change_handler.rs` flat-index BFS **tested and CLEARED** (it takes/emits group positions, not buffer addresses — S2 struck as misdiagnosis). Deep multi-site rot ("dual addressing schemes for one buffer" smell) — per brief Fix scope, routed to orchestrator for a Phase 3h / `/refactor` address-scheme reunification. `cargo build` clean, 271/271 tests, `baseline` + `--oasis-edit-visual` PASS, `--streaming-mouse-pick` ×3 analytical PASS / framebuffer FAIL (rect Δ 7.55/7.36/7.36 < 8.00). No source / gate edited. — committed at `<TBD by orchestrator commit>`.
- [x] Phase 3h — **address-scheme reunification audit + context + design** (`04-impl-3h-reuse-audit.md`, `04-impl-3h-context.md`, `04-impl-3h-design.md`). Re-implementation audit verified the OLD slot-major WGSL family is the port-as-is restoration target + NEW's CPU page-table is intact. Architect traced the previously-untraced **symptom 2** ("every reposition the world moves forward") — window-local renderer `chunk_pos` indexed against a flat-full-world `chunks[]` read; same root as symptom 1 (no `window_indirection`), resolved by the same restoration. **HARD GATE** — architect surfaced that NEW's block/voxel layer (append-cursor allocator, pointer baked in chunk word) is genuinely different from OLD's pure-spatial R26; user picked **"chunk layer only"** scope (authorized divergence from full port-as-is) — restore slot-major + `window_indirection` for the `chunks` buffer; keep NEW's block/voxel allocator; block/voxel consolidation + ~1 GB VRAM budget routed to a separate follow-up phase.
- [x] Phase 3h-gate — symptom-2 e2e gate `--streaming-window-shift` authored; pre-fix captures show the world-shift artefact (`04-impl-3h-gate.md`)
- [x] **HARD GATE** — user confirmed the symptom-2 gate captures show the world-shift artefact (2026-05-21)
- [x] Phase 3h-impl — chunk-layer slot-major reunification landed in full (`04-impl-3h-impl.md`). 271/271 tests; `baseline` + `--oasis-edit-visual` PASS; **symptom 2 resolved** (`--streaming-window-shift` PASS); symptom 1 WRITE→render path proven (one observed `--streaming-mouse-pick` full PASS, rect-Δ 43). Two streaming-infra bugs found+fixed (`clear_streaming_bound_slots` clobbering slot-major writes; a `RenderQueue` parallelism hazard). **Residual: bimodal render non-determinism** (streaming preset renders full-world vs all-sky run-to-run, post-cold-start) blocks a deterministic `--streaming-mouse-pick` ×3 pass — routed to Phase 3i.
- [x] Phase 3i — diagnosed the residual streaming render non-determinism (`04-impl-3i-race-diagnosis.md`). Root cause: the streaming GPU producer chain produces a **non-deterministic `chunks` buffer for a fixed noise seed** (~2000 surface chunks flip out of the CHILD class run-to-run → terrain band collapses → all-sky; ~12% render rate). Renderer + `window_indirection` proven clean by GPU readback; the Phase 3h leading hypothesis (`write_buffer` staging race) **disproven**. Two contained real bugs found alongside — H1 (degenerate 16-byte `hash_map` placeholder) and H2 (W3 bounds-init seed fires against empty chunks) — both disproven as the bimodality cause but should be fixed. Root cause is **H4**: a producer-chain concurrency hazard (the 512-separate-submit producer shares one global `segment_voxel_buffer` scratch + `block_voxel_count` cursor across all segment dispatches without a pinned per-segment happens-before) — narrowed to 3 candidate sub-mechanisms; isolation deferred to the fix phase.
- [x] Phase 3i-impl — consolidated R→A→I (`04-impl-3i-impl.md`). **Landed (contained, no regressions):** H1 (real 16 MiB `hash_map` + `hash_coefficients` for the streaming/static presets — the producer was running against a 16-byte placeholder), H2 (W3 bounds-init seed gated on `cold_start_complete` so it no longer fires against an empty `chunks`), H4 deterministic admission tie-break (`process_pending_admissions` sort — removes the `HashMap`-iteration-order non-determinism), `--streaming-window-shift` all-sky liveness clause. `cargo build` clean, 271/271 tests, `baseline` + `--oasis-edit-visual` PASS, `--streaming-window-shift` PASS ×3. **H4 root cause ESCALATED:** the streaming producer chain is block/voxel **address-incoherent** — `calc_block` allocates `blocks`/`voxels` with a global append cursor while `compute_block_bounds`/`compute_voxel_bounds` read+RMW at a slot-major `dispatch_offset`; the two have no relation. Contained fixes attempted (deferred slot-sorted dispatch; full-world-flat bounds rework) deadlock or still render all-sky. With the tie-break the streaming preset is now **deterministic all-sky** (38/38 `--streaming-mouse-pick` FAIL, vs the pre-fix ~12% coin-flip). `--streaming-mouse-pick` cannot pass until the block/voxel layer is made coherent.
- [ ] **LOOP-DETECTION CIRCUIT-BREAKER (2026-05-22)** — four independent agents (3g diagnosis, Phase 3h architect § Side notes A/C, Phase 3h impl log, Phase 3i-impl) have converged on the same foundation: the streaming producer's block/voxel allocator layer is rot that needs a `/refactor`, not another point-fix. `/delegate` iteration is paused here. Recommended next phase: a `/refactor` that picks ONE block/voxel addressing scheme — {append-cursor-coherent, pure-spatial R26} — and makes producer + bounds + renderer all consume it (a user-scoped decision; it intersects the ~1 GB VRAM budget). In that scope: also reunify `bounds_calc.wgsl` (a chunk-layer site Phase 3h missed — still flat-indexes `chunks`).
- [ ] **HARD GATE** — user live-visual on streaming preset (cube renders + world stays fixed on reposition) — blocked on the block/voxel `/refactor`
- [ ] Phase 4 — regression sweep (`05-regression.md`)
- [ ] **HARD GATE** — user live-visual verification on streaming preset (walkback + edit)
- [ ] Exit

## Current state for handoff

**HEAD (pre-checkpoint) on `feat/streaming-v2`.** 3c-tail-B producer arm landed (+328 LOC in `producer.rs`). All tests + baseline gate passing. Streaming preset cold-starts cleanly + walks the residency window + the producer arm fires per-admission (`dispatched_once` ramps deterministically). Mouse-pick gate still FAILS deterministically because the snapshot remains empty — flipping it to PASS is 3c-tail-C's acceptance criterion (per-admission GPU→CPU readback wiring).

Next dispatch: 3c-tail-C. Brief spec already documented in `04-impl-3c-tail.md` § 4.3 — extend `render/construction/readback.rs` with a per-admission state machine + wire into `StreamingPlugin::build`'s `ExtractSchedule`. Pre-load items flagged for 3c-tail-C's brief author in `04-impl-3c-tail-B.md` § 9 S8 (`BLOCKED_PER_SEGMENT` SSoT lifting + 2-submit-per-admission completion observation).

## Sequenced scope

In scope (verified by `00-reuse-audit.md`):
- `streaming/*` module wholesale add (10 files; row 1)
- `streaming_chunk_index_wc` SSoT in WGSL (row 2) + CPU SSoT (row 3)
- `is_streaming` SSoT predicate via `Residency::is_streaming()` (row 4) — first-time landing, no inline copies to consolidate
- WRITE-path redesign per S1 A/B/C (row 5) — gates Phase 2
- W2 invariant docblock at `extract.rs:90` (row 6)
- Editor `apply_edit_tool` + `ray_traversal` 4-pt widening (rows 7, 8) + brush plumbing (row 9)
- `extract_world_changes` + `compute_change_groups` flat-indexing widening (row 10) — secondary, lands with 3c
- CLI streaming options matching main's inline pattern (row 11) — defer cli.rs lift
- `GridPreset::ProceduralStreaming` variant + install path (row 12)
- E2e gates with `Gate` trait adoption (rows 13–16)
- `hash_coefficients` SSoT consumers (row 17)
- GPU noise dispatch + WGSL noise shaders (row 18)
- `world_size.rs` SSoT consumers (row 21)

Out of scope (defer to followup orchestrations):
- bevy-instamat integration (row 19 — brief was wrong, not on main)
- `voxel_noise` CI cleanup (`.github/workflows/deploy-cloudflare.yml` + `.gitignore` stragglers; flag in PR follow-ups section)
- R26 CPU page-table as explicit data structure (row 22 — defer-decide-after-WRITE-path; flips if S1 = A)
- TAA hash world-identity, farlands-precision orchestrations from old branch
- W2 GPU-dispatch overwrite (§ 8.2 / § 8.4 / § 8.7 of old `streaming-edit-w2/05-impl-fix.md`)
- `texture_array/*` module (old-branch-only)
- F2 toggle re-introduction (`editor/mod.rs:106-126` retired it — see `00-reuse-audit.md` § S5)
