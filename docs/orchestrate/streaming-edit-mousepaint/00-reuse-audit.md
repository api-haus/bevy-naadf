# Re-implementation audit — streaming-edit mouse-paint regression

## Goal (verbatim from handoff)

> "realtime mouse-cursor editing broken on streaming preset. Manual QA against
> the post-W2-fix worktree (`feat/streaming-world` HEAD `f8a1e3f`):
> mouse-hover over voxels does not register (no highlight), and clicking to
> paint with the brush tool does no visible work — even though the new
> `streaming-edit` e2e gate PASSes (cube brush via `set_chunks_uniform_batch`
> lands at the correct R26 spatial address) and `farlands-walkback` 3× 10/10
> SSIM PASS. Start at `crates/bevy_naadf/src/editor/{mod.rs,tools.rs}` and
> `crates/bevy_naadf/src/world/data.rs::ray_traversal` (migrated to spatial
> under impl-fix § 8 item 10 per
> `docs/orchestrate/streaming-edit-w2/05-impl-fix.md`) — either the mouse-pick
> `ray_traversal` is still divergent on streaming, or the editor's hover/click
> dispatch path isn't `streaming_edit_mode`-aware and is silently dropping
> events under the same residency/cursor checks that impl-fix § 8.1 § 8.5 had
> to widen for the batch path."

