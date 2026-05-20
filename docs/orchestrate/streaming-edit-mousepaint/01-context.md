# 01 — Canonical context (streaming-edit-mousepaint)

**Every non-review agent reads this file first.** It is self-contained: no
"see the conversation", no "as discussed". All facts inlined.

## Goal (verbatim from the user-supplied handoff)

> "Handoff: realtime mouse-cursor editing broken on streaming preset.
> Manual QA against the post-W2-fix worktree (`feat/streaming-world` HEAD
> `f8a1e3f`): mouse-hover over voxels does not register (no highlight), and
> clicking to paint with the brush tool does no visible work — even though
> the new `streaming-edit` e2e gate PASSes (cube brush via
> `set_chunks_uniform_batch` lands at the correct R26 spatial address) and
> `farlands-walkback` 3× 10/10 SSIM PASS. Start at
> `crates/bevy_naadf/src/editor/{mod.rs,tools.rs}` and
> `crates/bevy_naadf/src/world/data.rs::ray_traversal` (migrated to spatial
> under impl-fix § 8 item 10 per
> `docs/orchestrate/streaming-edit-w2/05-impl-fix.md`) — either the mouse-pick
> `ray_traversal` is still divergent on streaming, or the editor's hover/click
> dispatch path isn't `streaming_edit_mode`-aware and is silently dropping
> events under the same residency/cursor checks that impl-fix § 8.1 § 8.5
> had to widen for the batch path."

Source: `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/docs/orchestrate/streaming-edit-mousepaint-handoff.md` (1 line of substance).

## Worktree

