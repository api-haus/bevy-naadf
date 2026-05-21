# 01 — streaming-v2 canonical context

**Date opened:** 2026-05-21
**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/`
**Branch:** `feat/streaming-v2` (based on `main @ 95c643e`)
**Path:** REDESIGN-AND-REAPPLY (not cherry-pick, not rebase)

Every non-review agent reads this file first, then their group file, before doing anything else.

## 1. Goal (verbatim user direction)

The user invoked `/delegate /tmp/streaming-v2-orchestration-brief.md /worktree /mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2` with the standing context "refactor landed, lets dedicate this session to applying the streaming in a new worktree branch that will be based on main branch".

Reapply the streaming voxel functionality from the old `feat/streaming-world` branch onto the refactored `main`, in the fresh worktree `feat/streaming-v2`. Foundation-rot consolidation approved during reapply (Step 4 Q&A 2026-05-21).

## 2. User decisions from Step 4 Q&A (2026-05-21)

Cite these verbatim in agent briefs.

- **Rot consolidation:** **Consolidate aggressively.** Land `Gate` trait adoption, `Residency::is_streaming()` SSoT, `world_size.rs` SSoT consumption, drop old branch's driver-branch chaos. Faithful-port-rule divergence APPROVED. Every divergence documented in `03-write-path-design.md` (or its phase's design doc).
- **R26 CPU page-table scope:** **Defer — decide after WRITE-path.** Phase 2 architect's S1 A/B/C choice dictates: if C wins (GPU-side rebuild), R26 stays out; if A wins (lazy-densify CPU mirror), fold R26 design into Phase 2; if B wins, defer to follow-up.
- **PR shape:** **Phased PRs per Phase 3 stage.** 3a / 3b / 3c / 3d each land as separate PRs against main. Each PR has its own gate set.
- **Old worktree state:** **Checkpoint-commit on old branch before proceeding.** Dispatch Sonnet commit sub-agent on the OLD worktree `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/` to checkpoint Phase A gate code (`streaming_multi_edit.rs` + wiring edits + 2 PNGs + `03-gate-hardening.md` appends). Design canon stays in tree.

## 3. Reuse audit summary (from `00-reuse-audit.md`)

Headline: **main has zero streaming primitives.** The reapply is wholesale-add for `streaming/*` and the e2e gates, targeted-extend for everything else.

Top reuse opportunities (audit categories):

| Row | Intent | Category | Note |
|---|---|---|---|
| 1 | `streaming/*` module (10 files) | NO-OVERLAP-BUILD-FRESH | Add verbatim, adapt `lib.rs` registration to D7's new module layout |
| 2 | `streaming_chunk_index_wc` WGSL SSoT | EXTEND | 5 call sites in `world_change.wgsl` convert flat→SSoT; new bind at `@group(0) @binding(8)` |
| 5 | `WorldData::set_voxels_batch` mixed-chunk WRITE path | ADAPT + redesign | Bug lives at NEW `world/data.rs:712-718` + `:735-740` + `aadf/edit.rs:389-442`; logic byte-identical to old branch |
| 7 | Editor `apply_edit_tool` | EXTEND | Thread `Option<Res<Residency>>` + extract `pick_and_dispatch_brush` pure helper (design canon from Phase A) |
| 8 | `WorldData::ray_traversal` 4 streaming-incompatible checks | EXTEND | All 4 intact on main (no partial fix); landable coherently |
| 9 | Editor brush helpers (`cube_brush` / `sphere_brush` / `paint_brush`) | EXTEND | 5 call sites for residency thread-through |
| 10 | `compute_change_groups` BFS flat indexing (S2 secondary) | EXTEND | At `render/construction/change_handler.rs:54-58` — unchanged on main; lands with 3c |
| 11 | CLI streaming options | ADAPT (significant) | Match main's inline `bin/e2e_render.rs::parse_gate_command` pattern; defer `cli.rs` lift |
| 13 | E2e gate scaffolding | **EXTEND - adopt the trait** | D6's `e2e/gate.rs::Gate` trait is dormant `#[allow(dead_code)]`; streaming gates are FIRST consumers — highest-leverage reuse |
| 18 | GPU noise dispatch + WGSL `noise_*.wgsl` | NO-OVERLAP-BUILD-FRESH | Replaces retired `voxel_noise` crate (D3); land verbatim from old branch |
| 21 | `world_size.rs` SSoT | EXACT-REUSE | Streaming reapply MUST consume `WORLD_SIZE_IN_SEGMENTS`, `WORLD_SIZE_IN_CHUNKS` from here; do not duplicate |
| 22 | R26 CPU page-table | BORDERLINE → DEFER | Per Step 4 Q&A; flips if S1 = A |

See `00-reuse-audit.md` for full 22-row table + 5 borderline narratives + 12 side notes.

## 4. WRITE-path foundation rot (from prior orchestration)

The paused `streaming-edit-mousepaint` Phase A investigation localized the WRITE-path bug at OLD `world/data.rs:894-899` (now NEW `world/data.rs:712-718` parallel + `:735-740` serial + `aadf/edit.rs:389-442`).

The bug: `set_voxels_batch` calls `build_chunk_edit_window_from_world` which reads from `chunks_cpu.get(chunk_idx).copied().unwrap_or(0)` — under streaming the CPU mirror is empty per the W2 invariant, so the function returns an all-zero 2048-u32 pre-edit window. Brush writes land on this zero window; non-brushed voxels in the same mixed chunk get re-written to EMPTY. Manifests as "edits with mouse cursor malform chunks around them, while leaving approximately half of the correct imprint" — verbatim user QA report 2026-05-20.

The W2 invariant ("CPU mirror stays empty under streaming") is asymmetric on the old branch: WRITE-state-write respects it; WRITE-state-READ does not. On main, neither layer has streaming awareness yet — both READ and WRITE paths are naïve flat-chunk-index.

Three S1 fix-direction options surfaced in Phase A side-notes:
- **A:** Lazy-populate CPU mirror on GPU-side admission [breaks W2 invariant — CPU mirror no longer empty under streaming]
- **B:** Route rebuild through a snapshot resource [breaks invariant differently — adds new shadow state]
- **C:** Change `set_voxels_batch` semantics under streaming to NOT rebuild — emit delta-only edit records, do rebuild on GPU [aligns with "GPU is source of truth"]

Phase 2 architect picks A/B/C. User picks via hard gate after Phase 2 deliverable. Per faithful-port rule, the chosen option is a deliberate divergence from C# NAADF and gets documented as such.

Related findings (Phase A side-notes, preserved as design canon):
- **S2:** `compute_change_groups` BFS at `render/construction/change_handler.rs:54-58` uses world-flat indexing under streaming; can produce AADF skip-distance bugs at brush-edge chunks. Secondary; lands with 3c.
- **S5 memory time-bomb:** `voxels_cpu`/`blocks_cpu` lazy-extend grows to ~437MB on first mixed-chunk edit at spatial offset ~109M. If S1=C, irrelevant (GPU rebuilds). If S1=A, R26 page-table folds in. If S1=B, deferred to follow-up.
- **S7 invariant asymmetry:** root cause naming for the WRITE-path bug; design phase must land the fix coherently across both READ and WRITE.

## 5. Refactor delta — what changed on main

From `00-reuse-audit.md` § CC-1: the D-checkpoint refactor (D1–D8 + aadf data-structure tightening) cleaned up the surface streaming hooks into. Specifically:

- **`world/data.rs` decomposed.** `WorldData` core lives at `world/data.rs` (CPU mirror, `ray_traversal`, `get_voxel_type`, `set_voxels_batch`). Edit batch helpers extracted to `aadf/edit.rs` (`build_chunk_edit_window_from_world`, `process_edit_batch`, `pack_chunk_pos`/`unpack_chunk_pos`). Other aadf primitives: `aadf/{block_hash,bounds,cell,construct,entity,generator}.rs`.
- **`editor/` is a plugin module** (D2). `editor/{mod,hud,ray,tools,ui_theme}.rs`. The new `apply_edit_tool` at `editor/mod.rs:106-217` is structurally identical to the old branch's but has NO `residency` param, NO `streaming_edit_mode` awareness, NO `pick_and_dispatch_brush` extracted helper. F2 toggle retired ("editing is always on in `AppMode::Playing`" — see `00-reuse-audit.md` § S5).
- **`render/construction/` is a directory** (D5). Sub-modules: `{bounds_calc,chunk_calc,config,entity_update,extract,hashing,change_handler,world_change}.rs` + `bounds_calc/tests.rs`. The W2 invariant docblock (old `render/construction/mod.rs:1017-1036`) has NO analogue on main — to be re-added at `render/construction/extract.rs:~90` as part of streaming reapply.
- **`render/prepare/` is a directory** (D4).
- **`e2e/` re-architected** (D6 steps 1–5). `e2e/gate.rs::Gate` trait + `GateKind` enum + `set_camera_pose(transform, position_split, pose)` helper at lines 1–138 — currently `#[allow(dead_code)]`, zero gates implement it. Streaming gates are the intended first consumers. Existing main gates listed in `GateKind`: Standard, Resize, OasisEdit, VoxGpuConstruction, SmallEditVisual, SmallEditRepro, VoxGpuOracle, VoxWebParity. CLI parsing inline in `bin/e2e_render.rs:134-348` (`parse_gate_command` if-ladder).
- **`lib.rs` lost -548 LOC** (D7). 5 new modules extracted: `app_config.rs`, `app_args.rs`, `app_mode.rs`, `camera/`, `window_config.rs`. `GridPreset` enum at `lib.rs:67-103` has Default/Vox/Empty/WebSkybox — no streaming arm.
- **`world_size.rs` SSoT** (D7). `WORLD_SIZE_IN_SEGMENTS = UVec3::new(16, 2, 16)` at `:16`. `WORLD_GEN_SEGMENT_SIZE_IN_GROUPS = 4` at `:22`. `WORLD_SIZE_IN_CHUNKS` derived at `:36-37` as `(256, 32, 256)`. `WORLD_SIZE_IN_VOXELS` derived at `:40`. Streaming MUST consume from here, not duplicate.
- **`voxel_noise` retired** (D3). No CPU noise path on main. Streaming's GPU noise dispatch (`streaming/noise_dispatch.rs` + `assets/shaders/noise_{fastnoiselite,oracle_dispatch,terrain}.wgsl`) is the canonical replacement.
- **`AssetProcessor` runtime path deleted** (D8). Affects how streaming-related assets are loaded — verify in port-mapping phase.
- **CI artefacts stale** (audit § S10): `.github/workflows/deploy-cloudflare.yml:11,56-76` + `.gitignore:8-9` still reference `voxel_noise`. Clean up alongside Phase 3a as PR follow-ups.

## 6. Approved deliberate divergences (faithful-port-rule exemptions)

**Note (Phase 3d, 2026-05-21 — always-streaming reframing):** Per user
directive "we are not supposed to introduce a streaming vs non-streaming
modes to our app. the app is always streaming, there is no going back."
the dual-mode runtime mode-gating infrastructure was dropped as dead code
in Phase 3d (see `04-impl-3d.md`):

- `GpuWorldMeta::streaming_active` removed (slot reverts to `_pad0`); the
  WGSL `streaming_chunk_index` branch in `world_data.wgsl` is gone (the
  helpers + binding 8 in `world_data.wgsl` were unreferenced anyway).
- `world_change.wgsl::streaming_chunk_index_wc` and
  `chunk_calc.wgsl::streaming_chunk_index_cc` collapsed to thin flat-coord
  SSoT shims; the `arrayLength(&window_indirection) <= 1u` short-circuit +
  the binding 8 declaration removed from all three WGSL files +
  `world_layout` / `construction_world_layout`.
- `ConstructionGpu::window_indirection_buffer` field + its alloc sub-block
  in `prepare_construction` dropped (the 512-u32 indirection table was
  never consulted by any shader at runtime).
- `WorldGpu::window_indirection_placeholder` field + every validation-
  harness `gpu_window_indirection` placeholder removed.
- `streaming::upload_window_indirection` system + its registration in
  `StreamingPlugin::build` dropped.
- The W2 invariant ("CPU mirror stays empty under streaming") is
  **relaxed**: under always-streaming the CPU mirror lazy-extends to full
  chunk-extent on first edit so the WRITE-path's Stage A/C arena
  bookkeeping (hash-dedup + block-slot allocation) works as on
  non-streaming presets. Reads of pre-edit content still go through the
  snapshot (Option B).
- The `Residency::is_streaming(&self) -> bool` predicate + free
  `streaming::is_streaming(opt: Option<&Residency>)` helper persist as
  semantically valid under always-streaming (= "this entity has a
  residency window").
- Per-preset install gating (`prepare_construction`'s
  `noise_dispatch_active = streaming_active || static_active` local
  variable) is **not runtime mode-gating** and persists. `GridPreset`
  variants (`Default` / `Vox` / `Empty` / `WebSkybox` /
  `ProceduralStreaming`) remain as install paths.

Per Step 4 Q&A 2026-05-21, the user explicitly approved these divergences from the old `feat/streaming-world` branch (= the C# faithful port). Document each one in the phase deliverable that lands it.

1. **`Gate` trait adoption.** Each streaming e2e gate implements `e2e::gate::Gate` rather than copy-paste `apply_streaming_*_defaults` overlay + driver-branch nested-if pattern from old branch. Audit recommends per row 13.
2. **`Residency::is_streaming(&self) -> bool` SSoT** + free `streaming::is_streaming(opt: Option<&Residency>) -> bool` for `Option` callers. Replaces old branch's six inline copies of `residency.is_some_and(|r| r.window.capacity() > 1)`. Audit recommends per row 4 + § S4. **Phase 3d note:** semantically valid under always-streaming (= "this entity has a residency window"); kept.
3. **`world_size.rs` SSoT consumption** for `WORLD_SIZE_IN_SEGMENTS`, `WORLD_SIZE_IN_CHUNKS`, `WORLD_SIZE_IN_VOXELS`, `WORLD_GEN_SEGMENT_SIZE_IN_GROUPS`. Replaces old branch's hard-coded duplicates. Audit recommends per row 21 + § S3.
4. **`pick_and_dispatch_brush` pure helper extraction in `editor/mod.rs`** — preserves design canon from Phase A as a structural fix for the synthetic-cursor injection problem. Audit recommends per row 7.
5. **W2 invariant docblock re-add at `render/construction/extract.rs:~90`** — **Phase 3d amends:** the invariant statement now reads "under always-streaming the CPU mirror is lazy-extended on first edit; pre-edit content is read through `WorldDataSnapshot`". The docblock location is kept as the design-canon discoverability anchor.
6. **WRITE-path semantics: Option B (snapshot resource).** Chosen by Phase 2 architect; landed in 3d. `aadf/edit.rs::build_chunk_edit_window_from_world` takes `Option<&WorldDataSnapshot>` and decodes the pre-edit 2048-u32 window from the snapshot under always-streaming; `world/data.rs::set_voxels_batch` / `set_chunks_uniform_batch` take the snapshot, lazy-extend `chunks_cpu` to full extent on first edit, and read `old_state` from the snapshot. Stage B (free old voxel slots) is suppressed under streaming because the old block_ptr references the GPU's allocation, not a CPU-side blocks_cpu offset.

Not approved (faithful-port rule still binding):
- CLI surface: stay with main's inline if-ladder pattern; do NOT lift `cli.rs` from old branch. Per Step 4 Q&A + audit row 11 + § S9.
- F2 edit-mode toggle: do NOT re-introduce. Main retired it intentionally in D2. Per audit § S5.
- `bevy-instamat` integration: out of scope; not on main. Per audit row 19 + § CC-2.
- R26 CPU page-table as explicit data structure: deferred. Decide after Phase 2 WRITE-path choice.

## 7. Required reading (per agent)

Every agent reads:
1. **THIS FILE** (`01-context.md`).
2. **`00-reuse-audit.md`** — full table + borderline section + cross-cutting observations + side notes.
3. **Their group file** (`02-port-surface.md` / `03-write-path-design.md` / `04-impl-*.md` / `05-regression.md`).

Phase 2 (write-path-design) ALSO reads:
4. `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/docs/orchestrate/streaming-edit-mousepaint/03-gate-hardening.md` — full Phase A trace, especially the WRITE-path investigation finding and the S1 A/B/C side-notes (S1, S7).
5. `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/docs/orchestrate/streaming-edit-mousepaint/00-reuse-audit.md` — cross-cutting observation § A on `ray_traversal` four-touch-point streaming asymmetries; § C on six `is_streaming` copies rot.
6. `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/docs/orchestrate/streaming-edit-w2/03-design.md` — § 0 W2 invariant statement ("CPU mirror stays empty under streaming"). Load-bearing for redesign decision.
7. `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/docs/orchestrate/streaming-edit-w2/05-impl-fix.md` — §§ 8.1, 8.5, 8.10 streaming widening template; §§ 8.2, 8.4, 8.7 GPU-dispatch concern (out of scope, may already be moot).

Phase 3 impls reads their phase's design doc + relevant prior-phase impl logs.

Phase 4 (regression) reads all of `04-impl-*.md`.

## 8. Forbidden moves (binding, every agent)

From project `CLAUDE.md`:
- **NEVER run `cargo run --bin bevy-naadf`** as a verification step. Use deterministic gates only.
- **The user does the live visual check. Don't pre-empt.**
- If a runtime behavior needs programmatic proof and no e2e gate covers it, **add a gate** — don't smoke the binary.
- Verification surface: `cargo build --workspace`, `cargo test --workspace --lib`, `cargo run --bin e2e_render -- <mode>` (always wrap in `timeout 120s`).

From global `CLAUDE.md` + memory:
- Faithful-port rule still binds outside the six approved divergences in § 6 above. New divergences need explicit user approval + addition to § 6.
- Never `git push`; only user pushes.
- Never amend commits unless explicitly asked.
- Never commit unless explicitly asked (orchestrator dispatches checkpoint commits via skill).
- e2e gates must fail fast (wrap `cargo run` in `timeout 120s`).
- e2e must drive actual main binary — same App, same args. If a CLI flag works for e2e but not for `cargo run --bin bevy-naadf`, the e2e is fake.
- Primitives → analytical invariants → composition → e2e. System must self-report unfulfilled state analytically, not via screenshots.
- Multiple runs rule out false positives — non-deterministic bugs need ≥3 runs on suspect side + ≥2 on reference side.
- SSoT vs agentic constant divergence — audit phases must enumerate all such constants.
- Vigilance preamble for CG work: open every agent brief with "This is a significant task in computer graphics — be vigilant; verify every file:line ref with Read/Grep before citing." Audit § S12 confirmed this catches errors.
- Sub-agent research-only compliance: `general-purpose` agents may disobey "NO EDITS/NO BUILDS" briefs — prefer `Explore` / `delegate-architect` to cap blast-radius structurally; check `git status` after research phases.

Pivot-specific:
- Old worktree `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/` is READ-ONLY design-canon archive. Agents may Read its `src/` and `docs/orchestrate/` for reference; do not mutate.
- Do NOT chase W2 GPU-dispatch overwrite (§ 8.2 / § 8.4 / § 8.7 of old `streaming-edit-w2/05-impl-fix.md`). Out of scope; may already be moot post-refactor; revisit only if a Phase 4 regression gate fails.
- Do NOT re-introduce F2 edit-mode toggle (audit § S5).
- Do NOT re-introduce CPU `voxel_noise` crate or its references (audit row 20 + § S10).
- Do NOT trust file:line refs inherited from prior orchestration docs without verifying — the refactor moved many of them (audit § CC-3 + § S12).

## 9. Repro environment

- New worktree: `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/`
- Branch: `feat/streaming-v2` (based on `main @ 95c643e`)
- Build: `cargo build --workspace`
- Tests: `cargo test --workspace --lib`
- E2e gates available on main (run with `timeout 120s cargo run --bin e2e_render -- <args>`):
  - `baseline` / `--validate-gpu-construction` / `--edit-mode` / `--entities` / `--vox-e2e` / `--oasis-edit-visual` / `--runtime-edit-mode` / `--small-edit-visual` / `--small-edit-repro` / `--vox-gpu-oracle` / `--vox-web-parity` / `--vox-horizon-parity` (verify exact CLI in `bin/e2e_render.rs:134-348`)
- E2e gates added by this orchestration (Phase 3d) will land as new `GateKind` variants + new modules under `e2e/streaming_*.rs`.
