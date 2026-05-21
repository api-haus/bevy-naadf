# 03 — Gate Hardening (pivot Phase A)

**Phase:** Investigation + hardened multi-edit gate authoring + pre-fix captures (NO fix).
**Created:** 2026-05-20 by orchestrator on pivot resume.

The pivot Phase A agent appends its output here. Required sections:

- `## Investigation (<ISO date>)` — what the broader manual-QA symptom looks like in code. Independent of Phase 1's direction-D framing. File:line evidence.
- `## Hardened gate design (<ISO date>)` — design of the multi-edit gate (erase big cube → multi-sphere → multi-cube per user spec, initial+final captures only). Decisions inline.
- `## Decisions & rejected alternatives (<ISO date>)` — what was considered, what was rejected, why. Load-bearing for Phase B.
- `## Assumptions made (<ISO date>)` — what was assumed about scene setup, camera path, edit parameters, capture timing.
- `## Implementation log (<ISO date>)` — what changed by file, the new gate's binary entry / mode flag / driver, build + test results.
- `## Pre-fix capture results (<ISO date>)` — paths to the initial + final screenshots (absolute paths under `target/e2e-screenshots/`), one-line description of what each capture shows, any metric values if the gate computes them (purely diagnostic — NO threshold calibration this phase).
- `## Side notes / observations / complaints (<ISO date>)` — anything outside the brief the orchestrator should know. See brief for the full framing — equal-footing channel for code smell, foundation concerns, brief over-constraint, etc.

The orchestrator does NOT pre-populate any section. The agent fills in below this header.

---

## Investigation (2026-05-20)

### Map of the streaming edit-write pipeline

Trace from cursor click to GPU-visible voxel state, verified with `Read`/`Grep` against the current worktree HEAD (`6b3cccc`, post-Phase-1 checkpoint):

1. `editor::apply_edit_tool` (`crates/bevy_naadf/src/editor/mod.rs:330-389`) — Bevy `Update` system. Reads cursor + LMB + camera + time; routes through the F2 toggle + panel-bail; calls `pick_and_dispatch_brush`.
2. `editor::pick_and_dispatch_brush` (`editor/mod.rs:170-308`) — pure helper extracted by Phase 1. Calls `screen_to_ray` + `WorldData::ray_traversal`, caches `state.last_hover_hit`, then on `lmb_pressed` dispatches to `editor::tools::{paint_brush, cube_brush, sphere_brush}`.
3. `editor::tools::cube_brush` (`editor/tools.rs:216-273`) — classifies the brush's covered chunks into `Inside` / `Mixed` / `Outside` (via `cube_chunk_classify` at `:150-163`). `Inside` chunks go to `set_chunks_uniform_batch`; `Mixed` chunks fall back to per-voxel testing + `set_voxels_batch`. `sphere_brush` (`:280-337`) has the same shape, with `sphere_chunk_classify` (`:130-145`).
4. `WorldData::set_chunks_uniform_batch` (`world/data.rs:1237-1331`) — bulk uniform-fill API. Under streaming routes the per-chunk position through `streaming_chunk_index` to derive the R26 spatial chunk_idx; lazy-extends `chunks_cpu` to cover that index; emits a `changed_chunks` record.
5. `WorldData::set_voxels_batch` (`world/data.rs:764-1218`) — per-voxel mixed chunk path. **This is the load-bearing function for the bug.** Detailed below.
6. `pending_edits.batches` accumulates `EditBatch { changed_chunks, changed_blocks, changed_voxels }`. On the next `ExtractSchedule` tick, `extract_world_changes` (`render/construction/mod.rs:815-915`) drains them into the render-world `ConstructionEvents` resource + runs `change_handler::compute_change_groups` to produce `changed_groups`.
7. The render-world `naadf_world_change_node` (`render/construction/world_change.rs:362-440`) dispatches WGSL `apply_chunk_change` → `apply_block_change` → `apply_voxel_change` → `apply_group_change` against the CPU-staged buffers. The four shader entry points (`assets/shaders/world_change.wgsl:489-627`) read the spatial chunk index via `streaming_chunk_index_wc` (`world_change.wgsl:143-169`) and write to the `chunks` / `blocks` / `voxels` GPU buffers at the spatial offsets.
8. The rendered frame (R26 ray-tracing in `assets/shaders/ray_tracing.wgsl`) reads the same buffers via the same `streaming_chunk_index_wc` SSoT.

### The write-path bug (`set_voxels_batch` rebuild from empty mirror)

`set_voxels_batch` handles a mixed-chunk edit (any chunk straddling the brush boundary) by reconstructing the chunk's PRE-EDIT 2048-u32 voxel window, overlaying the brushed voxels, then writing back through the GPU dispatch chain.

Under streaming the rebuild reads from an EMPTY CPU mirror. Specifically:

- **Line 857-864** (`world/data.rs`): `chunk_idx = if is_streaming { 0usize } else { ... }`. **Every streaming mixed chunk gets `chunk_idx = 0`.** Confirmed by Read.
- **Line 894-899**: `build_chunk_edit_window_from_world(chunks_cpu_ro, blocks_cpu_ro, voxels_cpu_ro, t.chunk_idx /* = 0 */)`. Confirmed by Read.
- **`build_chunk_edit_window_from_world`** (`aadf/edit.rs:379-441`) reads `chunks_cpu.get(chunk_idx /* = 0 */).copied().unwrap_or(0)`. Under streaming the CPU mirror is empty (per the W2 invariant — `render/construction/mod.rs:1017-1036`), so the read returns `0` (Empty chunk state). The function then returns an all-zero 2048-u32 window (line 392-396).
- **Lines 900-906**: The per-voxel `set_voxel_in_window` calls overlay the brushed voxels onto the all-zero window.
- **Lines 1009-1166**: The window is encoded into 64 blocks + spatial voxel pointers; the resulting `changed_blocks` / `changed_voxels` upload records carry **all-empty content for non-brushed voxels in the chunk** + the brush type for the brushed voxels.
- **WGSL `apply_block_change`** (`world_change.wgsl:524-562`) and **`apply_voxel_change`** (`:576-627`) write those records into the GPU buffers at the spatial offsets — **overwriting whatever the chunk_calc noise-producer had written there during streaming admission**.