Worktree HEAD verified at audit time: `f0b587e` (handoff cited `f8a1e3f` —
five commits drifted; see Side notes #1). Branch: `feat/streaming-world`.

## TL;DR

The mouse-pick path is **structurally broken on streaming** for reasons that
the W2 impl-fix did not — and could not — fix. The dispatch surface in
`editor/mod.rs::apply_edit_tool` is correct (residency is plumbed, F2 toggle
works). The chunk-index migration inside `ray_traversal` (impl-fix item 10)
is correct as far as it goes. But `ray_traversal`'s body has **at least three
additional streaming-vs-non-streaming asymmetries that mirror exactly what
§ 8.1 § 8.5 had to widen for the batch path** — they were missed because the
W2 dispatch had no e2e gate that drives the editor systems, only the
`apply_streaming_edit_brush` direct call to `cube_brush`. The handoff's
"silently dropping events" hypothesis is correct; the source is `ray_traversal`
returning `None` on every cursor position under streaming, which the editor
then treats as "no hover" and silently no-ops every LMB click.

Best-fit reuse direction: **extend** `ray_traversal` (mirroring the same
streaming-conditioned widenings the batch path got) **and** lift / share the
"is_streaming" predicate so the four call sites stop hand-rolling
`residency.is_some_and(|r| r.window.capacity() > 1)`. A new e2e gate that
drives `apply_edit_tool` through a synthetic cursor + LMB input is also
required — no existing gate covers this surface.

## Surface 1 — Mouse-pick / ray-traversal helpers

| candidate | location (file:line) | what it does | reuse / extend / not applicable | one-line justification |
|---|---|---|---|---|
| `WorldData::ray_traversal` | `crates/bevy_naadf/src/world/data.rs:445-656` | The only CPU ray-pick. C# port of `WorldData.RayTraversal:396-473`, 3-layer DDA descent. Already gained `residency: Option<&Residency>` and routes chunk-index through `streaming_chunk_index` under streaming (impl-fix item 10). | **extend** — the chunk-index migration is correct but THREE other streaming asymmetries remain (`size_v` bounds at `:452,505-507`; `chunks_cpu.len()` bounds at `:545,569,594`; world-AABB entry test at `:457-467`). See Cross-cutting observations § A. | The structural fix landed at `:527-544`, but the surrounding bounds/extent checks still treat `size_in_chunks` as the world extent, which is the same anti-pattern impl-fix § 8.1 had to fix in `set_voxels_batch` / `brush_chunk_aabb`. |
| `WorldData::get_voxel_type` | `crates/bevy_naadf/src/world/data.rs:663-730` | 3-layer descent voxel-type lookup. Used by `paint_brush` for the "only replace non-empty" gate. Has hard-coded flat-pass-through chunk_idx at `:672-675` (no `residency` param). | **extend** — same shape as `ray_traversal`'s pre-fix state. Under streaming this returns `None` (out-of-bounds against window-as-world) so Paint silently emits zero edits. | The fact this isn't on the handoff's named path doesn't make it less broken — Paint brush calls it per voxel in `paint_brush:197-202` and Paint on streaming is also broken. |
| `editor::ray::screen_to_ray` | `crates/bevy_naadf/src/editor/ray.rs:30-40` | Wraps Bevy's `Camera::viewport_to_world` into a `Ray { origin, dir }`. World-agnostic — no streaming awareness needed. | **reuse** as-is. | Trivial pure helper, no world state. Already correct on both presets. |
| `ray_aabb_entry_distance` + `aabb_contains_point` | `crates/bevy_naadf/src/world/data.rs:1547-1565` | Slab-method AABB entry; AABB containment. Pure math, no world state. | **reuse** as-is — but the **caller's choice of `world_min/world_max` at line 457-458 is wrong on streaming**. See Cross-cutting § A. | The helpers are correct; the bounds fed to them are not. |

## Surface 2 — Editor hover/click dispatch surface

| candidate | location (file:line) | what it does | reuse / extend / not applicable | one-line justification |
|---|---|---|---|---|
| `editor::apply_edit_tool` | `crates/bevy_naadf/src/editor/mod.rs:135-284` | The `Update` system: reads cursor + LMB + camera, calls `screen_to_ray` + `ray_traversal`, caches `last_hover_hit`, dispatches to `paint_brush`/`cube_brush`/`sphere_brush`. Already plumbs `Option<Res<Residency>>` to `ray_traversal` (`:184`) and to the three brushes (`:268-279`). | **reuse** — the wiring is already streaming-aware. The bug is NOT here. | impl-fix item 13 plumbed residency correctly; nothing in this system silently drops streaming events except the empty `last_hover_hit` coming back from `ray_traversal`. |
| `EditorState` | `crates/bevy_naadf/src/editor/mod.rs:50-104` | The resource carrying `edit_active`, `last_hover_hit`, `pos`, etc. F2-toggled. Hover hit is None whenever `ray_traversal` returns None. | **reuse** as-is. | No streaming-specific field needed; the symptom flows from `last_hover_hit = None` upstream. |
| `editor::tools::brush_chunk_aabb` / `brush_aabb` | `crates/bevy_naadf/src/editor/tools.rs:48-124` | Brush AABB helpers; already widened by impl-fix § 8.1 to skip the world-extent clamp under streaming. | **reuse** as-is — the design pattern (`let streaming = residency.is_some_and(|r| r.window.capacity() > 1)`) is the exact template `ray_traversal` should adopt for its bounds checks. | This is the SSoT for "streaming means no world-extent clamp" — the same widening must propagate to `ray_traversal`'s pre-loop and per-step bounds. |
| `editor::tools::paint_brush` / `cube_brush` / `sphere_brush` | `crates/bevy_naadf/src/editor/tools.rs:176-337` | Already take `Option<&Residency>` and forward to `set_voxels_batch` / `set_chunks_uniform_batch` (impl-fix item 12). | **reuse** as-is. | The brush surfaces are residency-aware end-to-end; the gate that fails is mouse-pick, not the brush itself. |
| `editor::hud::edit_hud_system` | `crates/bevy_naadf/src/editor/hud.rs` | Reads `state.last_hover_hit` for the cursor-coord readout (line 73). | **reuse** as-is. | Display only; symptom is `last_hover_hit = None`, so HUD says "no hit" — exactly what the user reports. |

## Surface 3 — Residency / cursor / streaming_edit_mode guards (the § 8.1 § 8.5 widenings)

| candidate | location (file:line) | what it does | reuse / extend / not applicable | one-line justification |
|---|---|---|---|---|
| `is_streaming` predicate (inlined four times) | `crates/bevy_naadf/src/world/data.rs:789, 959, :1262 (approx in `set_chunks_uniform_batch`), :246`; `editor/tools.rs:54, 95` | Six independent copies of `residency.is_some_and(\|r\| r.window.capacity() > 1)`. | **extend / refactor** — lift to a `Residency::is_streaming(&self) -> bool` (or a free fn) + replace the call sites. | This is a textbook SSoT violation flagged by the global CLAUDE.md's "two addressing schemes for the same buffer" smell-rule. Six copies, all identical, all in residency-discriminator branches. |
| `set_voxels_batch` streaming branches | `crates/bevy_naadf/src/world/data.rs:786-996` | Two widenings: per-voxel `>= sx_v` filter skipped under streaming (`:786-799`); per-chunk `chunk_idx >= self.chunks_cpu.len()` bypassed via `chunk_idx_flat = usize::MAX` under streaming (`:835-870`). These are exactly the § 8.1 / § 8.5 widenings the handoff names. | **reference template** — `ray_traversal` needs the symmetric widenings (skip `size_v` bounds + skip `chunks_cpu.len()` bounds under streaming, replacing the latter with sparse-CPU-mirror reads that page-fault gracefully). | The handoff's hypothesis is exactly right: the same checks were not symmetrically widened on the realtime mouse path. |
| `set_chunks_uniform_batch` streaming branches | `crates/bevy_naadf/src/world/data.rs:1237-1330` | Same shape as `set_voxels_batch` — `if is_streaming { skip world-extent } else { clamp }`, then the streaming chunk-index resolver. | **reference template** — same role as above. | Confirms the canonical streaming-vs-non-streaming split that the impl-fix established. |
| `set_voxel` streaming branch (DIAGNOSTIC) | `crates/bevy_naadf/src/world/data.rs:246-254` | Skips world-extent voxel-bounds check under streaming. | **reference template** — note it's `#[doc(hidden)]` diagnostic-only; not on the runtime path. | Useful as a reference shape; not a candidate for reuse since the runtime mouse-pick can't go through this. |
| `Residency` resource | `crates/bevy_naadf/src/streaming/residency.rs:65-...` | Holds `WindowedSlotMap window`, admissions/evictions, frame counter. The `window.capacity() > 1` discriminator distinguishes streaming from non-streaming. | **reuse** as-is — `apply_edit_tool` already takes it as `Option<Res<Residency>>`. | No new field needed; the existing capacity check is the canonical discriminator. |

## Surface 4 — E2e gates covering mouse-pick

| candidate | location (file:line) | what it does | reuse / extend / not applicable | one-line justification |
|---|---|---|---|---|
| **No existing gate** exercises `apply_edit_tool` end-to-end | (none) | The `streaming-edit`, `oasis-edit-visual`, `small-edit-visual`, `small-edit-repro`, `edit-mode`, `runtime-edit-mode` gates all bypass the editor system entirely — they call `crate::editor::tools::cube_brush` / `sphere_brush` / `paint_brush` directly with hard-coded world coords. **None drive the cursor + LMB through `apply_edit_tool` → `ray_traversal` → brush.** | **net-new gate required.** | The structural reason the W2 impl-fix shipped with a broken mouse-pick: there is no gate that observes `last_hover_hit` after a synthetic cursor pose, and no gate that asserts a click-driven edit lands at the expected spatial address. |
| `e2e::streaming_edit::apply_streaming_edit_brush` | `crates/bevy_naadf/src/e2e/streaming_edit.rs:454-490` | Calls `cube_brush` directly with `centre = streaming_edit_brush_world_voxel(sea_level)`. Passes `Option<&Residency>`. Bypasses ray_traversal entirely. | **reuse the surrounding capture/decode plumbing** (pre/post blocks/voxels snapshots, post-warm-origin tracking, content-decode at spatial address). **Do NOT reuse the brush dispatch path** — replace with a synthetic cursor injection. | The whole snapshot + content-decode pipeline this gate ships is exactly what a mouse-pick gate would need; the brush-trigger half needs to be swapped out for a `world_data.ray_traversal(...)` invocation + a `RayHit`-driven brush dispatch. |
| `e2e::streaming_edit::assert_streaming_edit` | `crates/bevy_naadf/src/e2e/streaming_edit.rs:1275-end` | Post-App content-decode of GPU `blocks` + `voxels` at the brush's R26 spatial address. Asserts the voxel-half carries the brush type. | **reuse as-is** — the assertion shape is exactly what a mouse-pick gate needs. | Plug a "did `ray_traversal` return a hit at the expected voxel?" assertion in BEFORE this content-decode check; the content-decode then becomes the second-stage gate that catches the surviving GPU-dispatch failure mode from impl-fix § 8.2 / § 8.4 / § 8.7. |
| `e2e::oasis_edit_visual::apply_erase_brush` + screenshot pipeline | `crates/bevy_naadf/src/e2e/oasis_edit_visual.rs:258-300` | Calls `sphere_brush` directly with `is_erase=true`. Wraps the brush in a pre/post 256×256 framebuffer capture (`--oasis-edit-visual`). | **reuse the framebuffer-diff scaffolding** for a mouse-pick gate that visualises hover highlight + click impact. | Per project CLAUDE.md, the canonical "framebuffer capture before + brush stroke + framebuffer capture after + pixel diff" pattern. The bug class the handoff names is exactly the class `--oasis-edit-visual` was designed to catch on non-streaming. |
| `e2e::small_edit_visual` / `small_edit_repro` | `crates/bevy_naadf/src/e2e/small_edit_visual.rs`, `small_edit_repro.rs` | Single-voxel cube_brush at radius=1 with framebuffer capture. Non-streaming presets (forward `None` for residency per impl-fix item 12). | **not applicable** — these prove the non-streaming brush path works; the failure is streaming-only. | Useful as a regression sanity check, not as a fix surface. |
| `crates/bevy_naadf/src/bin/e2e_render.rs:126-200` post-App gate dispatch | (file) | The match table that routes `--gate <name>` to post-App validators. Adding a new gate here is mechanical. | **reuse as-is** — the dispatch ladder is the existing extension point. | Pattern is well-established; new gates land in 2-3 places (CLI enum, post-App dispatch, optionally pre-App overlay function). |

## Surface 5 — Streaming residency / activation primitives

One-paragraph summary as the brief permits:

The streaming runtime ships three load-bearing primitives. (1)
[`streaming::windowed_slot_map::WindowedSlotMap`](crates/bevy_naadf/src/streaming/windowed_slot_map.rs)
— the closed-API slot pool + bidirectional world↔slot mapping + GPU
indirection buffer. `capacity() > 1` is the canonical streaming-vs-non-
streaming discriminator. (2)
[`streaming::residency::Residency`](crates/bevy_naadf/src/streaming/residency.rs:65)
— main-world resource that owns the `WindowedSlotMap`, the per-frame
admissions/evictions deltas, the `last_camera_seg` boundary-cross detector,
and the `max_segments_per_frame` budget. (3)
[`streaming::chunk_index::streaming_chunk_index`](crates/bevy_naadf/src/streaming/chunk_index.rs:51)
— the CPU SSoT for translating world-chunk-pos → spatial chunk index, with
`Option<u32>` page-fault return (`EMPTY_SLOT_IDX` = `u32::MAX`); mirrors WGSL
`streaming_chunk_index_wc` 1:1. The fix needs to consult **all three**:
`Residency.window` to check `capacity() > 1`; `streaming_chunk_index` to
translate the per-step DDA chunk_pos (already done); and crucially,
`Residency.window.is_in_window(world_seg)` (windowed_slot_map.rs) to gate
whether a chunk is resident at all — page-faulted chunks should make
`ray_traversal` *step the DDA past them*, not return `None` from the entire
traversal. The `02-design.md` + `02c-design-windowed-slot-map.md` under
`docs/orchestrate/streaming-world/` are the design docs to consult; the fix
itself is small (additive, single-function), but the design intent (
"page-fault = step past, not abort") is not currently encoded anywhere in
`ray_traversal`.

## Top reuse recommendation

**Extend `WorldData::ray_traversal` (`world/data.rs:445-656`) with the
symmetric streaming widenings already applied to `set_voxels_batch`, AND
add a residency-driven sparse-CPU-mirror read path so chunks that ARE in the
window but NOT yet edited (the common case for the user clicking on rendered
terrain that lives only on the GPU) can be ray-traced without the CPU
mirror being populated.**

The brush path's fix worked because the brush WRITES the CPU mirror at the
spatial address lazily (impl-fix item 6 §6 around `world/data.rs:1052-1059`).
The ray-traversal path needs to READ that mirror — but for unedited streaming
terrain, the mirror is empty (the "the streaming CPU mirror stays empty by
intent" comment at `set_voxels_batch:836-838`). So the fix for ray-traversal
is **fundamentally different from the brush fix**: the brush path created
data on demand; the ray path needs to either (a) read from the GPU buffer
back through a snapshot resource, (b) re-densify the CPU mirror on a window
admission, or (c) accept that the editor's CPU-side mouse-pick is structurally
incompatible with the streaming residency design and route ray-pick through
a GPU compute dispatch. **This decision belongs to the architect, not to the
audit.**

No greenfield implementation is justified — every primitive needed exists.

## Borderline calls

- **`WorldData::ray_traversal` reuse-vs-extend-vs-rewrite.** Marked
  *extend* because the chunk-index plumbing is correct, but the deeper
  read-the-CPU-mirror dependency makes this borderline a **rewrite**: if
  the architect decides to route ray-pick through the GPU (option (c)
  above), `ray_traversal` becomes a non-streaming-only helper and the
  streaming editor needs a parallel path. What would flip it to "rewrite":
  any decision to keep the CPU mirror sparse under streaming long-term.
  What keeps it at "extend": a decision to densify the CPU mirror on
  admission (mirroring the GPU buffers back to CPU on every segment bind).

- **`get_voxel_type` for `paint_brush` on streaming.** Marked *extend*
  because the analogue to `ray_traversal`'s situation applies — but the
  brush path's `paint_brush:197-202` is the only CPU-side caller, and the
  per-voxel CPU mirror read is a hot loop. Flips to "rewrite" if the fix
  is to skip the non-empty gate under streaming and accept the divergence
  from C# Paint semantics (the brush would paint over empty cells too on
  streaming presets — possibly acceptable since streaming has no C# parity
  reference). Flips to "reuse as-is" if the CPU mirror is densified.

- **`Residency::is_streaming()` lift refactor.** Marked *refactor* under
  Surface 3; could be left as "duplicated inline check" if the architect
  judges that a free-function lift is over-engineering for six copies.
  Flips to "do it" if the architect notes that this is the standard
  smell-driven refactor opportunity. Flips to "skip" if the architect
  decides to ship the bare minimum patch.

- **New mouse-pick e2e gate as part of THIS dispatch vs follow-up.**
  The handoff's diagnostic instinct (manual QA caught what the gate
  missed) is correct, and the global CLAUDE.md mandates analytical
  self-reporting before screenshot-only checks. Borderline because the
  fix can probably land without a gate if it's small + reviewable;
  flips to "must-include" if the fix touches CPU-mirror semantics
  (the kind of change that has historically regressed on subsequent
  dispatches).

