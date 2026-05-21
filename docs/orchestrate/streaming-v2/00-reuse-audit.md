# streaming-v2 — Phase 0 re-implementation audit

**Worktree audited:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/` (`feat/streaming-v2` based on `main @ 95c643e`).
**Audit date:** 2026-05-21.
**Brief:** `/tmp/streaming-v2-orchestration-brief.md`.
**Old-branch design canon (READ-ONLY):** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/`.

## TL;DR

**Main has ZERO streaming primitives** — no `streaming/` module, no
`Residency`, no `WindowedSlotMap`, no `streaming_chunk_index` CPU or
WGSL SSoT, no `noise_*.wgsl`, no `cli.rs`, no
`GridPreset::ProceduralStreaming` variant, no `bevy-instamat` crate
(the brief's "Main also has bevy-instamat" assertion is **wrong** —
verified against `/Cargo.toml` workspace members and against the
streaming-v2 worktree's `crates/` directory). The D-checkpoint refactor
restructured the modules streaming hooks into (`aadf/edit.rs`,
`render/construction/{extract,change_handler,world_change}.rs`,
`editor/{mod,tools}.rs`, `e2e/{gate,gates}.rs`, `bin/e2e_render.rs`,
`app_args.rs`, `voxel/grid.rs`, `world/data.rs`, `world_size.rs`) but
did not add any streaming-aware scaffolding pre-emptively.

This means the streaming-v2 reapply is mostly **wholesale-add** for the
streaming-proper code (the 10 `streaming/` files) and **targeted
extension** of the refactored modules — almost nothing on main needs
to be redesigned around, but the bug surfaced by the streaming-edit
investigation (`set_voxels_batch` rebuild-from-empty CPU mirror under
streaming) lands at NEW file:lines (`world/data.rs:712-756` parallel
+ `aadf/edit.rs:389-442` rebuild helper) — the file moved, the logic
is intact.

The single load-bearing surprise: **D6 step 2 landed `e2e/gate.rs`'s
`GateKind` enum + `Gate` trait + `set_camera_pose` helper** (the
shared per-gate abstraction the old branch's nine streaming e2e gates
duplicate scaffolding for). New streaming gates SHOULD adopt this
trait rather than the old streaming branch's copy-paste
`apply_streaming_*_defaults` + driver-branch pattern. This is the
single non-trivial reuse opportunity the refactor offers.

## Master audit table — streaming-v2 intent vs main candidates

| # | streaming-v2 intent | candidate on main (file:line) | category | action recommendation |
|---|---|---|---|---|
| 1 | `streaming/` module (10 files: camera, chunk_index, chunk_source, composition_tests, mod, noise_dispatch, noise_fastnoiselite, noise_fastnoiselite_cpu_oracle, residency, sliding_window, windowed_slot_map) | **None.** Verified by `find /crates/bevy_naadf/src/streaming -type f` → "No such file or directory" + grep for `Residency`/`WindowedSlotMap`/`StreamingPlugin` returning zero hits. | `NO-OVERLAP-BUILD-FRESH` | Add the directory verbatim from the old branch as the starting point. Adapt only its `lib.rs` registration site (D7 moved a lot of `lib.rs`). |
| 2 | WGSL `streaming_chunk_index_wc` SSoT in `world_change.wgsl` | `world_change.wgsl:299-627` writes via flat `chunk_idx = chunk_pos.x + chunk_pos.y * size_in_chunks.x + chunk_pos.z * size_in_chunks.x * size_in_chunks.y` at 5 sites (lines 333, 463, plus the 3 layered descents in `apply_group_change` / `apply_chunk_change` / `apply_block_change` / `apply_voxel_change`); zero `window_indirection` binding, zero `EMPTY_SLOT` sentinel. | `EXTEND` (with the same widening shape the old branch landed) | Wire `streaming_chunk_index_wc` per old `world_change.wgsl:143-169`. Add `@group(0) @binding(8) var<storage, read> window_indirection` to the bind group layout (currently 8 bindings in `mod.rs`'s `ConstructionGpu`). Five call sites convert from flat → SSoT. |
| 3 | CPU `streaming_chunk_index` SSoT helper | **None** — no `streaming::chunk_index` module on main. (Old branch: `streaming/chunk_index.rs:51-150` + a `#[cfg(test)]` copy that re-exports it from the parity gate.) | `NO-OVERLAP-BUILD-FRESH` | Land as part of (1); zero overlap with anything on main. |
| 4 | `is_streaming(residency: Option<&Residency>) -> bool` SSoT predicate (the "six copies of `residency.is_some_and(\|r\| r.window.capacity() > 1)`" rot the prior orchestration's audit §C named) | **None** — no `Residency` type on main; the inlined check pattern doesn't yet exist because the type doesn't exist. | `NO-OVERLAP-BUILD-FRESH` | First-time landing — DO NOT replicate the inline pattern. Lift to one canonical site (probably `streaming::residency::Residency::is_streaming(&self) -> bool` + free `streaming::is_streaming(opt: Option<&Residency>) -> bool` for `Option` callers) before the call sites multiply. The cross-cutting observation §C in the prior audit is now an avoidable mistake, not an inherited one. |
| 5 | `WorldData::set_voxels_batch` mixed-chunk WRITE path (the S7 rebuild-from-empty-CPU-mirror bug) | `world/data.rs:616-975` — `set_voxels_batch` body, with the parallel-task closure calling `build_chunk_edit_window_from_world` at `:713-718` and `:735-740` (was OLD `world/data.rs:894-899` per the streaming-edit-mousepaint Phase A investigation). The rebuild helper itself is now at `aadf/edit.rs:389-442` (was decomposed out of `world/data.rs`). | `ADAPT` + **redesign per S1 option A/B/C** | The bug lives at the equivalent NEW location. The S1 WRITE-path semantic decision (A: lazy-densify; B: snapshot resource; C: GPU-side rebuild, "GPU is source of truth") is **independent of refactor location** — the refactor preserved the logic verbatim with no streaming awareness. Re-doing this on main is structurally identical to re-doing it on the old branch; the redesign choice is the design phase's call. |
| 6 | `world_change_node` invariant docblock (W2 "CPU mirror stays empty under streaming" — old `render/construction/mod.rs:1017-1036`) | **No invariant docblock on main.** `render/construction/extract.rs:80-200` (the `extract_world_changes` body that drains `pending_edits.batches`) makes zero mention of CPU-mirror emptiness under streaming. | `EXTEND` | Add the invariant docblock at `extract.rs:90` (atop the system fn) as part of the streaming reapply — preserves the design-canon discoverability the prior orchestrations relied on. |
| 7 | Editor `apply_edit_tool` (`Update` system: `screen_to_ray` → `ray_traversal` → cache `last_hover_hit` → brush dispatch) | `editor/mod.rs:106-217` — `apply_edit_tool` is structurally identical to the old branch's: cursor → `screen_to_ray` → `world_data.ray_traversal` → cache `last_hover_hit` → `paint/cube/sphere_brush`. Has NO `residency` parameter, NO `streaming_edit_mode` awareness, NO `pick_and_dispatch_brush` extracted helper. | `EXTEND` (residency plumbing) + **add `pick_and_dispatch_brush` pure helper** (the design-canon abstraction the old branch landed but main never saw) | Mechanical extension: thread `Option<Res<Residency>>` to `apply_edit_tool` + to the three brush helpers. The old branch's `pick_and_dispatch_brush` pure helper (the structural fix per §S7 of streaming-edit-mousepaint Phase A) should be extracted on this reapply since the synthetic-cursor injection problem (no precedent for it in the e2e harness, per the prior audit §7) is unchanged. |
| 8 | `WorldData::ray_traversal` (CPU ray pick) + the FOUR streaming-incompatible touch points (Cross-cutting §A of the prior audit) | `world/data.rs:324-508` — `ray_traversal` is the C# faithful port, with 4 streaming-hostile checks intact: pre-loop `size_v` AABB bounds at `:326-332`, AABB entry test at `:337-341`, per-step bounds check at `:374-384`, per-step `chunks_cpu.len()` check at `:397-399`. None of these have been widened post-refactor. | `EXTEND` | Same 4-point widening the prior audit recommended — but now lands on a clean surface (no `residency` param to keep working around). Decision A/B/C for the editor write-path (item 5) likely also dictates which read-path option lands here: option C ("GPU is source of truth") implies routing ray-pick through a GPU dispatch / snapshot resource; option A lazy-densify implies extending `ray_traversal` to consult sparse-CPU at the spatial address. |
| 9 | Editor brush helpers `cube_brush` / `sphere_brush` / `paint_brush` + the chunk inside/mixed split (`cube_chunk_classify` / `sphere_chunk_classify` via `SolidBrushShape` trait) | `editor/tools.rs:84-285` — `SolidBrushShape` trait, `apply_solid_brush` driver, `cube_brush` / `sphere_brush` / `paint_brush` exist with the chunk inside/mixed split intact (`02c` Decision 1+2+3+6+7). Take `&mut WorldData` only — no `residency` param. `brush_aabb` / `brush_chunk_aabb` clamp to world extent (would clip streaming brushes near window edges). | `EXTEND` (residency plumbing + `is_streaming` gate to skip world-extent clamp under streaming) | Mechanical — exact pattern the old branch landed. Five call sites to thread `Option<&Residency>` (`paint_brush`, `cube_brush`, `sphere_brush`, `apply_solid_brush`, two AABB helpers). |
| 10 | `extract_world_changes` ExtractSchedule system + `compute_change_groups` BFS-flat-indexing (S2 secondary suspect — flood-fill uses world-flat indexing under streaming) | `render/construction/extract.rs:91-200` (the system body) + `render/construction/change_handler.rs:54-58` (`group_index` flat indexing). Flood-fill walks neighbours via `group_index(next_pos, size_in_groups)` — exactly the S2 pattern. Under streaming this floods neighbours OUTSIDE the residency window; the GPU shader then page-faults them. | `EXTEND` | Same shape the prior audit's H2 named (residency-aware `group_index` OR window-clamped neighbour walk). LOW priority — secondary bug behind the WRITE-path primary; could land as part of Phase 3 OR be deferred to a follow-up. |
| 11 | CLI streaming options (the old branch's `crates/bevy_naadf/src/cli.rs`, ~600 LOC: `Gate` enum, `GridPreset::ProceduralStreaming { … }` variant, `--gate streaming-window` CLI parsing, `apply_gate_defaults` overlay) | **No `cli.rs` on main.** The CLI surface on main is INLINE in `bin/e2e_render.rs:134-348` (parse_gate_command if-ladder + per-gate `--flag` strings) + the `AppArgs` boolean field set in `app_args.rs:25-183`. | `ADAPT` (significant) | The old branch's `cli.rs` is structurally incompatible with main's inline if-ladder. Two paths: (a) port the old `cli.rs` AS-IS and refactor main's inline ladder to use it (larger blast radius; D6 reorganized this surface deliberately); (b) follow main's pattern by adding per-gate `--flag` strings + per-flag `AppArgs.streaming_*_mode` booleans + per-gate `pub fn run_streaming_*` entry points in `e2e/`. **(b) aligns with the D6 step 2/3/4 trajectory** (the `GateKind` enum is the future, the inline if-ladder is a transitional state) — recommended. |
| 12 | `GridPreset::ProceduralStreaming { noise_preset, seed, sea_level, terrain_amplitude }` variant + the streaming install path | `lib.rs:67-103` — `GridPreset` enum has only `Default`/`Vox { path }`/`Empty`/`WebSkybox`. `voxel/grid.rs:114-143`'s `setup_test_grid` matches on these four arms; no streaming arm. | `EXTEND` | One enum variant + one install function. Mechanical. Constants like `WORLD_SIZE_IN_CHUNKS = (256, 32, 256)` (`world_size.rs:36-37`) and `WORLD_SIZE_IN_SEGMENTS = (16, 2, 16)` (`world_size.rs:16`) are now an explicit SSoT — the streaming reapply MUST consume from `world_size` and not duplicate. |
| 13 | E2e gate scaffolding — old branch's `apply_streaming_window_defaults` / `apply_streaming_edit_defaults` overlay pattern + driver-branch `OasisApplyEdit` / `OasisWarmup` per-mode arms (8 nested `if streaming_edit_mode { … } else if streaming_mouse_pick_mode { … } else if streaming_multi_edit_mode { … }` blocks per phase) | `e2e/gate.rs:1-138` — **D6 step 2 landed the `Gate` trait + `GateKind` enum** that is meant to replace exactly this scaffolding. The trait method set (`kind()` / `frame_budget()` / `camera_pose()` / `apply_edit()` / `assert()` / `verdict_log()` / `capture_filenames()` / `log_tag()`) is the per-gate API the old branch's nine streaming gates each implement ad-hoc. Currently `#![allow(dead_code)]` — no gates have migrated yet. Plus `set_camera_pose` helper at `:134-137` already collapses DUP-6 (the 3-line transform + position-split write the old streaming gates' camera pins duplicate verbatim). | `EXTEND` — adopt the trait | **HIGHEST-LEVERAGE REUSE**. Each streaming e2e gate should implement `Gate` rather than copy-paste the old branch's scaffolding. The trait will be exercised for real for the first time by the streaming gates (existing gates haven't migrated yet either). This is the load-bearing structural reuse the refactor offers. |
| 14 | E2e camera-pose helpers (the old branch's `pin_streaming_*_camera` systems duplicating the 3-line `*transform = pose; *position_split = …; …` write) | `e2e/gate.rs:134-137` — `set_camera_pose(transform, position_split, pose)` helper exists; `e2e/mod.rs:249-281` shows the existing camera pins (oasis-edit-visual, small-edit-visual, small-edit-repro, vox-gpu-construction, vox-gpu-oracle, vox-web-parity, vox-horizon-parity) still inline the 3-line write but `set_camera_pose` is the documented landing pad. | `EXTEND` (use the helper) | New streaming gate camera pins should call `e2e::gate::set_camera_pose` rather than re-add the 3-line block. Cheap, structural. |
| 15 | `streaming_window` e2e gate (Phase 2 walk-across-segments coverage) | **No analogue on main.** Existing gates listed in `e2e/gate.rs::GateKind` (Standard, Resize, OasisEdit, VoxGpuConstruction, SmallEditVisual, SmallEditRepro, VoxGpuOracle, VoxWebParity) — none cover residency/admissions/sliding-window. | `NO-OVERLAP-BUILD-FRESH` | Add as a new `GateKind` variant + an `e2e/streaming_window.rs` module impling `Gate`. |
| 16 | `streaming_cold_start` / `streaming_edit` / `streaming_aadf_parity` / `streaming_framebuffer_diff` / `streaming_taa_shift_noise` / `streaming_mouse_pick` / `farlands_walkback` / `streaming_multi_edit` e2e gates (8 gates + 1 paused) | **No analogue on main.** Existing edit gates (`oasis-edit-visual`, `small-edit-visual`, `small-edit-repro`) cover NON-STREAMING brush + framebuffer-diff scaffolding only. | `NO-OVERLAP-BUILD-FRESH` (with reuse of `gate.rs::Gate` + `set_camera_pose` + framebuffer-diff helpers from `e2e/framebuffer.rs`) | Each gate as a new `e2e/<name>.rs` module impling `Gate`. The framebuffer-diff scaffolding (`oasis_edit_visual::region_mean_pixel_delta`) is reusable across; the streaming-specific halves (walkback / admissions / cold-start) are net-new. |
| 17 | `SSoT-6 hash_coefficients` (D5 — single hash coefficients struct for the chunk-calc / block-hash chain; streaming branch was hard-coding) | `aadf/block_hash.rs:396` (cited as the C# `BlockHashingHandler.cs:50-55` / `chunk_calc.wgsl:131-134` parity site) — confirmed `BlockHashingHandler` lives here; the hash_coefficients are bound at `render/construction/mod.rs:~313-353` via `@group(0) @binding(7)`. The full SSoT story per D5 is documented but I did not verify whether the streaming branch's hash use sites all consult it. | `EXTEND` (consume from SSoT) | The streaming reapply MUST consume `hash_coefficients` from the existing main binding rather than re-introduce hard-coded values. Likely 1-2 sites in `streaming::residency` or the noise dispatch path that need a one-line pointer change. |
| 18 | GPU noise dispatch + WGSL noise shaders (old `streaming/noise_dispatch.rs` + `assets/shaders/noise_*.wgsl` × 3 files) | **None.** Main shaders dir has zero `noise_*.wgsl` (verified by `find … -name 'noise_*'`); no `voxel_noise` crate on main (the workspace `Cargo.toml` lists `crates/bevy_naadf` only, and stale `voxel_noise` references in `.github/workflows/deploy-cloudflare.yml:56-76` and `.gitignore:8-9` are CI artifacts that should be cleaned up). D3's "retire `voxel_noise` CPU noise path" landed without a replacement on main. | `NO-OVERLAP-BUILD-FRESH` | The streaming branch's GPU noise dispatch + `noise_fastnoiselite.wgsl` + `noise_terrain.wgsl` + `noise_oracle_dispatch.wgsl` ARE the intended replacement per the brief. Land them verbatim from the old branch. Side benefit: clean up the stale `voxel_noise` CI references at the same time. |
| 19 | bevy-instamat integration | **No `bevy-instamat` crate on main** — `Cargo.toml` workspace members = `["crates/bevy_naadf"]`. The brief's "Main also has bevy-instamat" claim is WRONG. (There IS a sibling worktree at `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/instamat-bevy/` but it's not on streaming-v2's branch.) | `NO-OVERLAP-BUILD-FRESH` (likely DROP from scope) | The streaming brief out-of-scope item §5 said bevy-instamat is "already on main via independent integration; verify no streaming-specific changes needed". Verification result: not on main, so neither the streaming-v2 reapply NOR a no-op needs to happen. Defer instamat work to a separate orchestration. **Flag this as a brief correction.** |
| 20 | `voxel_noise` retirement (D3) | Retired in the main src tree (no `crates/voxel_noise`, no `voxel_noise::` references in `src/`). Only stale workflow + gitignore references remain. | `EXACT-REUSE` of the retirement | No work needed for streaming-v2 itself; the GPU noise dispatch (item 18) is the canonical replacement. Suggest a follow-up cleanup of the workflow/gitignore stragglers but it's NOT in streaming scope. |
| 21 | `world_size.rs` SSoT (D7 — `WORLD_SIZE_IN_SEGMENTS = (16, 2, 16)`, `WORLD_SIZE_IN_CHUNKS = (256, 32, 256)`, `WORLD_SIZE_IN_VOXELS = (4096, 512, 4096)` as `const`-derived values) | `world_size.rs:16-40` — full SSoT in one file, `const fn` derived, pinned against C# canonical numbers. | `EXACT-REUSE` | The streaming reapply MUST consume from `world_size` (not duplicate). The old branch streaming code likely has these constants in `streaming/residency.rs::SEGMENT_CHUNKS` etc. — wire those through to `world_size` rather than duplicate. |
| 22 | R26 CPU page-table (Kühnert/Crassin/Bar) | Mentioned in old `docs/orchestrate/farlands-precision/{26,27}-*` and the W2-design's "the streaming preset's R26 spatial-pointer math". No analogue on main. Brief's §5 marks as "assess in audit whether it's load-bearing for the streaming feature or an independent enhancement". | `BORDERLINE` (defer to follow-up if separable) | Assessment: the R26 spatial-pointer math IS load-bearing for the streaming `voxels_cpu` / `blocks_cpu` lazy-extend pattern (= the S5 memory time-bomb the prior audit named — `voxels_cpu` grows to ~437 MB on first mixed-chunk edit). Whether to "land the page-table" as an explicit data structure (vs the current `Vec<u32>` sparse extension) is a design choice; the FUNCTIONALITY is needed either way. Recommend deferring the explicit page-table data-structure to a follow-up, BUT ensure the S5 memory cost is acknowledged + budgeted in the redesign architecture phase. |

## Borderline calls

- **Row 22 (R26 CPU page-table)** — verdict marked `BORDERLINE`. What
  makes it borderline: the brief explicitly asks the audit to decide
  whether to defer. **Leans defer**: the streaming preset on the old
  branch ran without an explicit page-table — the lazy-extend pattern
  on `voxels_cpu` / `blocks_cpu` satisfied the same access pattern (at
  the cost of the S5 memory time-bomb the prior orchestration named).
  **What would flip it to "in scope"**: if the WRITE-path redesign
  (Phase 2 S1 decision) picks option C ("GPU is source of truth") with
  a GPU-side rebuild path, the CPU-side page-table becomes irrelevant
  entirely. If the redesign picks option A (lazy-densify CPU mirror on
  admission), the page-table becomes the structurally-correct data
  structure to densify INTO and the deferral becomes a footgun. Phase
  2 decision dictates this row.

- **Row 5 (`set_voxels_batch` mixed-chunk WRITE path)** — verdict
  `ADAPT + redesign`. What makes it borderline: depending on the S1
  A/B/C choice, this either stays as-is (option A — extends to lazy
  densify on GPU admission), grows a snapshot-resource caller (option
  B — read from snapshot before rebuild), or **changes semantics
  entirely** (option C — delta-only edit records, GPU does the
  rebuild). Option C is structurally cleanest per the prior
  investigation's "GPU is source of truth" framing but requires new
  WGSL infrastructure (a new entry point that reads GPU state, applies
  per-voxel deltas, writes back). The choice flips `EXTEND` ↔
  `ADAPT (large)` ↔ `redesign-and-replace`. **Phase 2 is gated on
  this.**

- **Row 11 (CLI streaming options)** — verdict `ADAPT (significant)`.
  What makes it borderline: choice between (a) port old `cli.rs`
  wholesale and refactor main's inline if-ladder to use it, and (b)
  add per-gate `--flag` strings + `AppArgs.streaming_*_mode` booleans
  matching main's existing inline pattern. (a) is bigger blast radius
  + structurally cleaner long-term + closer to D6 step 3/4
  trajectory. (b) is faithful to main's current shape + smaller PR.
  Tip toward (b) for streaming-v2 + open a follow-up to land
  `cli.rs` properly.

- **Row 13 (`Gate` trait adoption)** — verdict `EXTEND - adopt the
  trait`. What makes it borderline: the trait is currently dead-code
  (`#![allow(dead_code)]`); zero gates implement it. Going first means
  defining the trait's real shape against streaming gates' real
  needs. Risk: trait may need extension for streaming-specific config
  (e.g. residency setup, walkback driver). **Leans definitely adopt
  + extend the trait** as needed — refusing to use it means the old
  branch's per-mode driver-branch chaos lands on main verbatim. The
  trait was added for exactly this case.

- **Row 17 (`hash_coefficients` SSoT)** — verdict `EXTEND`. What makes
  it borderline: I did not exhaustively verify every old-branch
  streaming use of hash_coefficients — only verified the SSoT exists
  on main. If the old streaming code consults a hard-coded copy in a
  noise path (likely in `noise_dispatch.rs` or `noise_fastnoiselite.rs`),
  the reapply MUST re-route that consumer to the binding. Phase 1
  port-surface mapping should enumerate every hash_coefficients
  reference in the old streaming branch.

## Cross-cutting observations

### CC-1. Main is structurally welcoming to the streaming reapply.

The D-checkpoint refactor cleaned up the surface streaming hooks into:
- `aadf/edit.rs` decomposes the W2 edit-batch helpers cleanly
  (`build_chunk_edit_window_from_world`, `process_edit_batch`,
  `pack_chunk_pos` / `unpack_chunk_pos`) — adding a `residency`
  parameter to `build_chunk_edit_window_from_world` is a one-line
  signature extension that propagates through 4 call sites in
  `world/data.rs::set_voxels_batch`.
- `e2e/gate.rs::Gate` trait is the structural reuse opportunity.
- `world_size.rs` SSoT makes residency-window constants discoverable.
- `editor/tools.rs::SolidBrushShape` trait gives a clean injection
  point for the `residency` thread-through.
- `bin/e2e_render.rs::GateKind` carries the per-gate discriminator
  the driver decomposition needs.

The old branch's accumulated rot — six copies of `is_streaming`,
hand-rolled `apply_streaming_*_defaults` overlays, driver-branch
nested-if walls — does NOT need to land on main. Use the streaming-v2
reapply as the opportunity to enter that scaffolding cleanly the
first time.

### CC-2. The brief's "Main also has bevy-instamat" claim is wrong.

Verified by `Cargo.toml` (workspace members = `["crates/bevy_naadf"]`)
+ `find … -name 'Cargo.toml'` returning two files only. The
instamat-bevy sibling worktree exists but its content is not on
streaming-v2's branch. The instamat work should not block streaming-v2;
defer it explicitly.

### CC-3. The WRITE-path bug (Phase A S7) lives at NEW file:lines but is structurally identical.

The streaming-edit-mousepaint Phase A investigation localized the
`set_voxels_batch` rebuild-from-empty bug at OLD `world/data.rs:894-899`.
On main the equivalent code lives at NEW `world/data.rs:712-718`
(parallel) + `:735-740` (serial), calling
`crate::aadf::edit::build_chunk_edit_window_from_world` at
`aadf/edit.rs:389-442`. The function body is byte-identical to the
old branch's — the decomposition preserved the logic verbatim. The S1
A/B/C redesign decision is **independent of refactor location**.

### CC-4. The Gate trait is dormant — streaming gates can shape its real adoption.

D6 step 2's `Gate` trait carries the right method signatures
(`frame_budget`, `camera_pose`, `apply_edit`, `assert`, `verdict_log`,
`capture_filenames`, `log_tag`) for a per-gate self-contained unit
but is `#[allow(dead_code)]` until step 3/4 lands. Streaming gates
will be the FIRST consumers. This is unusual leverage — the trait
shape can be extended in Phase 3 to cover streaming-specific needs
(e.g. a `residency_setup(&self) -> Option<Residency>` method, a
`walkback_path(&self) -> Option<WalkbackDriver>` method) without
breaking existing callers. Use this opportunity.

### CC-5. The four-touchpoint `ray_traversal` widening from the prior audit is unblocked.

Prior orchestration's audit §A surfaced four streaming-incompatible
checks in `ray_traversal`. On the old branch, item 10 of the W2
impl-fix addressed touch-point 4 (chunk-index migration) but left 1-3
in place. On main, ALL FOUR are intact in their original C#-faithful
shape — no partial fix to work around. The streaming-v2 reapply can
land them coherently in one pass without the "extending an
incomplete fix" friction the prior dispatch faced.

### CC-6. The S2 secondary suspect (`compute_change_groups` flat indexing) is unchanged on main.

`render/construction/change_handler.rs:54-58` is the verbatim
flat-indexing `group_index` helper the prior orchestration's Phase A
flagged. Streaming-aware indexing OR window-aware neighbour-walk fix
lands cleanly on a clean surface.

## Side notes / observations / complaints

### S1. Audit-as-validation surfaced a brief inaccuracy.

The brief's row §5 ("bevy-instamat: already on main via independent
integration; verify no streaming-specific changes needed") is wrong —
the crate is not present. Reading agent briefs as load-bearing claims
verbatim is the failure mode here; the audit-as-validation step is
the structural defence. Worth flagging because the brief was written
against the wrong worktree (likely the sibling instamat-bevy worktree
or the user's mental model). Phase 1 port-surface mapping should
explicitly enumerate brief claims vs verified state.

### S2. The streaming-v2 worktree starts CLEAN — `git status` shows one unrelated dirty file.

`git status --short` reports `M crates/bevy_naadf/assets/test/oasis.cvox`
— a binary asset mutation, NOT streaming-related. The worktree is
otherwise pristine at `main @ 95c643e`. No half-applied streaming
state; fresh slate for the reapply.

### S3. D7's `world_size.rs` SSoT IS the right anchor for streaming window constants.

Old branch likely hard-codes `WORLD_SIZE_IN_CHUNKS = (256, 32, 256)`
and `SEGMENT_CHUNKS = 16` in multiple streaming files. On main,
`world_size.rs:16` defines `WORLD_SIZE_IN_SEGMENTS = (16, 2, 16)`,
`world_size.rs:22` defines `WORLD_GEN_SEGMENT_SIZE_IN_GROUPS = 4`, and
`world_size.rs:36-37` derives `WORLD_SIZE_IN_CHUNKS = (256, 32, 256)`.
**SEGMENT_CHUNKS = 16 chunks/segment IS derived** (1 group = 4 chunks
× WORLD_GEN_SEGMENT_SIZE_IN_GROUPS = 4 = 16 chunks/segment). The
streaming reapply should consume from `world_size` and avoid the SSoT
divergence pattern the prior orchestration's "SSoT vs agentic
constant divergence" memory entry warns about.

### S4. The smell-driven escape from the prior orchestration's audit §S7 is preventable here.

Prior audit's §S7 named foundation rot: "the W2 design's CPU mirror
stays empty invariant was implemented at the chunk-state-write layer
but NOT at the chunk-state-read layer; the invariant is asymmetric —
writes skip, reads don't." On main, neither layer has streaming
awareness yet — both READ and WRITE paths in `world/data.rs` are
naïve flat-chunk-index. The streaming reapply has the chance to land
BOTH sides coherently with the same `residency` discriminator + the
same `streaming_chunk_index` SSoT. Don't repeat the asymmetric fix.

### S5. `editor/mod.rs:106-126` no longer mentions F2 toggle.

The streaming-edit-mousepaint Phase A's "F2 toggle" comment is stale
— main's `apply_edit_tool` docblock says "Editing is **always on** in
`AppMode::Playing` — there is no F2 toggle." The streaming reapply
must NOT re-introduce the F2 toggle (it was a documented divergence
the design clean-up retired). Make sure the old-branch streaming code
doesn't carry stale F2 references in its conditional editor wiring.

### S6. The `Vec3::splat(0.1)` AABB padding still lives at `world/data.rs:331-332`.

The prior audit's §A.2 flagged `world_min = Vec3::splat(0.1)` /
`world_max = size_v - Vec3::splat(0.1)` as a streaming-hostile bound.
Confirmed unchanged on main. The C# `WorldData.cs:399` comment links
the magic 0.1 to the C# port — under streaming this needs to be the
window-relative bound, not the absolute world-extent bound.

### S7. The `chunk_idx >= self.chunks_cpu.len()` check at `world/data.rs:397, 528, 682` is the load-bearing read-side rot.

Three call sites guarantee `ray_traversal`, `get_voxel_type`, and
`set_voxels_batch` all early-return on streaming if `chunks_cpu` is
empty (= the streaming preset's CPU mirror invariant). The fix
options A/B/C apply symmetrically across all three. Don't fix one
and leave the other two; they share the same root cause.

### S8. The S5 memory time-bomb (prior Phase A §S5) is preventable on this reapply.

Prior orchestration named the streaming-edit's lazy-extend pattern as
growing `voxels_cpu`/`blocks_cpu` to ~437 MB on first mixed-chunk edit
at spatial offset ~109 M. Out of scope for this dispatch per the
brief's §5 R26 deferral, but worth flagging that "lazy extend the Vec
on first sparse-spatial write" is itself a smell — the redesign
phase should at minimum bound the maximum Vec growth or convert to a
sparse data structure (HashMap, page-table-with-fixed-budget) before
declaring victory. Document the deferral explicitly in Phase 2's
architecture deliverable.

### S9. The old branch's `cli.rs` exists; main's CLI is inline.

The CLI design choice — keep inline in `bin/e2e_render.rs` vs lift to
a `cli.rs` module — is a D6 trajectory question. Adding 9 new
streaming `--gate <name>` arms to `bin/e2e_render.rs::parse_gate_command`'s
if-ladder is mechanically easy but pushes that function past ~30
arms total. At some point the lift makes sense. **Leans defer the
lift to a separate orchestration** (the streaming reapply has plenty
of in-scope risk without also redesigning the CLI dispatch surface).

### S10. The `voxel_noise` CI artefacts in `.github/workflows/deploy-cloudflare.yml` are CONFUSING in the post-retirement state.

`.github/workflows/deploy-cloudflare.yml:11` says "NOTE:
voxel_noise is not yet wired into the renderer, so this job only..."
— but the crate is gone (`Cargo.toml` workspace = `["crates/bevy_naadf"]`).
The CI job at lines 56-76 still tries to build it. A future
re-clone-and-build would fail on these workflow lines. Out of scope
for streaming-v2 itself, but flagging loudly as latent rot. The
streaming GPU noise dispatch (item 18) will replace this surface
entirely — recommend cleaning the workflow + gitignore stragglers in
the streaming-v2 PR's "follow-up cleanups" section.

### S11. The brief's §3 S2 secondary-suspect framing is structurally correct but possibly over-attended.

Phase A's H2 (`compute_change_groups` BFS uses flat indexing) IS a
real streaming bug per the prior audit, but its impact is "AADF
skip-distance bugs at brush-edge chunks" — viewing artifacts only,
no voxel-content corruption. The user's reported manual-QA symptom
("edits malform chunks around them") is H1 (the WRITE-path
rebuild-from-empty). H2 is worth a follow-up but does NOT block the
streaming-v2 reapply's correctness. Don't conflate.

### S12. The vigilance preamble for CG work mattered AGAIN.

Per the dispatch brief's vigilance preamble + the user's memory
`feedback-vigilance-preamble-for-cg-work`: every file:line reference
in this audit was verified with `Read` or `Grep` against the
streaming-v2 worktree HEAD (`95c643e`). I caught:
- The brief's "Main also has bevy-instamat" claim (wrong — verified by
  `Cargo.toml`).
- The OLD `world/data.rs:894-899` Phase A finding maps to NEW
  `world/data.rs:712-718` parallel + `:735-740` serial + `aadf/edit.rs:389-442`
  rebuild helper.
- The `Gate` trait at `e2e/gate.rs:1-138` is `#[allow(dead_code)]`,
  not yet consumed by any gate — first-consumer leverage opportunity.
- `world_size.rs:16` confirms `WORLD_SIZE_IN_SEGMENTS = UVec3::new(16, 2, 16)`
  per the SSoT, with `WORLD_SIZE_IN_CHUNKS` derived.

If a subsequent agent finds a discrepancy with a line number here,
the most likely cause is a fresh commit between this audit and that
read; the audit's confidence on file:line citations is high.