- **Path:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/` — all relative paths in this orchestration are rooted here unless stated otherwise.
- **Branch:** `feat/streaming-world` (24 commits ahead of `origin/feat/streaming-world`).
- **Current HEAD:** `f0b587e` (verified at audit time). **Handoff cites `f8a1e3f` — a five-commit drift.** Run `git log f8a1e3f..f0b587e --oneline` once on entry; the drift is e2e + wasm + bounds work per the env's recent-commits list — likely irrelevant to the editor surface, but verify explicitly before designing the fix.

## Reuse audit — summary

Full audit at `docs/orchestrate/streaming-edit-mousepaint/00-reuse-audit.md`. Load-bearing findings:

### The diagnosis is deeper than the handoff says

`WorldData::ray_traversal` (`crates/bevy_naadf/src/world/data.rs:445-656`) has **FOUR** streaming-incompatible touch-points; the W2 impl-fix item 10 only addressed one of them (chunk-index derivation):

1. **Pre-loop `size_v` bounds** at `:452,505-507` — treats `size_in_chunks * 16` as the world extent. Under streaming `size_in_chunks` describes the WINDOW, not the world. User clicking at the `farlands-walkback` 50-million-meter pose has world coords far outside this fake bounds → `aabb_contains_point:464` returns false → entire function returns `None` → `last_hover_hit = None` → no highlight, click no-ops.
2. **Pre-loop world-AABB entry distance** at `:457-467` — uses `world_min = Vec3::splat(0.1)`, `world_max = size_v - Vec3::splat(0.1)`. Same flaw as #1.
3. **Per-step bounds check** at `:502-510` — `cur_cell.x >= sx` where `sx = size_v.x as i32`. Same flaw; DDA terminates the moment it crosses the window edge thinking it crossed the world edge.
4. **Per-step `chunks_cpu.len()` check** at `:545` — **the load-bearing one for cursor-over-rendered-terrain.** Even when `streaming_chunk_index` returns a valid spatial chunk_idx, the subsequent `if chunk_idx >= self.chunks_cpu.len() { return None }` fires on every unedited chunk because the streaming CPU mirror is sparse (the comment at `set_voxels_batch:836-838` says "the streaming CPU mirror stays empty by intent"). The GPU buffer has data; the CPU mirror is empty; `ray_traversal` reads the empty CPU mirror.

`WorldData::get_voxel_type` (`crates/bevy_naadf/src/world/data.rs:663-730`) has the same shape as #4 — used by `paint_brush:197-202` for the "only replace non-empty" gate, so Paint on streaming is also broken even if the click registers.

### The dispatch surface is already wired correctly

`editor/mod.rs::apply_edit_tool:135-284` already plumbs `Option<Res<Residency>>` to `ray_traversal:184` and to all three brushes `:268-279` (W2 impl-fix item 13). `EditorState` is fine. The bug is **not** in the editor system — it is in `ray_traversal` returning `None` because of the four asymmetries above, after which the editor correctly treats `last_hover_hit = None` as "no hover" and silently no-ops every LMB click.

### The reference templates exist

- `editor/tools.rs::brush_chunk_aabb / brush_aabb:48-124` — already widened by W2 § 8.1. The pattern `let streaming = residency.is_some_and(|r| r.window.capacity() > 1)` is the canonical template `ray_traversal` should mirror for bounds widening.
- `world/data.rs::set_voxels_batch:786-996` — two widenings: per-voxel `>= sx_v` filter skipped under streaming (`:786-799`); per-chunk `chunk_idx >= self.chunks_cpu.len()` bypassed via `chunk_idx_flat = usize::MAX` under streaming (`:835-870`).
- `world/data.rs::set_chunks_uniform_batch:1237-1330` — same shape, second example.

### SSoT violation

The predicate `residency.is_some_and(|r| r.window.capacity() > 1)` is inlined **six times** across `world/data.rs` and `editor/tools.rs`. Refactor candidate: lift to `Residency::is_streaming(&self) -> bool` or a free `fn is_streaming(r: Option<&Residency>) -> bool` and replace the six call sites. **In-scope for this dispatch** — it's the cleanest possible sub-fix to roll into the larger patch.

### No e2e gate observes `apply_edit_tool` end-to-end

The existing `streaming-edit`, `oasis-edit-visual`, `small-edit-visual`, `small-edit-repro`, `edit-mode`, `runtime-edit-mode` gates all bypass the editor system and call `cube_brush` / `sphere_brush` / `paint_brush` directly with hard-coded world coords. **None drive cursor + LMB through `apply_edit_tool` → `ray_traversal` → brush.** The structural reason the W2 dispatch shipped with a broken cursor path. A new gate is in-scope for this dispatch (user-confirmed via Step 4 Q&A).

## User decisions from Step 4 Q&A

1. **Execution mode:** consolidated R→A→I freeform.
2. **Architectural direction:** deferred to architect (Phase 1 of the consolidated dispatch). Three viable directions named:
   - **(A) Densify CPU mirror on segment admission** — mirror GPU spatial-voxels back to CPU on bind. Pro: minimal editor change. Con: 2× memory per segment.
   - **(B) GPU readback / compute pick** — replace `ray_traversal`'s CPU descent with a compute-shader pick dispatch + 1-frame readback. Pro: source-of-truth, scales. Con: new GPU primitive, 1-frame latency on hover.
   - **(C) Hybrid** — e.g. snapshot voxels GPU→CPU as a read-only main-world resource on admission; or other intermediate strategy the architect surfaces during investigation.
   Architect picks after reading the actual residency / admission / GPU-pipeline code.
3. **E2e gate:** include in this orchestration. Split per the binding E2e-gate authoring discipline:
   - Phase 1 implements the gate ONLY (no fix code). Captures pre-fix screenshots.
   - User visually verifies captures.
   - Phase 2 implements the fix.

## Required reading (in order)

Every entry verified by Read or Grep before citation. If a line:number doesn't match what you find, the most likely cause is the `f8a1e3f → f0b587e` drift — confirm by running `git log f8a1e3f..f0b587e -- <the_file>` and adjust offsets.

### The audit itself (load-bearing)
- `docs/orchestrate/streaming-edit-mousepaint/00-reuse-audit.md` — read all of it. The Cross-cutting observations § A-D + Side notes are signal, not noise.

### W2 prior orchestration (load-bearing for fix direction)
- `docs/orchestrate/streaming-edit-w2/05-impl-fix.md` — read fully; this is the load-bearing prior context for the streaming widening template. § 8.1, § 8.5, § 8.10 are explicitly named by the handoff.
- `docs/orchestrate/streaming-edit-w2/README.md` — line ~70 explicitly listed this exact bug as a W2 follow-up ("Manual-QA mouse-hover/painting on streaming reported as broken — may or may not be fixed by the W2 `ray_traversal` migration (item 10 of design § 8); needs user manual re-verification on the live binary"). The manual-QA verification was that it is NOT fixed; the audit confirms why.
- `docs/orchestrate/streaming-edit-w2/02-design.md` and any other group files under that directory (enumerate what's actually there with `ls docs/orchestrate/streaming-edit-w2/`).

### Code (load-bearing for fix + gate)
- `crates/bevy_naadf/src/world/data.rs` — focus on `ray_traversal:445-656`, `get_voxel_type:663-730`, `set_voxels_batch:786-996` (template), `set_chunks_uniform_batch:1237-1330` (template), the `chunks_cpu/blocks_cpu/voxels_cpu` field declarations and the `set_voxels_batch:836-838` "streaming CPU mirror stays empty by intent" comment.
- `crates/bevy_naadf/src/editor/mod.rs` — `apply_edit_tool:135-284`, `EditorState:50-104`.
- `crates/bevy_naadf/src/editor/tools.rs` — `brush_aabb / brush_chunk_aabb:48-124` (template), `paint_brush / cube_brush / sphere_brush:176-337`.
- `crates/bevy_naadf/src/editor/ray.rs` — `screen_to_ray:30-40` (reuse as-is).
- `crates/bevy_naadf/src/editor/hud.rs` — `edit_hud_system` reads `last_hover_hit` for cursor-coord readout (line ~73).
- `crates/bevy_naadf/src/streaming/residency.rs` — `Residency:65+`, particularly the `window` field and the `is_streaming` discriminator.
- `crates/bevy_naadf/src/streaming/windowed_slot_map.rs` — `WindowedSlotMap`, particularly `is_in_window(world_seg)` for the page-fault detection.
- `crates/bevy_naadf/src/streaming/chunk_index.rs` — `streaming_chunk_index:51` SSoT for world-chunk-pos → spatial chunk index.

### E2e infrastructure (load-bearing for gate authoring)
- `crates/bevy_naadf/src/bin/e2e_render.rs:126-200` — gate dispatch ladder; new `--streaming-mouse-pick` (or similar) gate lands here.
- `crates/bevy_naadf/src/e2e/streaming_edit.rs:454-490` (`apply_streaming_edit_brush`) — surrounding capture/decode plumbing reusable; brush-trigger half NOT reusable.
- `crates/bevy_naadf/src/e2e/streaming_edit.rs:1275+` (`assert_streaming_edit`) — content-decode at R26 spatial address; reuse the assertion shape after the gate's hover/click assertion.
- `crates/bevy_naadf/src/e2e/oasis_edit_visual.rs:258-300` (`apply_erase_brush` + framebuffer pipeline) — canonical "framebuffer capture before + brush stroke + framebuffer capture after + pixel diff" pattern per project CLAUDE.md.
- `crates/bevy_naadf/src/e2e/small_edit_visual.rs` and `small_edit_repro.rs` — reference shape for single-edit framebuffer capture.

### Project rules (binding)
- `CLAUDE.md` — project root: verification discipline. **Never run `cargo run --bin bevy-naadf` as a "verification" step.** Deterministic gates only (`cargo build --workspace`, `cargo test --workspace --lib`, `cargo run --bin e2e_render -- <mode>`). The user does the live visual check.
- `/home/midori/.claude/CLAUDE.md` — global rules: e2e gates must fail fast (wrap in `timeout 120s`); web runs must capture logs; primitives → analytical invariants → e2e; multiple runs (≥3 on suspect side, ≥2 on reference side) to rule out non-determinism; vigilance preamble for CG work (verify every file:line ref); SSoT vs agentic constant divergence (refactor when N>1 hard-coded copies of a singular constant — exactly the `is_streaming` case here).

## Forbidden moves

1. **Do NOT skip the visual-verification hard gate after Phase 1.** Per the binding E2e-gate authoring discipline: a gate is not finishable until the user has confirmed the captures show the artefact. Threshold calibration + fix implementation come AFTER user-confirmed pre-fix captures, never before.
2. **Do NOT bundle gate-authoring with fix-implementation in one dispatch.** Phase 1 implements the gate ONLY. Phase 2 implements the fix ONLY. The hard gate between them is non-negotiable.
3. **Do NOT run `cargo run --bin bevy-naadf` as a verification step.** Per project CLAUDE.md, this is explicitly forbidden as an agent verification. The user does the live visual check on the binary.
4. **Do NOT fix the W2 GPU-dispatch overwrite bug** (§ 8.2 / § 8.4 / § 8.7 of `streaming-edit-w2/05-impl-fix.md`) inside this orchestration. That is a sequenced follow-up. This orchestration's success criterion is "mouse-click registers and dispatches the brush"; the subsequent GPU-side content-decode FAIL is the next orchestration's problem.
5. **Do NOT widen the bounds checks in `ray_traversal` without ALSO solving the sparse-CPU-mirror read problem (item 4 of the four asymmetries).** Bounds widening alone (items 1-3) only un-blocks the early-return at the world edge; the inner-loop `chunks_cpu.len()` check still fires on every unedited chunk. All four asymmetries must be addressed or the fix is incomplete.
6. **Do NOT speculate about line numbers.** Verify every `file:line` reference with Read or Grep before citing. The `f8a1e3f → f0b587e` drift may have shifted offsets.
7. **Do NOT commit fix code in Phase 1.** Phase 1's `## Implementation log` records ONLY gate-authoring commits. The fix code is Phase 2's deliverable.