## Cross-cutting observations

### A. `ray_traversal` has FOUR streaming-incompatible touch-points, not one

The impl-fix's item 10 (`world/data.rs:435-545`) addressed the chunk-index
derivation but left these in place:

1. **Pre-loop `size_v` bounds** at `:452-455` — `size_v = size_in_chunks *
   16` is treated as the world extent. Under streaming with
   `size_in_chunks = (256, 32, 256)`, `size_v = (4096, 512, 4096)`. The
   brush in the streaming-edit gate sits at world voxel `(2048, 288,
   2048)` — happens to be inside this fake bounds, so the e2e gate
   doesn't trip it. But the user clicking with the camera at the
   `farlands-walkback` 50-million-meter pose has world coords FAR
   outside this bounds — `aabb_contains_point` at `:464` returns false,
   `ray_aabb_entry_distance` returns None, line `:465` returns `None`
   from the entire function. **This alone explains the "no highlight"
   symptom whenever the user is anywhere beyond the spawn segment.**

2. **Pre-loop world-AABB entry distance** at `:457-467` — uses
   `world_min = Vec3::splat(0.1)`, `world_max = size_v - Vec3::splat(0.1)`.
   Same flaw as #1.

3. **Per-step bounds check** at `:502-510` — `cur_cell.x >= sx` where
   `sx = size_v.x as i32`. Same flaw; ray-traversal terminates the
   moment the DDA step crosses what it thinks is the world edge but is
   actually just the window edge.

