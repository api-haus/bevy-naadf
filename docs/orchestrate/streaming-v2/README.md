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
- [ ] Preservation checkpoint commit on OLD worktree (`feat/streaming-world` — Phase A gate code + screenshots)
- [ ] Step 6 — Phase 1 dispatch: port-surface mapping (`delegate-architect` → `02-port-surface.md`)
- [ ] Step 6 — Phase 2 dispatch: WRITE-path semantics architecture (`delegate-architect` → `03-write-path-design.md`)
- [ ] **HARD GATE** — user picks S1 A/B/C; user-approved divergence documented
- [ ] Step 6 — Phase 3a dispatch: streaming core + CLI + GPU noise (`general-purpose` → `04-impl-3a-streaming-core.md`)
- [ ] Step 6 — Phase 3b dispatch: WRITE-path redesign (`general-purpose` → `04-impl-3b-write-path.md`)
- [ ] Step 6 — Phase 3c dispatch: read-path widening + brushes (`general-purpose` → `04-impl-3c-read-path.md`)
- [ ] Step 6 — Phase 3d dispatch: e2e gates with `Gate` trait adoption (`general-purpose` → `04-impl-3d-e2e-gates.md`)
- [ ] Step 6 — Phase 4 dispatch: regression sweep (`general-purpose` → `05-regression.md`)
- [ ] **HARD GATE** — user live-visual verification on streaming preset (walkback + edit)
- [ ] Exit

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