## Decisions inherited from prior orchestrations (`streaming-edit-w2`)

- The streaming preset uses **sparse CPU mirrors** for `chunks_cpu / blocks_cpu / voxels_cpu`, indexed by **R26 spatial address**, NOT by flat world-chunk-pos. The non-streaming preset uses **dense flat-indexed CPU mirrors**. The same `Vec<u32>` fields carry both schemes — the addressing discipline depends on `residency.is_some_and(|r| r.window.capacity() > 1)`.
- `streaming_chunk_index_wc` is the **SSoT** for world-chunk-pos → spatial-chunk-idx; it is mirrored 1:1 in WGSL (`streaming_chunk_index_wc` in shader). Return type is `Option<u32>` with `EMPTY_SLOT_IDX = u32::MAX` for page faults.
- The brush write path (W2 impl-fix item 6) **lazily extends the sparse CPU mirror** on every brush write. This works for the write path because it has a known target spatial address. It does NOT work for the read path because the read needs to consult the CPU mirror BEFORE knowing whether an edit exists.
- `WindowedSlotMap::is_in_window(world_seg)` is the canonical page-fault detector for "is this segment resident". The current `ray_traversal` does not consult it.

## Out-of-scope flags (raised in the audit, do NOT chase here)

- **`WorldData::size_in_chunks` typestate violation** — carries "window-or-world depending on residency context"; audit side-note #4 names a clean refactor (split into `WindowSize` and `WorldExtent` newtypes). Out of scope for this orchestration.
- **CPU/GPU-mirror-as-source-of-truth dichotomy** — audit side-note #5. The whole editor was designed against "CPU mirror is the world's source of truth"; streaming flipped that contract for unedited chunks. Truly clean fix is a deep refactor. Out of scope; the architectural direction chosen for this orchestration is the pragmatic patch, not the deep refactor.

If the agent's investigation surfaces that the foundation is too rotten for a pragmatic patch (i.e. directions A/B/C all require contortions), raise it via the `## Side notes / observations / complaints` section of `02-debug.md` — the orchestrator decides whether to switch to `/refactor`. Equal footing: smell-driven escape is a first-class output.