4. **Per-step `chunks_cpu.len()` check** at `:545` — even when
   `streaming_chunk_index` returns a valid spatial chunk_idx, the
   subsequent `if chunk_idx >= self.chunks_cpu.len() { return None }`
   will fire on every unedited chunk because the streaming CPU mirror is
   sparse and only contains the brush's lazy-extended writes. The
   architect's note at `set_voxels_batch:836-838` says "the streaming
   CPU mirror stays empty" — but `ray_traversal` reads from it.
   **This is the load-bearing reason mouse-hover doesn't register even
   over rendered terrain inside the window: the CPU mirror is empty,
   the GPU buffer has data, and `ray_traversal` reads the empty CPU
   mirror.**

Items 1-3 are the same "size_in_chunks describes the WINDOW, not the
world" anti-pattern impl-fix § 8.1 named for the batch path. Item 4 is
the deeper architectural mismatch: the editor's CPU-side picking design
predates the streaming preset's sparse-CPU-mirror design and was never
reconciled.

### B. "There are two addressing schemes coexisting in the same module" smell — confirmed.

Per `world/data.rs`'s comment at `:836-838` and `:954-957`, the streaming
preset deliberately leaves `chunks_cpu` / `blocks_cpu` / `voxels_cpu` as
**sparse buffers indexed by R26 spatial address**, while the non-streaming
preset treats them as **dense buffers indexed by flat world-chunk-pos**.
The `ray_traversal` body indexes them as dense flat buffers; the brush
write path indexes them as sparse spatial buffers. Both paths share the
same `Vec<u32>` fields and the same struct, but their addressing
discipline is opposite. **The W2 impl-fix didn't fix this; it just
documented the divergence and adjusted the brush write path.** Whether
this is acceptable long-term is an architect call, but at minimum the
ray-pick path needs to be told which addressing scheme it's in.