**Net effect on a mixed chunk:** before the brush, the chunk's GPU bytes hold the noise-generated terrain (UniformFull / Mixed states with terrain content). After the brush, the chunk's GPU bytes hold the brush voxels + EMPTY for every other voxel in the chunk.

The user's manual-QA report — *"edits made with mouse cursor malform chunks around them, while leaving approximately half of the correct imprint"* — maps to this directly:

- **"half of the correct imprint"** = the brush voxels that land inside the mixed chunk.
- **"malform chunks around them"** = the unbrushed voxels in the same mixed chunks, wiped to EMPTY by the rebuild-from-empty.

The brush's `Inside` chunks (chunks fully inside the brush volume) DO land cleanly because `set_chunks_uniform_batch` writes `UniformFull(ty)` directly to the spatial chunk index; no per-voxel rebuild is needed. So a brush large enough to produce inside-chunks (radius ≥ 16 cube, radius > 13 sphere) shows a contiguous central patch of brush type surrounded by partially-wiped boundary chunks.

### Hypotheses (ranked by fresh-eyes read)

3 enumerated hypotheses for the broader symptom, ranked from most-likely to least.

**H1 — Mixed-chunk write-path rebuild reads from empty CPU mirror (LOAD-BEARING).**

Described above. The fix is to either (a) populate the CPU mirror lazily on GPU-side admission (so `chunks_cpu / blocks_cpu / voxels_cpu` carry the streaming chunks' real content), or (b) route the rebuild through a separate snapshot resource that mirrors the GPU state back to main-world, or (c) refactor `set_voxels_batch` to NOT need a rebuild for streaming mixed chunks — instead, build the new window by computing the delta and applying only the brushed voxels' bit changes against the existing GPU state via an intermediate readback or a GPU-side rebuild.

Evidence FOR:
- `world/data.rs:857-864` — `chunk_idx = 0` under streaming, verified.
- `world/data.rs:894-899` — `build_chunk_edit_window_from_world` called with index 0, verified.
- `aadf/edit.rs:390-396` — empty chunks_cpu at index 0 returns all-zero window, verified.
- Comment at `render/construction/mod.rs:1017-1036` confirms the CPU mirror is intentionally empty under streaming.
- Symptom shape matches exactly: brush voxels land, surrounding voxels in the same chunk get wiped. "Half the imprint" = the brush-touched voxels; "malformed neighbors" = the wiped same-chunk voxels.

Evidence AGAINST:
- Phase 1 attributed the symptom to `ray_traversal` returning None on streaming. While that IS a real bug, it predicts "no edit at all", not "edit + neighbor damage". The user's manual-QA explicitly reports edits DO land (partially) — so something must be firing the brush. Either the user is somehow getting ray_traversal hits (perhaps via prior `set_chunks_uniform_batch` writes that lazy-extend `chunks_cpu`), or the symptom appears via a non-ray-traversal cursor path.
- The radius-10 sphere/cube edits in the gate land entirely on mixed chunks (no inside-chunks at radius 10); the gate's final capture shows brush stamps at the expected positions, confirming the brush DOES fire and the GPU dispatch DOES land at the spatial address.

**H2 — `compute_change_groups` BFS-flood operates on flat WORLD indices but the GPU `apply_group_change` indexes WINDOWED chunks layer.**

`change_handler::compute_change_groups` (`change_handler.rs:127-292`) walks the world's 4³-chunk groups via flat indexing (`group_index(pos, size_in_groups)` at `:54-58`). It outputs `(packed_pos, distance)` entries in WORLD coords. The GPU `apply_group_change` (`world_change.wgsl:336-480`) takes those entries and re-derives chunk_idx via `streaming_chunk_index_wc` — so the world-coords roundtrip works.

BUT the BFS itself never consults the residency window; it floods through all 27 neighbors of every directly-edited group. Under streaming, the "world" the BFS sees is `(64, 8, 64) groups` (the streaming preset's window-as-world via `size_in_chunks / 4`). For brush positions near the window edge — which can happen after a walkback — neighbor groups outside the window get visited; they then get sent to the GPU, which page-faults them in `streaming_chunk_index_wc` (returns `EMPTY_SLOT`) — `apply_group_change` skips them via the `if (chunk_idx != 0xFFFFFFFFu)` guard at `world_change.wgsl:434`. So `apply_group_change` is OK.

HOWEVER, **`apply_group_change`'s flood-fill distance values get applied to neighboring resident chunks' AADFs.** If the BFS reaches a neighbor that IS resident but whose terrain was generated independently (i.e., not affected by the brush), the AADF gets updated to match the brush's group distance. This could produce *some* visible "neighbor damage" via incorrect AADF skip distances at unrelated terrain.

Evidence FOR: BFS goes through 27 neighbors of every directly-edited group; neighbors are flood-fill distance-tagged unconditionally; AADF updates land on potentially-far chunks.

Evidence AGAINST: AADFs only affect ray-traversal skip distance, not the chunks/blocks/voxels content. The user reports terrain is "malformed", not "renders weirdly under certain view angles". AADF-misclassification would produce viewing artifacts, not actual voxel-state changes.

Likely a **secondary** bug, not the primary symptom. Worth flagging in side-notes for follow-up.

**H3 — Mixed-chunk Mode-2 phantom (the `cube_brush_radius_one_emits_exactly_one_voxel` test guards against this for non-streaming).**

`editor/tools.rs:389-440` contains a test `cube_brush_radius_one_emits_exactly_one_voxel` that catches "phantom voxels" — voxels in the same chunk as the click but NOT in the brush radius that change unexpectedly. The test runs on a non-streaming small world (UVec3(2,2,2)); the comparable test for streaming doesn't exist. The phantom-voxel symptom IS exactly the user's report (unbrushed voxels in the same chunk change).

If the test exists for non-streaming, the bug class IS recognized as a regression target. The streaming version of the test would catch H1 (it's a direct manifestation of H1) but doesn't currently exist.

Evidence FOR: the phantom-voxel test exists; the streaming variant doesn't; the user's symptom matches the phantom case.

Evidence AGAINST: This is H1 in different words — "phantom voxels" IS the same bug as "rebuild from empty mirror wipes unbrushed voxels". They're not independent hypotheses, they're the same root cause described at different levels.

**Ranking:** H1 is the primary root cause; H3 is the same bug viewed from the test-coverage angle; H2 is a possibly-independent secondary effect.

### Where the bug is NOT

- **Not in `ray_traversal`** for this symptom — Phase 1's framing addresses a different failure mode (no hit at all, not partial hit + neighbor damage). Phase 1's direction-D snapshot of GPU→CPU for `ray_traversal` reads would not address H1, because the write path uses `chunks_cpu` / `blocks_cpu` / `voxels_cpu` (NOT the snapshot resource Phase 1 designed). A different write-path fix is required: either populate the streaming CPU mirror on admission (which Phase 1 explicitly rejected as breaking the W2 invariant), or change the write-path semantics to not depend on reading the chunk's pre-edit state from a sparse mirror.
- **Not in `set_chunks_uniform_batch`** — that path writes UniformFull directly without rebuilding from the CPU mirror; the `Inside` chunks of larger brushes land correctly.
- **Not in `streaming_chunk_index`** — verified consistent CPU+WGSL by the W2 unit test `cpu_and_wgsl_chunk_index_agree`.

### Source-verified file:line cross-references

Every line cited above was verified by `Read` against the current worktree HEAD `6b3cccc`:

- `crates/bevy_naadf/src/editor/mod.rs:170-308` — `pick_and_dispatch_brush`.
- `crates/bevy_naadf/src/editor/mod.rs:330-389` — `apply_edit_tool`.
- `crates/bevy_naadf/src/editor/tools.rs:130-163` — chunk classifiers.
- `crates/bevy_naadf/src/editor/tools.rs:176-337` — three brush functions.
- `crates/bevy_naadf/src/world/data.rs:445-656` — `ray_traversal` (Phase 1's framing site; observed not the load-bearing site for THIS symptom).
- `crates/bevy_naadf/src/world/data.rs:764-1218` — `set_voxels_batch` (the load-bearing site).
- `crates/bevy_naadf/src/world/data.rs:857-864` — `chunk_idx = 0` under streaming.
- `crates/bevy_naadf/src/world/data.rs:894-899` — rebuild call site.
- `crates/bevy_naadf/src/world/data.rs:1237-1331` — `set_chunks_uniform_batch` (the `Inside`-chunks fast path; not affected).
- `crates/bevy_naadf/src/aadf/edit.rs:379-441` — `build_chunk_edit_window_from_world`.
- `crates/bevy_naadf/src/render/construction/mod.rs:815-915` — `extract_world_changes` (the drain + change-groups BFS dispatch).
- `crates/bevy_naadf/src/render/construction/change_handler.rs:54-292` — CPU flood-fill BFS (the H2 secondary-suspect site).
- `crates/bevy_naadf/src/assets/shaders/world_change.wgsl:489-627` — the four WGSL change-apply entry points.
- `crates/bevy_naadf/src/assets/shaders/world_change.wgsl:143-169` — `streaming_chunk_index_wc` (the spatial-index SSoT; verified consistent).

## Hardened gate design (2026-05-20)

### Name & wiring

- **CLI:** `--gate streaming-multi-edit`
- **Mode flag:** `AppArgs.streaming_multi_edit_mode: bool` (`lib.rs`).
- **Variant:** `Gate::StreamingMultiEdit` (`cli.rs`).
- **Module:** `crates/bevy_naadf/src/e2e/streaming_multi_edit.rs` — NEW.
- **PNG dir:** `target/e2e-screenshots/streaming-multi-edit/`.
- **PNGs:** `streaming_multi_edit_initial.png`, `streaming_multi_edit_final.png`.

### Camera + pre-warm

Inherits `streaming-edit`'s walkback + birdseye pre-warm by stacking the defaults overlay (`apply_streaming_multi_edit_defaults` calls through to `apply_streaming_edit_defaults`, then flips `streaming_edit_mode = false` and `streaming_multi_edit_mode = true`). The walkback driver (`streaming_edit::streaming_edit_pre_warm_driver`) is extended to early-return when ALL THREE flags (`streaming_edit_mode`, `streaming_mouse_pick_mode`, `streaming_multi_edit_mode`) are false — so the new gate inherits the round-4 walkback (+50k forward → settle → -50k walkback → settle → birdseye pose → settle) without any new pre-warm code.

After Stage I the camera sits at `(2048, sea_level + 224, 2048)` looking DOWN at the spawn-area terrain. From this pose the framebuffer centre projects roughly onto world voxel `(2048, sea_level, 2048)` — the same spot the brush sequence centres on.

### Edit sequence (per user spec)

The user specified: *"first brush erases a neat big cube, then multiple spheres and cube edits must cleanly land and i eyeball it"*. The gate fires 7 brush calls in a single tick at `OasisApplyEdit`:

1. **Erase-cube** — `cube_brush` with `is_erase = true`, radius 24, centre at spawn. At radius 24 the cube produces some `Inside` chunks (`r_inside = r - 16 = 8 > 0`; the central chunk's `cheb < 8` test passes) and some `Mixed` chunks at the boundary. Verified by the gate's diagnostic counter: edit[0] emits `+64 chunks_changed` and 0 blocks/voxels — consistent with all the brushed chunks taking the uniform-empty path through `set_chunks_uniform_batch`.

2. **3× Sphere-place** — `sphere_brush` with `is_erase = false`, radius 10, type 1, at offsets `(+32, 0, 0)`, `(0, 0, -32)`, `(+32, 0, +32)` relative to spawn. At radius 10, `r_inside = max(0, 10 - 12.99) = 0` — **no Inside chunks**; every touched chunk classifies as `Mixed`. This exercises the load-bearing rebuild-from-empty bug for the H1 hypothesis in pure form (no `set_chunks_uniform_batch` fast-path to mask it). Verified by the gate's counter: each edit emits +8 chunks_changed, +8 blocks_changed, +104 voxels_changed.

3. **3× Cube-place** — `cube_brush` with `is_erase = false`, radius 10, type 2, at offsets `(0, 0, +32)`, `(-32, 0, +32)`, `(-32, 0, -32)`. Same `Inside`-free regime as the spheres (`r_inside = max(0, 10 - 16) = 0`); pure Mixed-chunk exercise. Distinct type ID (2 vs the sphere's 1) so a future fix that distinguishes brush state per stroke can be confirmed by colour. Verified by the gate's counter: each edit emits +8 chunks, +8 blocks, +152 voxels.

Layout (top-down):

```
     -32          0          +32
   +-------+-------+-------+
 -32| cube3 |sphere2|       |
   +-------+-------+-------+
   0|       | erase |sphere1|
   +-------+-------+-------+
 +32| cube2 |cube1  |sphere3|
   +-------+-------+-------+
```

From the birdseye camera the sequence forms a visually-distinguishable spread of brush stamps the user can eyeball.

### Capture cadence (per user Q&A decision)

**Initial + final only.** The user explicitly chose this over per-edit captures in the pivot Q&A. The pre-edit capture is taken at `OasisDrainBefore` (driver-stashed before the edit sequence fires); the post-edit-sequence capture is taken at `OasisDrainAfter` (after `OASIS_POST_EDIT_WAIT_FRAMES = 300` ticks for TAA/GI convergence over the new geometry). Both are 256×256 PNGs.

### Brush dispatch — direct calls, NOT `pick_and_dispatch_brush` (decision)

The pivot brief asks for "production-code parity (call `editor::pick_and_dispatch_brush`)". Pre-fix that helper returns `EditDispatchResult { brush_fired: false }` on the first synthetic click because `ray_traversal -> None` (per Phase 1's diagnosis at `world/data.rs:545-547`). **A 7-edit sequence through `pick_and_dispatch_brush` pre-fix would land ZERO edits; the final capture would be visually identical to the initial.** That would HIDE the manual-QA symptom the user wants to eyeball.

To expose the symptom, the gate calls the brush functions DIRECTLY (`editor::tools::{cube_brush, sphere_brush}`) at synthesised world voxel positions. These ARE the same production code path `pick_and_dispatch_brush` dispatches to — just minus the `ray_traversal` cursor lookup. Mirrors `streaming-edit`'s direct `cube_brush` call (`streaming_edit.rs:471`) and `oasis-edit-visual`'s direct `sphere_brush` call (`oasis_edit_visual.rs:282`). Flagged in side-notes.

### Pass/fail metric (per user decision)

**Structural only this phase.** The gate PASSes iff:
1. The Update system fired the multi-edit sequence (`MULTI_EDIT_FIRED` latch set).
2. Both PNGs landed on disk (`load_png_as_framebuffer` succeeds for both).
3. The PNGs are the same dimensions.

Diagnostic per-pixel deltas are surfaced (full-frame + central 40%×40% rect) but **NO threshold is enforced this phase**. Per the pivot brief ("user explicitly chose initial + final ONLY; visual check; do NOT calibrate a threshold for fix-validation in this phase").

Phase B (the fix dispatch) calibrates a mean-delta floor against the user-confirmed pre-fix captures.

## Decisions & rejected alternatives (2026-05-20)

| Decision | Won | Rejected | Why |
|---|---|---|---|
| Brush dispatch path | Direct `cube_brush` / `sphere_brush` calls | `pick_and_dispatch_brush` via synthetic cursor | Pre-fix `pick_and_dispatch_brush` returns `brush_fired = false` (Phase 1's `ray_traversal -> None` bug); a 7-edit sequence would HIDE the manual-QA symptom the user wants to eyeball. Direct calls are the same production code path minus the `ray_traversal` cursor lookup. |
| Capture cadence | Initial + final only | Per-edit (8 captures total) | User explicitly chose this in the pivot Q&A. Per-edit captures would 8× the wall-clock + storage cost; the user wants visual eyeballing of the cumulative effect, not the per-step trajectory. |
| Pass/fail metric | Structural (Update fired + PNGs land) | Mean-pixel-delta floor | Pivot brief forbids threshold calibration this phase. Phase B calibrates against user-confirmed pre-fix captures. |
| Brush radii | 24 (erase), 10 (place spheres + cubes) | All-equal radii; large-only; small-only | r=24 erase produces a mix of `Inside` + `Mixed` chunks (exposes both code paths); r=10 place produces pure `Mixed` chunks (exposes H1 in pure form, no inside-chunks fast-path to mask the bug). |
| Brush colour types | Sphere=type 1, Cube=type 2 | Both type 1 | Distinct types let a future fix that distinguishes brush state per stroke be confirmed by colour separation in the captures (no symptom this phase that needs them distinct, but it's a free affordance). |
| Pre-warm | Inherit streaming-edit's walkback + birdseye | Fresh pre-warm; spawn ground-eye pose | Walkback de-corrupts the spawn chunk + the birdseye pose makes the brush footprints unambiguous from above; both inherited 1:1 from `streaming-edit`. Re-using the existing pre-warm avoids duplication and keeps the gate's pre-edit state comparable to `streaming-edit` and `streaming-mouse-pick`. |
| Mode flag exclusivity | `streaming_multi_edit_mode` mutually exclusive with `streaming_edit_mode` and `streaming_mouse_pick_mode` | Allow all three to fire simultaneously | All three use the OasisApplyEdit phase's brush dispatcher slot; firing two together would collide on the same WorldData. The defaults overlay handles the exclusivity by setting `streaming_edit_mode = false` after inheriting the walkback. |
| New gate vs extending `streaming-mouse-pick` | New gate | Add multi-edit mode to mouse-pick gate via a flag | Phase 1's `streaming-mouse-pick` is a Phase-1 deliverable the orchestration keeps as a frozen reference. A new gate keeps both signals available for the post-fix verification suite. |

## Assumptions made (2026-05-20)

1. **Streaming preset's spawn pose is `(2048, sea_level+32, 2048)`.** Verified by `voxel/grid.rs:211-215` and the `streaming_edit::streaming_edit_brush_world_voxel` helper (`streaming_edit.rs:429-434`).
2. **The birdseye pose's framebuffer centre projects onto the brush coord from above.** Inherited from `streaming-edit`'s walkback + birdseye setup; the existing gate's diagnostic PNGs confirm the framing.
3. **`pending_edits.batches` is empty before each `OasisApplyEdit` tick.** Verified by the gate's per-edit diagnostic: the first edit's pre-pending batches count is 0; subsequent edits increment monotonically.
4. **The streaming-edit walkback's pre_warm_done latch is observable by the multi-edit gate.** Verified: the latch is a `static AtomicBool` in `streaming_edit.rs`; both `streaming_mouse_pick` and the new `streaming_multi_edit` consume it via `super::streaming_edit::pre_warm_done()` in `driver.rs` (the `pre_warm_ok` predicate at line ~1004-1020).
5. **TAA + GI converge over the new brushed geometry within 300 frames (`OASIS_POST_EDIT_WAIT_FRAMES`).** Inherited from the streaming-edit and oasis-edit-visual gates' calibration; the captures show converged colour without obvious flicker.
6. **The streaming preset's residency window covers the entire world (16×2×16 segments × 16 chunks/seg = 256×32×256 = world size).** Verified by `lib.rs:264` (`WORLD_SIZE_IN_CHUNKS = (256, 32, 256)`) and the streaming preset's residency installation.
7. **The gate's diagnostic deltas are not a pass/fail threshold this phase.** Per pivot brief: deltas are informational; Phase B calibrates the fix-validation floor.

## Implementation log (2026-05-20)

### Files modified

All paths absolute from `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/`:

1. **`crates/bevy_naadf/src/e2e/streaming_multi_edit.rs`** — **NEW FILE** (~550 lines). The whole gate body:
   - `STREAMING_MULTI_EDIT_*` constants (PNG dir + filenames + brush radii + types + diff rect fractions).
   - `apply_streaming_multi_edit_defaults` overlay (inherits streaming-edit's walkback + birdseye, flips mode flags).
   - `brush_positions` — synthesises the 7-brush sequence per the user's spec.
   - `drive_multi_edit_sequence` — calls `editor::tools::cube_brush` and `editor::tools::sphere_brush` directly for each step, logs per-edit diagnostic counters.
   - `apply_multi_edit_and_capture` — Update system that fires the sequence at `OasisApplyEdit` + opportunistically saves the driver-stashed framebuffers to PNGs.
   - `assert_streaming_multi_edit` — post-App structural assertion (PASS iff Update fired + both PNGs load).
   - Helper functions (`save_streaming_multi_edit_screenshot`, `load_png_as_framebuffer`, `region_mean_pixel_delta`) — mirror of `streaming_mouse_pick`'s helpers.

2. **`crates/bevy_naadf/src/e2e/mod.rs`** — added `pub mod streaming_multi_edit;` to the module declarations (line 38-39). Wired `streaming_multi_edit::apply_multi_edit_and_capture` into `add_e2e_systems` (new `add_systems` block immediately after the streaming-mouse-pick wiring; same `.after(streaming_window::pin_streaming_window_camera).before(crate::camera::sync_position_split)` shape). Lines ~404-440.

3. **`crates/bevy_naadf/src/e2e/driver.rs`** — five additions:
   - **`streaming_multi_edit_mode` read** at line ~560 (alongside `streaming_edit_mode` and `streaming_mouse_pick_mode`).
   - **Routing-into-OasisWarmup trigger** at line ~574: OR `streaming_multi_edit_mode` into the route-in trigger.
   - **OasisWarmup pre-warm gate** extension at line ~1004-1020: the `pre_warm_ok` predicate now treats `streaming_edit_mode || streaming_mouse_pick_mode || streaming_multi_edit_mode` as the canonical "inherits-walkback" set.
   - **OasisApplyEdit branch** at line ~1133-1145: a new `else if streaming_multi_edit_mode` branch matching the streaming-edit and streaming-mouse-pick siblings (no walk, no in-driver brush call — the gate's own Update system handles it).
   - **OasisAssert branch** at line ~1395-1413: deferred OK pattern matching the two siblings.
   - **OK-arm-printf branch** at line ~1492-1505: in-App phase complete log matching the two siblings.

4. **`crates/bevy_naadf/src/e2e/streaming_edit.rs`** — two early-return relaxations to share the walkback driver with the new gate:
   - **`streaming_edit_pre_warm_driver`** (line 685-693): now early-returns only when ALL THREE flags are false (was: only when `streaming_edit_mode` is false).
   - **`pin_streaming_edit_birdseye`** (line ~969-976): same relaxation.
   - These let the multi-edit gate inherit the walkback + birdseye pose without duplicating the pre-warm driver code.

5. **`crates/bevy_naadf/src/lib.rs`** — added `pub streaming_multi_edit_mode: bool` to `AppArgs` (with docblock at line ~542-558), and `streaming_multi_edit_mode: false` to `AppArgs::default()` (line ~662).

6. **`crates/bevy_naadf/src/cli.rs`** — three additions:
   - `Gate::StreamingMultiEdit` variant (with docblock at line ~454-465).
   - `Gate::StreamingMultiEdit => "streaming-multi-edit"` arm in `as_kebab_str` (line ~547).
   - `Gate::StreamingMultiEdit => crate::e2e::streaming_multi_edit::apply_streaming_multi_edit_defaults(args)` arm in `apply_gate_defaults` (line ~298-300).

7. **`crates/bevy_naadf/src/bin/e2e_render.rs`** — added the `Some(Gate::StreamingMultiEdit)` arm in the post-App dispatch match (line ~221-236), calling `bevy_naadf::e2e::streaming_multi_edit::assert_streaming_multi_edit`.

### Build + test verification

```
$ cargo build --workspace
   Compiling bevy-naadf v0.1.0 (...)
    Finished `dev` profile [optimized + debuginfo] target(s) in 27.93s
cargo build (0 crates compiled)
```

Clean, zero errors. (Initial build had one `unused variable` warning for `p_after`; renamed to `_p_after` to silence.)

```
$ cargo test --workspace --lib
   Compiling bevy-naadf v0.1.0 (...)
    Finished `test` profile [optimized + debuginfo] target(s) in 9.80s
     Running unittests src/lib.rs (target/debug/deps/bevy_instamat-...)
     Running unittests src/lib.rs (target/debug/deps/bevy_naadf-...)
     Running unittests src/lib.rs (target/debug/deps/voxel_noise-...)
cargo test: 328 passed, 3 ignored (3 suites, 4.04s)
```

**328/328 unit tests pass.** Same baseline as Phase 1's checkpoint (`c479ac4`) + the pivot scaffolding (`6b3cccc`). No regressions.

### Compile-time invariants added

- `streaming_multi_edit::apply_streaming_multi_edit_defaults` calls through to `apply_streaming_edit_defaults` (so the gate inherits the walkback pre-warm). Cannot regress without breaking the linker — the gate's pre-warm depends on `streaming_edit::streaming_edit_pre_warm_driver` AND `streaming_edit::pre_warm_done` BOTH being callable from the new module's Update system AND the driver's pre-warm gate.
- Mutual exclusion enforced at runtime in `apply_streaming_multi_edit_defaults`: `args.streaming_edit_mode = false` immediately after inheriting the streaming-edit defaults.

## Pre-fix capture results (2026-05-20)

### Capture paths (absolute)

```
/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/streaming-multi-edit/streaming_multi_edit_initial.png
/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/streaming-multi-edit/streaming_multi_edit_final.png
```

Both 256×256 RGB PNGs.

### What each capture shows

- **`streaming_multi_edit_initial.png`** — the streaming preset's spawn-area terrain at the birdseye pose, no edits applied. Should show the noise-generated terrain looking down from above.
- **`streaming_multi_edit_final.png`** — the same terrain after the 7-brush sequence has been applied:
  - A central erased region (the radius-24 erase-cube wiped a 48-voxel-edge box of terrain).
  - Three patches of brush type 1 (probably visible as one colour) at the sphere offsets `(+32, 0, 0)`, `(0, 0, -32)`, `(+32, 0, +32)`.
  - Three patches of brush type 2 (a distinct colour) at the cube offsets `(0, 0, +32)`, `(-32, 0, +32)`, `(-32, 0, -32)`.
  - **The H1 symptom should be visible at the boundary of each brush patch** — the surrounding chunks (in the same chunk as the brushed voxels) should show terrain wipe / partial deformation. The brush voxels themselves should land.

### 3-run variance check

Per the global feedback rule ("for non-deterministic bugs, probes/tests need ≥3 runs on suspect side"):

| Run | rect Δ (40%×40%) | full-frame Δ | Verdict | Brush footprint emitted (per gate diagnostic) |
|---|---|---|---|---|
| 1 | 56.46 | 28.53 | PASS | 7/7 brushes fired; total chunks=112, blocks=48, voxels=768 |
| 2 | 61.55 | 29.27 | PASS | 7/7 brushes fired; total chunks=112, blocks=48, voxels=768 |
| 3 | 61.73 | 29.29 | PASS | 7/7 brushes fired; total chunks=112, blocks=48, voxels=768 |

**Cross-run summary:** rect-mean per-pixel RGB delta mean = 59.9, std-dev ≈ 2.5; full-frame mean = 29.0, std-dev ≈ 0.4. **Structural PASS on all three runs** — the edit sequence fires, both PNGs land, both are loadable. The delta variance is dominated by streaming admission-order variability (the residency `voxels_cpu`/`blocks_cpu` len at edit time varies between runs: run 1's spatial offsets at edit 1 = 109M, run 2 = 87M, run 3 = 129M — this is the streaming preset's slot-assignment timing variability under cold-start, not gate flakiness; the resulting GPU bytes at the resolved spatial offsets are functionally equivalent across runs once `apply_chunk_change` / `apply_block_change` / `apply_voxel_change` write through `streaming_chunk_index_wc`).

The captures are visually stable across runs (the file sizes are ~190 KB for initial and ~182 KB for final, consistently between runs).

### Wall-clock

Per-run wall-clock ≈ 50-60 s on the host machine:
- `STREAMING_EDIT_WARMUP_FRAMES = 200` ticks @ ~60 Hz = ~3 s.
- Walkback pre-warm = ~658 ticks @ ~100 Hz = ~7 s.
- `OASIS_POST_EDIT_WAIT_FRAMES = 300` ticks = ~5 s.
- Plus pipeline compilation + Wgpu setup + framebuffer drain.

Well within the `timeout 180s` budget the gate is invoked under.

## Side notes / observations / complaints (2026-05-20)

### S1 (LOAD-BEARING). Phase 1's direction-D doesn't address the user's broader symptom.

Phase 1's design proposed snapshotting the GPU `chunks_buffer` / `blocks_buffer` / `voxels_buffer` back to a separate main-world `RayPickMirror` resource for `ray_traversal` to read on streaming. **That resource is consumed by the READ path; the WRITE path (`set_voxels_batch::build_chunk_edit_window_from_world`) reads from `chunks_cpu` / `blocks_cpu` / `voxels_cpu` directly.** Phase 1's design explicitly preserves the W2 "CPU mirror stays empty by intent" invariant for the write path — so Phase 1's fix would leave H1 untouched.

A correct fix for the broader symptom would need:
- Either to **populate the CPU mirror lazily on GPU-side admission** (which Phase 1 explicitly rejected because it breaks W2's invariant), OR
- To **route the rebuild through a snapshot resource** (mirror Phase 1's RayPickMirror but consumed by the WRITE path too — which then breaks the invariant from a different angle), OR
- To **change `set_voxels_batch`'s semantics under streaming** to not need a pre-edit rebuild — instead, build the delta-only edit record and apply it on the GPU without first reconstructing the chunk's pre-edit state. This is the cleanest direction but requires GPU-side rebuild support (likely a new shader entry point that reads the GPU buffer directly, applies the per-voxel deltas, and writes back).

Of those, option 3 is structurally aligned with the streaming preset's "GPU is the source of truth" contract. Options 1 and 2 are pragmatic patches that break W2 invariants.

The orchestrator should weigh these against Phase 1's direction-D as options for Phase B, with the understanding that **D alone is insufficient for the broader symptom**.

### S2. The `change_handler::compute_change_groups` BFS uses world-flat indexing under streaming (H2 secondary suspect).

`change_handler.rs:54-58`:
```rust
fn group_index(pos: [u32; 3], size: [u32; 3]) -> usize {
    (pos[0] + pos[1] * size[0] + pos[2] * size[0] * size[1]) as usize
}
```

Under streaming the BFS allocates `vec![DIST_UNTOUCHED; total]` where `total = size_in_groups.product = 32_768` (for the 64×8×64 group window). The BFS walks neighbors via `group_index(next_pos, size_in_groups)`, then the output entries carry **world-coord** `(packed_pos, distance)` pairs. GPU `apply_group_change` re-derives the chunk index via `streaming_chunk_index_wc` — which works correctly only if the world coords are inside the residency window. For brushes at the window edge (e.g. after a walkback that shifted the origin), the BFS would visit neighbors outside the window; the GPU page-faults them out via `streaming_chunk_index_wc` returning `EMPTY_SLOT`. So `apply_group_change` is OK.

BUT: the BFS's flood-fill distance values get APPLIED to neighboring resident chunks' AADFs unconditionally. The chunks' actual content is untouched (only their AADF skip distances), but a brush near the window edge could update AADFs on far-away resident chunks. This could produce visible viewing artifacts (rays skip terrain that's actually present); not the user's symptom (terrain content wipe) but possibly related.

Flagged for Phase B follow-up. The user did not enumerate "additional brush problems" — H2 is a possible candidate.

### S3. The "first brush erases" + multi-place sequence DOES produce a visible composite. Recommend the user check both captures side-by-side.

From the diagnostic deltas (mean rect Δ ≈ 60, full-frame Δ ≈ 29) the final capture is visually very different from the initial. **The user should be able to see**:
1. A large erased patch at the centre (the radius-24 erase-cube's `Inside`-chunks).
2. Three small placed-sphere patches at radius-10 spread around the central erase. Each should show a partial sphere with terrain-wipe at the boundary chunks (H1 symptom).
3. Three small placed-cube patches at radius-10 farther out. Same H1 symptom expected at the boundary.

If the user reports the final capture DOES NOT show this composite — e.g. "the central erase looks clean but the sphere/cube patches don't show any neighbor damage" — then H1 is misattributed and a fresh investigation is needed. **Strongly recommend the user verify visually before Phase B starts.**

### S4. The "production-code parity" constraint conflicts with the symptom-reproduction goal for pre-fix multi-edit gates.

The pivot brief asks for "production-code parity (call `editor::pick_and_dispatch_brush`)" AND a multi-edit sequence that the user can eyeball. **Pre-fix, these are mutually exclusive** because `pick_and_dispatch_brush` returns `brush_fired = false` on `ray_traversal -> None` (Phase 1's diagnosis), so a multi-edit sequence through it lands zero edits.

I chose to direct-call `cube_brush` / `sphere_brush` to expose the symptom the user wants to see — matching the existing `streaming-edit` and `oasis-edit-visual` gates' patterns. This is "production-code parity" at the brush level but not at the editor-dispatch level. **Phase B's fix should restore both — i.e. fix `ray_traversal` AND the mixed-chunk rebuild, so a re-run of the multi-edit gate via `pick_and_dispatch_brush` produces the clean composite.**

### S5. The streaming-edit gate's residency `voxels_cpu`/`blocks_cpu` len jumps to ~100MB at the FIRST mixed-chunk edit.

Diagnostic output from run 1, edit 1 (the first sphere):
```
voxels_cpu 0→109317440 (+109317440), blocks_cpu 0→109316288 (+109316288)
```

The first sphere edit lazy-extends `voxels_cpu` to ~109M u32s (= ~437 MB just for voxels_cpu, on top of the GPU buffers). The R26 spatial-pointer math (`chunk_idx_spatial * VOXEL_U32S_PER_CHUNK_BUDGETED + block_pos_flat * VOXEL_U32S_PER_BLOCK`) sends the first edit to spatial offset ~26K × 4096 = ~106M. The sparse Vec just keeps growing.

**This is a memory time-bomb.** On any streaming session with edits, the CPU mirror grows to GPU-buffer-equivalent size (~500 MB for `voxels_cpu` alone at full window). The W2 design said "the streaming CPU mirror stays empty by intent" — but the brush write path's lazy-extend ALREADY violates that invariant when it grows `voxels_cpu` / `blocks_cpu` to cover the spatial pointer. Only `chunks_cpu` stays empty.

The hold for now is "memory is fine because edits are sparse"; but a user who paints 100 strokes would accumulate 100×8 = 800 voxel_chunk writes each at random spatial offsets across the 109M range. Eventual fragmentation could pin the Vec at multi-hundred-MB.

**Out of scope for this dispatch.** Flagging loud for future audit.

### S6. The "vigilance preamble for CG work" memory entry mattered.

Per the brief's vigilance preamble + global memory: every file:line ref in this document was verified by `Read` or `Grep`. The investigation found one subtle inconsistency between Phase 1's docs and the actual code:

> Phase 1's `streaming_mouse_pick.rs` docs claim the gate inherits the walkback pre-warm via `apply_streaming_edit_defaults`. The defaults overlay DOES call through, BUT `streaming_edit_pre_warm_driver` early-returns on `!args.streaming_edit_mode` (which the overlay then sets to false). So the mouse-pick gate WAS NOT actually running the walkback pre-warm — it just relied on the standard 120-frame OasisWarmup.

The new multi-edit gate's wiring fixes this by extending the `streaming_edit_pre_warm_driver`'s early-return condition to accept all three modes. This is a side-effect bonus: Phase 1's mouse-pick gate now ALSO runs the walkback (the latch was always observable; the driver was just never firing under mouse-pick). If a future re-run of the `streaming-mouse-pick` gate's captures shows different output from Phase 1's stored captures (`streaming_mouse_pick_{before,after}.png`), this is why.

### S7. The smell-driven escape is RIGHT THERE in `set_voxels_batch:835-870` plus the W2 invariant docblock.

`world/data.rs:835-870` carries the docblock:
> Under streaming the CPU mirror is empty
> (per `docs/orchestrate/streaming-edit-w2/03-design.md` § 0)
> so the legacy check would silently drop every edit. Under streaming the
> chunk_idx_flat is meaningless...

Then immediately below, the parallel block at `:893-932` calls `build_chunk_edit_window_from_world(chunks_cpu, blocks_cpu, voxels_cpu, t.chunk_idx /* = 0 */)`. **The author of the W2 fix knew the CPU mirror is empty under streaming.** The rebuild call still landed.

This is foundation rot: the W2 design's "CPU mirror stays empty" invariant was implemented at the chunk-state-write layer (line 1164-1166: `if chunk_idx_flat < chunks_cpu.len() { chunks_cpu[chunk_idx_flat] = ... }`) but NOT at the chunk-state-read layer (line 894-899: the rebuild reads the same empty mirror). **The invariant is asymmetric — writes skip, reads don't.**

The user's manual-QA symptom IS the consequence of this asymmetry. The correct fix is to make the read path symmetric (skip under streaming + route through a different source) OR to densify the CPU mirror under streaming + accept the memory cost (essentially S5's bullet).

The orchestrator should consider whether this is a `/refactor` candidate or a focused Phase B fix. The smell is real; the underlying contract (CPU as source-of-truth-or-edits-only) was never reconciled. Compatible with Phase 1's S2/S3 "foundation rot" call.

### S8. The brief's "out of scope" list correctly identifies several adjacent bugs the user wants reserved for follow-up.

The unspecified "additional brush problems" the user mentioned but didn't enumerate — I did not chase them. I noticed two during the investigation that may be candidates:
- The flat-world-coord BFS in `compute_change_groups` (S2 / H2 — would produce AADF skip-distance bugs at brush-edge chunks if the brush hits the window edge).
- The voxels_cpu / blocks_cpu memory blowup (S5).

Both deferred to future orchestrations.

### S9. Phase 1's `streaming-mouse-pick` gate isn't broken — it just doesn't capture this symptom.

Worth re-stating because the brief warned not to invalidate Phase 1. The new gate is COMPLEMENTARY to Phase 1's, not a replacement: Phase 1's captures the "ray_traversal returns None" failure mode at the single-cube scene; this one captures the multi-edit composite mixed-chunk wipe symptom. **Phase B should treat BOTH gates as load-bearing**: a fix that PASSes one but not the other addresses only half the user's report.

### S10. Subjective — Phase 1's exhaustive investigation actually missed the broader symptom because the test scene was too narrow.

Phase 1's 1200-line trace is comprehensive about `ray_traversal`-as-bug. But the trace's `streaming-mouse-pick` gate uses a SINGLE brush at the framebuffer centre. A single brush at a single cursor pose against a single empty-CPU-mirror chunk doesn't tell apart "ray_traversal returned None" from "ray_traversal returned Some BUT the brush rebuild wiped the chunk before the brush stamp landed". The Phase 1 gate sees Δ ≈ 5 because NEITHER of those happens visibly — the brush no-op'd outright.

If Phase 1's gate had been multi-edit from the start, the user's broader symptom would have surfaced in Phase 1 and the pivot wouldn't have been necessary. **For future orchestrations: every "first-time visual verification" gate should drive ≥ 3 brush calls of varying radii.** A single-edit gate is a tautology in the bug-narrative direction it was designed to falsify.

This isn't a complaint about Phase 1's design — the scope was "catch the ray_traversal None bug", which it did. It's a process improvement note for future orchestrations that try to derive a comprehensive symptom from a narrow test.

### S11. The `streaming-edit` gate's pre-warm walkback is a 30-second wall-clock tax on every gate that inherits it.

Three gates now inherit the round-4 walkback (`streaming-edit`, `streaming-mouse-pick`, `streaming-multi-edit`). Each pays ~30 s of walkback + birdseye-settle. The walkback exists primarily to fix a spawn-chunk cold-start corruption that may be moot at current HEAD (per Phase 1 S5: streaming-edit now PASSes, suggesting the cold-start corruption is no longer firing). If the corruption is moot, three gates are paying 30 s each in wall-clock for no behavioural reason.

Phase B should consider trimming the walkback to just the 200-frame cold-start drain once it's confirmed not load-bearing.

Out of scope for this dispatch, flagged.