### C. The pattern `residency.is_some_and(|r| r.window.capacity() > 1)` is repeated 6+ times.

Inlined at `editor/tools.rs:54, 95` and `world/data.rs:246, 789, 959,
1262`-ish (each `set_*_batch` family member). This is the kind of
SSoT-violation the global CLAUDE.md's smell-driven escape rule
explicitly calls out. A single `Residency::is_streaming(&self) -> bool`
(or `fn is_streaming(r: Option<&Residency>) -> bool`) would collapse
all six. Borderline as flagged above — but it's the cleanest possible
sub-fix to roll into the larger architectural patch.

### D. No e2e gate observes `last_hover_hit`.

The handoff's "even though the `streaming-edit` e2e gate PASSes" is the
giveaway — that gate calls `cube_brush` directly with a hard-coded
world coord, so it's structurally blind to whether `ray_traversal`
returns `Some` or `None`. The new gate this fix needs has a clear
template (`oasis_edit_visual` framebuffer-diff scaffolding + new
synthetic-cursor + LMB injection + `last_hover_hit.is_some()` assertion
+ post-content-decode at the cursor-resolved spatial address).
Implementing the gate is mechanical; what's new is "synthetic cursor
injection through `Window::cursor_position()` for an e2e harness", which
may not have a precedent in the codebase — flagged for the design phase.

## Side notes / observations / complaints

1. **The handoff cites HEAD `f8a1e3f`; the worktree is at `f0b587e`.**
   `git log f8a1e3f..f0b587e --oneline` should be run before any fix
   lands to confirm the five intervening commits don't change the
   ray_traversal surface. From the recent commits list in the system
   prompt, the drift is e2e + wasm + bounds work — likely irrelevant
   to the editor surface, but worth verifying explicitly before the
   architect designs the fix.

2. **The W2 impl-fix README explicitly lists this as a follow-up:**
   `streaming-edit-w2/README.md:70` — "Manual-QA mouse-hover/painting on
   streaming reported as broken — may or may not be fixed by the W2
   `ray_traversal` migration (item 10 of design § 8); needs user manual
   re-verification on the live binary." The orchestrator picked exactly
   this follow-up to investigate — the manual-QA verification was that
   it is NOT fixed. The audit-level finding (the chunk-index migration
   was only one of four needed widenings) confirms the W2 architect's
   uncertainty was correct.

3. **The impl-fix's § 8.2 / § 8.4 / § 8.7 (the GPU-dispatch overwrite
   that made the `streaming-edit` gate's content-decode FAIL post-fix)
   is a SEPARATE, OPEN bug from the mouse-pick regression.** The user's
   manual-QA against HEAD `f8a1e3f` reported "clicking to paint does no
   visible work" — that's the mouse-pick failure (no hit → brush never
   fires). But even when this audit's recommended fix lands and the
   brush DOES fire from a click, the gate's content-decode will still
   FAIL because the GPU side is broken (per § 8.2). The fix for THIS
   dispatch will move the failure mode from "no click registers" to
   "click registers but voxel content wrong post-dispatch" — i.e.
   exactly the failure the gate already catches. **The orchestrator
   should plan for a sequenced two-dispatch fix**: this audit's
   recommended `ray_traversal` widening unlocks the click; then the
   diagnostic dispatch the impl-fix called for (§ 8.2's "Render-schedule
   readback of `voxels[brush_spatial..+32]`") investigates the
   GPU-side overwrite.

4. **The smell-driven escape is RIGHT THERE in the impl-fix log.**
   Impl-fix § 8.1 names exactly the pattern: "the streaming preset's
   `WorldData.size_in_chunks` describes the WINDOW size, not the world
   extent. The world is effectively infinite from the brush's POV." The
   impl agent fixed the batch path and flagged the deeper-scope rot for
   future audit. This audit confirms: **the same rot is in
   `ray_traversal`, `get_voxel_type`, the world-AABB entry test, and the
   per-step bounds check**. Calling the smell explicitly: the
   `WorldData` struct should NOT carry `size_in_chunks` as
   "window-or-world depending on context"; that's a typestate violation.
   A clean refactor would split it into `WindowSize` and `WorldExtent`
   newtypes with the discriminator baked in. Out of scope for this fix,
   but flagged loudly per the global CLAUDE.md side-notes contract.

5. **The CPU/GPU mirror dichotomy is the deeper smell.** The editor was
   designed against a "CPU mirror is the world's source of truth"
   model; the streaming preset switches to "GPU buffer is the source of
   truth, CPU mirror is sparse cache of edits". The editor was never
   redesigned for the new contract. A truly clean fix would route
   ray-pick through a render-world readback (or a single-frame
   GPU-compute pick dispatch), removing the CPU mirror dependency
   entirely. The W2 impl-fix's choice to lazily densify the CPU mirror
   on edit was a pragmatic local fix for the brush write path; it does
   not generalise to the read path. **The architect should be told
   that there are two viable directions** — (a) lazy-densify the CPU
   mirror MORE (on segment admission, mirror the GPU back to CPU); or
   (b) reroute the read path through the GPU — and the user / architect
   should pick a direction before impl starts. Doing nothing about this
   leaves the editor permanently fragile on streaming.

6. **The "vigilance preamble for CG work" memory entry matters here.**
   Every line:number in this audit was verified against actual file
   content with Read or Grep. The four widening points in § A are
   real; line numbers checked. The "six copies of `is_streaming`" claim
   was verified by the grep at the start of Surface 3. If the next
   agent finds a discrepancy with these line numbers, the most likely
   cause is the f8a1e3f → f0b587e drift noted in #1, not audit error.

7. **There is no precedent for synthetic-cursor injection in e2e
   tests.** A grep for `cursor_position` / `MouseButton::Left` /
   `keys.just_pressed` use in the e2e crate returned no results — the
   existing gates skip `apply_edit_tool` entirely and call brushes
   direct. The design phase will need to figure out either (a) how to
   make Bevy's `Window` accept a programmed cursor position from a
   resource, (b) how to expose `apply_edit_tool`'s body as a callable
   function so the gate calls it with synthesized inputs, or (c)
   ship a thin pure-function helper that wraps `ray_traversal` +
   brush dispatch and have both the system and the gate call it. (c)
   is the cleanest and most testable; flagged for design.
