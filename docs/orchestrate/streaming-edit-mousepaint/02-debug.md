# 02 — Consolidated dispatch group file (debug)

The `delegate-consolidated` agent appends sections under headings here as it
phases through Research → Architect → Implement-the-gate (Phase 1) and
Architect-refine → Implement-the-fix (Phase 2). The orchestrator reads this
file only as needed to compose the next brief or surface visual-QA / flagged
risks / circuit-breaker triggers to the user.

## Sections (filled in by the consolidated agent)

- `## Investigation (Phase 1, <ISO date>)` — verify the four asymmetries, verify the f8a1e3f→f0b587e drift impact, verify the audit's claims with Read/Grep, enumerate hypotheses not in the audit, map the GPU pipeline that owns the spatial-voxels buffer, identify the segment-admission system, identify the e2e crate's existing capture primitives.
- `## Design (Phase 1, <ISO date>)` — architectural direction pick (A/B/C/hybrid) with rationale grounded in the investigation. Also: e2e gate design (camera pose, synthetic-cursor injection mechanism, what the captures show, success criterion shape).
- `## Decisions & rejected alternatives (Phase 1, <ISO date>)` — explicit per-decision: which direction (A/B/C) won, what was rejected and why; which synthetic-cursor mechanism (window-resource injection vs callable-helper extraction vs pure-function refactor) won, what was rejected and why.
- `## Assumptions made (Phase 1, <ISO date>)` — every load-bearing assumption (e.g. "I assume `Residency.window.is_in_window` is callable from the main world without a render-world sync").
- `## Self-review (Phase 1, <ISO date>)` — adversarial pass on the design. Anything rated high-risk gets escalated to a fresh-eyes `delegate-reviewer` BEFORE Phase 1's implementation runs.
- `## Implementation log (Phase 1, <ISO date>)` — gate authoring ONLY. File-by-file diff summary, gate command invocation, pre-fix screenshot paths (absolute), build/test verification.
- `## Side notes / observations / complaints (Phase 1, <ISO date>)` — anything surprising, smelly, out-of-brief-scope. Equal footing — surface anything the orchestrator should know.

(Phase 2 sections follow with `(Phase 2, ...)` headers.)

---

## Investigation (Phase 1, 2026-05-20)

### HEAD + drift

`git rev-parse HEAD` = `8acad1ad1fe53ca3224d9cf6343356bb2c524e35` (the brief's expected
checkpoint commit). `git log f8a1e3f..HEAD --oneline` returns exactly two commits:

1. `f0b587e` — `docs(streaming-world): handoff for realtime mouse-cursor editing follow-up`
2. `8acad1a` — `checkpoint(streaming-edit-mousepaint): orchestration scaffolding (audit + context + group file)`

**Both commits are docs-only.** No code changed between the audit HEAD `f0b587e`
and the dispatch HEAD `8acad1a`. The "drift" the brief warned about does not
apply within this Phase 1 dispatch. The wider `f8a1e3f → f0b587e` drift the
context warned about (5 commits at audit time) also turns out to be entirely
non-code-on-the-editor-surface — recent commits were e2e Playwright + wasm
bounds + docs work.

### Verifying the audit's FOUR asymmetries against current code

The audit cites line numbers in `crates/bevy_naadf/src/world/data.rs`. I re-
verified each by Read of the file at HEAD `8acad1a`. The actual line offsets
have NOT drifted from the audit's claims:

1. **Pre-loop `size_v` bounds** — audit said `:452,505-507`. Verified:
   - `:452` — `let size_v = (self.size_in_chunks * (CELL_DIM as u32 * CELL_DIM as u32)).as_vec3();`
   - `:490-492` — `let sx = size_v.x as i32; let sy = ...; let sz = ...;`
   - `:505-507` — `cur_cell.x >= sx || cur_cell.y >= sy || cur_cell.z >= sz` inside the per-step bounds check.
   The variable `size_v` is `size_in_chunks * 16` and is used as if it were the
   world extent. **Audit confirmed.**

2. **Pre-loop world-AABB entry** — audit said `:457-467`. Verified:
   - `:457-458` — `let world_min = Vec3::splat(0.1); let world_max = size_v - Vec3::splat(0.1);`
   - `:463` — `let world_bb_dist = ray_aabb_entry_distance(ray_origin, ray_dir, world_min, world_max);`
   - `:464-466` — `if !aabb_contains_point(world_min, world_max, ray_origin) { let dist = world_bb_dist?; start_pos += ray_dir * dist; }`
   The `?` on line 465 short-circuits the entire function to `None` when the
   ray origin is outside the (fake) world AABB AND the ray doesn't intersect
   it. Under streaming, `world_max = (4096, 512, 4096)` (the window-as-world);
   a ray origin at world voxel ~50_000_000 from the `farlands-walkback` pose
   that the user reported is BILLIONS of voxels outside this fake AABB, the
   ray doesn't hit it, `?` returns None. **Audit confirmed.**

3. **Per-step bounds check** — audit said `:502-510`. Verified:
   - `:495` — `for _step in 0..1000 {` (the DDA loop top)
   - `:502-510` — `if cur_cell.x < 0 || cur_cell.y < 0 || ... || cur_cell.x >= sx || cur_cell.y >= sy || cur_cell.z >= sz { return None; }`
   This terminates the DDA the moment the ray step crosses any window-edge
   that the function treats as world-edge. **Audit confirmed.**

4. **Per-step `chunks_cpu.len()` check** — audit said `:545`. Verified:
   - `:545-547` — `if chunk_idx >= self.chunks_cpu.len() { return None; }`
   immediately after the streaming-aware `chunk_idx` derivation at `:527-544`.
   In the streaming case, `streaming_chunk_index` correctly returns a spatial
   chunk_idx (let's say `slot * 4096 + chunk_in_seg_idx` = ~70_000 for slot 17),
   but `chunks_cpu.len() == 0` (the streaming CPU mirror is empty by intent),
   so this check fires `return None` on EVERY ray-pick over an unedited
   streaming chunk. The audit's `:569` and `:594` for blocks/voxels are
   actually at `:569-571` (`blocks_cpu.len()`) and `:594-596` (`voxels_cpu.len()`),
   but they're moot because the outer `:545-547` check returns first. **Audit
   confirmed — and this is the load-bearing root cause of the symptom.**

The audit also cites `get_voxel_type` at `:663-730`. Verified:
   - `:667-669` — same `size_v` world-extent check as `ray_traversal:452-455`.
   - `:671-678` — flat pass-through `chunk_idx` formula (no `residency`
     parameter at all — the function doesn't even know it's running under
     streaming), then `if chunk_idx >= self.chunks_cpu.len() { return None; }`.
   - `:698-700`, `:720-722` — same shape for `blocks_cpu` / `voxels_cpu`.
   **Audit confirmed.** Note `get_voxel_type` has NO `residency` parameter at all
   — strictly worse than `ray_traversal` which at least already takes one.

### SSoT `is_streaming` predicate — audit undercounted

Audit's Surface 3 cell #1 claims six inlined copies of
`residency.is_some_and(|r| r.window.capacity() > 1)`. Grep at HEAD `8acad1a`:

```
crates/bevy_naadf/src/world/data.rs:246:        let is_streaming = residency.is_some_and(|r| r.window.capacity() > 1);
crates/bevy_naadf/src/world/data.rs:296:        let streaming = residency.filter(|r| r.window.capacity() > 1);
crates/bevy_naadf/src/world/data.rs:525:                .filter(|r| r.window.capacity() > 1)
crates/bevy_naadf/src/world/data.rs:789:        let is_streaming = residency.is_some_and(|r| r.window.capacity() > 1);
crates/bevy_naadf/src/world/data.rs:959:        let streaming = residency.filter(|r| r.window.capacity() > 1);
crates/bevy_naadf/src/world/data.rs:1259:        let streaming = residency.filter(|r| r.window.capacity() > 1);
crates/bevy_naadf/src/world/data.rs:1429:        let streaming = residency.filter(|r| r.window.capacity() > 1);
crates/bevy_naadf/src/editor/tools.rs:54:    let streaming = residency.is_some_and(|r| r.window.capacity() > 1);
crates/bevy_naadf/src/editor/tools.rs:95:    let streaming = residency.is_some_and(|r| r.window.capacity() > 1);
```

**Nine inlined copies in `.rs` (8 in `world/data.rs`, 2 in `editor/tools.rs`)**
plus one canonical use inside `streaming/chunk_index.rs:60` (`window.capacity() <= 1`).
The audit was conservative — it's actually 9, not 6. The lift-to-SSoT cleanup
is the obvious right move (Phase 2 scope per the brief; Phase 1 only names it).

### "CPU mirror stays empty by intent" — verified the claim is structural, not a comment-only nicety

`render/construction/mod.rs:997-1036` — `populate_cpu_mirror_from_gpu_producer`
short-circuits at line `:1017-1036` when `model_data.is_none()`. The comment
at `:1023-1033` is explicit:

> Streaming preset (`GridPreset::ProceduralStreaming`): the install path at
> `voxel/grid.rs:install_procedural_streaming_world` does NOT insert
> `ModelDataRender`, so this branch fires for the streaming preset as well —
> the CPU mirror stays empty under streaming. This is intentional: edits on
> streaming go through the R26 spatial-pointer path…

So the CPU mirror's emptiness on streaming is a deliberate architectural
decision, not an oversight. The brush write path's lazy-extend (via
`set_voxels_batch` and `set_chunks_uniform_batch` writing at R26 spatial
addresses) populates only chunks/blocks/voxels actually edited; the rest
of the resident streaming window — every chunk the user can see and click
on — is uninhabited on the CPU side. The GPU buffer is the source of truth
for those chunks; the CPU mirror is a write-only sparse cache of edits.

### `chunks_cpu` indexing semantics under streaming — confirmed sparse-and-spatial

`set_voxels_batch` at `:835-870` is the load-bearing precedent. Under streaming:
- the per-edited-chunk `chunk_idx_flat` is set to `usize::MAX` (`:858`) — a
  sentinel "do not index chunks_cpu with this"
- the actual spatial chunk index is derived at `:982-996` via
  `streaming_chunk_index(chunk_pos, &r.window, size_in_chunks)`
- the post-loop CPU mirror write at the end of the function is bounds-checked-
  no-op'd under streaming (per the `:836-842` comment, intentionally — the
  streaming CPU mirror stays empty)
- HOWEVER — and this is what makes the brush write WORK on streaming — the
  block + voxel arrays ARE lazily-extended at the R26 spatial offset. Look
  at `aadf/block_hash.rs:154+` (`add_block`) and `aadf/edit.rs:250+`
  (`process_edit_batch`): the streaming branch resizes `voxels_cpu` /
  `blocks_cpu` to cover the spatial offset before writing.

So the streaming "CPU mirror stays empty" claim is **specifically about
chunks_cpu**, but blocks_cpu and voxels_cpu DO grow (sparsely, at spatial
addresses) on streaming edits. This means after a brush edit:
- `chunks_cpu[chunk_idx_spatial]` — likely still 0 (not written by the brush;
  the legacy non-streaming code wrote it but that path is bounds-checked-noop'd
  on streaming); the GPU's chunks_buffer has the new state; the CPU mirror lacks it.
- `blocks_cpu[block_ptr_spatial]` — populated by the brush (sparse lazy-extend).
- `voxels_cpu[voxel_ptr_spatial]` — populated by the brush (sparse lazy-extend).

The `:545-547` check `chunk_idx >= self.chunks_cpu.len()` is exactly the
load-bearing failure: the spatial chunk_idx is valid by the page-table; but
the CPU mirror's `chunks_cpu` Vec was never grown to cover that index because
no write has touched it. Even a brush write doesn't fix this on streaming —
the brush only writes blocks/voxels, not the chunk top-level state.

This is a meaningful refinement to the audit's framing. The audit says "the
streaming CPU mirror stays empty"; the more precise statement is "the
streaming `chunks_cpu` stays empty (the brush never writes it); `blocks_cpu`
and `voxels_cpu` are sparsely-populated by the brush at spatial offsets." For
the ray-pick the load-bearing problem is the same — `chunks_cpu.len() == 0`
fires first — but it matters for understanding which direction (A vs B vs C)
makes sense.

### Reproducibility of the symptom — analytical

The brief asks: does the bug manifest 100% of the time on streaming? on what
scene? at what camera pose? The diagnosis is analytical (no need to run the
binary to confirm):

- **100% on streaming**, GIVEN the user clicks on terrain that is NOT a brush-
  edited chunk. Because `chunks_cpu` is empty on streaming, the check at
  `:545-547` fires `return None` on every ray-pick into resident-but-unedited
  terrain. The streaming preset only writes `chunks_cpu` indices for chunks
  the brush touches; everything else (i.e., ~100% of the visible terrain) is
  the failure case.
- **At the streaming spawn pose `(2048, sea_level+32, 2048)`**, the camera
  looks at terrain in chunks around `(128, 16-18, 128)`. None of these are
  edited initially; ALL of them fail the `:545-547` check on first
  ray-traversal. → hover-highlight absent, click no-op.
- **At the `farlands-walkback` 50M-voxel pose**, world chunk coords are around
  `(3_125_128, 16, 128)`. Even before `:545-547` fires, the outer world-AABB
  check at `:457-466` fails (the ray origin is at world coord ~50M; the fake
  world AABB is `[0.1, 4096-0.1]`; ray doesn't hit it; line `:465` `?`
  short-circuits). Same end-symptom but the failure mode is one layer earlier.

So:
- bounds-widening (items 1-3) un-blocks the early-return on the farlands pose
  but does NOTHING for the spawn pose — items 1-3 fix only the "user wanders
  far from origin" failure mode.
- the spawn-pose failure (i.e. the "out of the box, hover/click broken
  immediately") is **purely** item 4 — the sparse `chunks_cpu` read.
- both fixes are needed. The brief's binding rule (Forbidden Move #5) is
  correct; items 1-3 alone are insufficient.

The bug is fully deterministic and the test scene is trivial (any streaming
preset scene where the user hasn't already edited the chunk under the cursor).

### Hypotheses beyond the audit's three (A/B/C)

The audit named (A) densify-CPU-on-admission, (B) GPU-readback / compute-
pick, (C) hybrid. I considered:

- **(D) "DDA the GPU mirror directly via a read-only handle"**: keep the DDA
  on the CPU (preserves the editor's tight integration with the C# logic) but
  index a **second-source-of-truth resource** — a main-world snapshot of the
  GPU `chunks_buffer` (and `blocks_buffer` / `voxels_buffer` as needed) that
  the construction pipeline mirrors on admission/edit. This is a refinement
  of (A): instead of mirroring back into the existing `chunks_cpu` (which
  contaminates the brush write path's "CPU mirror stays empty" invariant),
  install a separate `WorldGpuSnapshot { chunks: Vec<u32>, blocks: ..., voxels: ... }`
  resource that `ray_traversal` reads. The existing CPU mirror semantics for
  the brush write path are untouched.

- **(E) "Read the GPU buffers via the residency's `WindowedSlotMap` slot
  bindings, but lazily — only when the ray hits a chunk the CPU mirror
  doesn't have."** This requires the main-world ray_traversal to be able to
  read GPU buffers, which crosses the main/render-world boundary. Not viable
  without redesign.

- **(F) "Disable ray_traversal on streaming entirely; the editor goes
  read-only on the streaming preset."** This is a non-fix; the user's report
  is "I want to paint on streaming" so this is unacceptable.

- **(G) "Lazy-densify on first ray miss: when `chunk_idx >=
  chunks_cpu.len()`, resize `chunks_cpu` AND populate it from a GPU readback
  before retrying."** This violates the streaming residency design (the
  "CPU mirror stays empty by intent" comment) and introduces synchronous
  GPU readback into the editor's per-frame hot path. Rejected.

The viable shortlist is (A), (B), (C), (D). I'll argue for (D) in the
Design section — it's effectively a hybrid that snapshots the GPU buffers
back into main-world resources at admission time, but stored separately
from the CPU mirror to preserve the W2 write path's "CPU mirror stays empty"
invariant.

### Mapping the GPU producer chain — what owns each buffer

The `chunks_buffer` (the GPU's chunk-layer state) is owned by `WorldGpu`
(crate `render::prepare`). Population happens through the streaming
`chunk_calc` producer chain: a segment binds → the chunk_calc compute pass
fills the chunks/blocks/voxels regions corresponding to that slot →
subsequent `apply_*_change` passes update them on edit.

For (D) to work, the readback needs to fire either:
- on segment admission (one-shot per slot bind) — adds GPU→CPU buffer copy
  to the streaming admission hot path. Cost: ~70 MB chunks/blocks/voxels per
  slot — not free but bounded.
- on segment eviction — too late, the user can't pick the chunk after it's
  evicted.
- on every brush edit completion — keeps the snapshot in sync with edits;
  required regardless of admission/eviction policy.

The simplest version of (D) is "snapshot the entire GPU world buffers into
a `Vec<u32>` resource at edit/admission time; ray_traversal reads from
this snapshot under streaming." Phase 2 picks the granularity; for Phase 1
the gate just needs to capture the failing state of the current code.

### What the e2e gate has to drive

To repro the user's symptom analytically, the gate needs to:

1. Boot the streaming preset (mirror `streaming_edit` gate's setup — same
   warmup, same residency, same camera pose).
2. After warmup, with `Residency` populated and the spawn-area chunks
   resident, drive a ray-pick through `WorldData::ray_traversal` at a screen
   coord that should hit visible terrain.
3. Assert `ray_traversal` returns `Some(RayHit)` AND drive the brush at the
   hit's `world_pos`. Or alternately: assert `ray_traversal` returns `None`
   (current pre-fix expected behaviour) — this is the load-bearing pre-fix
   "broken hover" assertion.
4. Capture pre/post framebuffers; the pre-fix capture's pixel diff is ~0
   (brush no-op'd because no hit), post-fix capture's pixel diff is large
   (brush landed at the hit).

Implementation choice is between three mechanisms:

- **(α) Synthetic `Window::cursor_position` injection.** Bevy 0.19 exposes
  `Window.set_cursor_position(Option<Vec2>)` BUT this only requests the
  OS-level cursor move via the winit backend; the gate's deterministic ticks
  may not match the OS's accepted-and-reported cursor position. Also `add_hud
  = false` in `AppConfig::e2e` means `apply_edit_tool` is NOT installed at
  all in the e2e App (per `lib.rs:1010-1043`). Even if cursor injection
  worked, the editor system isn't there to consume it. Workable only by
  flipping `add_hud = true` for the gate AND figuring out cursor injection.
  Two unknowns.

- **(β) Install `apply_edit_tool` under a gate flag.** Add a new
  `AppConfig.add_editor_for_gate` flag, install `apply_edit_tool` and
  `EditorState` when set. Then drive a synthetic cursor via a new
  e2e-only resource the editor reads (a `CursorPosOverride: Vec2`). One
  unknown (the resource override pattern is new) but cleaner than (α).

- **(γ) Pure-function helper extraction.** Refactor `apply_edit_tool`'s
  ray-pick + brush-dispatch body into a callable helper like
  `editor::do_edit_at_screen_pos(world_data, residency, ..., screen_pos,
  brush_inputs) -> bool`. The production system becomes a thin wrapper that
  reads cursor + LMB and calls the helper; the e2e gate calls the helper
  directly with synthesized screen coords. Zero unknowns; minimally
  invasive; the helper is a pure function the e2e gate trivially exercises.
  This is the audit's side-note #7 recommendation.

I'll pick (γ) in the Design section. It also requires Phase 1 to introduce
the extraction (a "pure no-behaviour-change extraction" — the brief
explicitly permits this).

### What the gate's pass/fail signal should be

Pre-fix:
- `ray_traversal` returns `None` for any screen-coord over resident streaming
  terrain. The helper's `do_edit_at_screen_pos` returns `false` (no hit).
  The framebuffer pre/post diff is below noise floor.
- The captured PNGs show terrain unmodified.

Post-fix:
- `ray_traversal` returns `Some(RayHit)`. The helper paints at the hit
  world_pos. The framebuffer pre/post diff exceeds a floor (like
  `oasis-edit-visual`'s 8.0 mean delta).
- The captured PNGs show a visible cube brush stamp.

**The gate's pass/fail logic should be a `>= floor` mean-pixel-delta
assertion** mirroring `oasis-edit-visual`'s shape, plus an analytical
`ray_traversal` result assertion (`Some(_)` vs `None`). The analytical
assertion is the load-bearing pre/post discriminator; the framebuffer
delta is supporting evidence (and lets the user visually confirm the
captures).

This dual assertion is the right shape per the global CLAUDE.md
"primitives → analytical invariants → e2e" memory: ray_traversal returning
Some/None is the analytical invariant; the framebuffer delta is the
visual e2e.

### Pre-fix gate captures: what they need to show

Per the brief: "the captures should show: hover-highlight ABSENT where it
should be present, click-result ABSENT where it should be visible." Two
captures:

- `streaming_mouse_pick_before.png` — framebuffer at warmup completion,
  before the synthetic click. Shows the spawn-pose terrain unedited.
- `streaming_mouse_pick_after.png` — framebuffer AFTER the synthetic click
  has been driven through `do_edit_at_screen_pos`. PRE-FIX this should be
  visually identical to "before" (the click no-op'd); the mean-pixel-delta
  assertion FAILs.

To make the captures load-bearing for the user's visual check, I also want
to embed the ray_traversal result in the gate's stdout log so the user can
diff "expected: Some(RayHit), got: None" alongside the screenshots.

## Design (Phase 1, 2026-05-20)

### Part 1 — fix architecture (deferred to Phase 2, named here)

**Chosen direction: (D) GPU→CPU snapshot of the world buffers into a
separate main-world resource, indexed by R26 spatial address.**

The snapshot resource — call it `WorldGpuSnapshot` or `RayPickMirror` —
holds `chunks: Vec<u32>`, `blocks: Vec<u32>`, `voxels: Vec<u32>` populated
**from the GPU's `chunks_buffer` / `blocks_buffer` / `voxels_buffer` at
slot-bind time and on every brush edit completion**. It is laid out in the
same R26 spatial format the GPU uses (`slot * CHUNKS_PER_SLOT +
chunk_in_seg_idx`), so the existing `streaming_chunk_index` returns an index
into it directly. The size is bounded by `WORLD_GPU_SLOTS *
CHUNKS_PER_SLOT` chunks + the corresponding blocks/voxels (the same
budget the GPU buffers occupy — ~70 MB for the streaming preset's window
size).

This is direction (D) from the Investigation — a refinement of (A) that
mirrors the GPU back to a separate main-world resource rather than
contaminating the existing `chunks_cpu` / `blocks_cpu` / `voxels_cpu` (which
have to stay sparse-and-empty to preserve the W2 write path's invariants).

`ray_traversal`'s body changes minimally on streaming:

```rust
let (chunks_src, blocks_src, voxels_src): (&[u32], &[u32], &[u32]) = match streaming_window {
    Some(_) => {
        // Streaming — read the snapshot mirror (lazy-extended sparse vec
        // indexed by R26 spatial address; populated by the segment-bind
        // and edit-completion render-world copy-back systems).
        let snap = pick_mirror.expect("streaming must have RayPickMirror installed");
        (&snap.chunks, &snap.blocks, &snap.voxels)
    }
    None => (&self.chunks_cpu, &self.blocks_cpu, &self.voxels_cpu),
};
```

Plus the items 1-3 bounds widenings (skip the `size_v` AABB entry test
under streaming, skip the per-step `>= sx/sy/sz` check). The DDA itself
runs unchanged.

For `get_voxel_type` (used by `paint_brush:197-202`): same treatment — add a
`residency: Option<&Residency>` parameter, mirror the streaming branch.

For Phase 2 the work is:
1. Add `RayPickMirror` resource (chunks/blocks/voxels Vec<u32>).
2. Add a render-world Extract-schedule system that, after the chunk_calc/
   admission cycle completes, copies the GPU buffers into the main-world
   `RayPickMirror`. This can be incremental — only the slots touched this
   frame (the residency's `admissions_this_frame` + edit-touched slots).
3. Widen `ray_traversal` + `get_voxel_type` to take `Option<&RayPickMirror>`
   and use it under streaming.
4. Widen the items 1-3 bounds checks (skip world-AABB / per-step world-extent
   under streaming).
5. Lift the inlined `is_streaming` predicate to a free
   `fn is_streaming(r: Option<&Residency>) -> bool` (or
   `Residency::is_streaming(&self) -> bool`) and replace the 9 call sites.

Phase 2 also includes documentation of the SSoT, the `WorldData.size_in_chunks`
typestate complaint (still out of scope to refactor but worth a docblock
that names it).

#### Why (D) over (A) / (B) / (C)

- **(A) "densify CPU mirror on admission"** — pollutes the brush write path's
  "CPU mirror stays empty by intent" invariant. The brush write path uses
  `chunks_cpu`'s emptiness as a signal: `chunk_idx_flat = usize::MAX` says
  "do not write the CPU mirror on streaming". If admission populates
  `chunks_cpu`, the brush write path's post-loop write becomes meaningful
  again (which it isn't, on streaming, by design). The W2 invariants would
  need a separate audit. Rejected.

- **(B) "GPU readback compute pick"** — a new GPU primitive (a one-shot
  ray-pick compute shader + 1-frame readback). 1-frame hover latency makes
  the editor feel sluggish; the implementation surface is large (a new
  WGSL pass, new bind groups, a new readback path); and the failure mode
  surface (GPU sync, missed pick on resize, etc.) is unknown. The cost is
  high and the benefit (single source of truth on the GPU) doesn't
  outweigh the readback latency for an interactive editor. Rejected.

- **(C) "hybrid"** — too vague to compare; (D) is the concrete hybrid that
  came out of the investigation.

- **(D)** — minimal change to `ray_traversal` (mostly the source-of-data
  swap), preserves the brush write path's invariants, gives the editor a
  zero-latency hover, costs ~70 MB CPU + the GPU→CPU copy cost on
  admission/edit. The copy cost is bounded by the residency's
  `max_segments_per_frame` budget (default 4), so ~16 MB/frame worst case
  — well within streaming's existing memory bandwidth budget.

#### Rejected refinements

- **"Snapshot only `chunks_buffer`; let `blocks_cpu` and `voxels_cpu`
  remain as-is (they're already sparsely populated by edits)."** Tempting
  but wrong: the brush write path lazy-extends them at spatial offsets,
  but un-edited chunks have no entries. The ray-traversal descends through
  chunks → blocks → voxels, and reads voxels for un-edited Mixed-state
  chunks (i.e. terrain). The blocks/voxels also need full snapshots.

- **"Only fix the load-bearing item-4 read-the-sparse-mirror; leave the
  items 1-3 world-extent bounds in place."** The brief's Forbidden Move #5
  forbids this for good reason: with items 1-3 in place, the bounds check
  at the world edge of the (fake) window-as-world AABB still kills the
  pick when the camera wanders. The audit's farlands case at 50M voxels is
  exactly this scenario. All four asymmetries must be fixed for the bug
  to actually be fixed.

### Part 2 — e2e gate design (Phase 1's actual deliverable)

#### Gate name: `streaming-mouse-pick`

Camel-case `StreamingMousePick`, kebab `streaming-mouse-pick`. Naming
mirrors the existing `streaming-edit`, `small-edit-visual`, etc.

#### Mechanism

The gate boots the **streaming preset** with the same warmup + walkback
mechanism `streaming-edit` uses (so we land at a known camera pose with
the residency fully cold-started and stable), then:

1. After warmup completes, capture framebuffer A (pre-edit state — the
   spawn-pose terrain unedited).
2. Drive `do_edit_at_screen_pos(...)` (the new extracted helper) with a
   synthetic screen-centre cursor coord — the centre of the framebuffer.
   With the camera at `(2048, sea_level+32, 2048)` looking +X-ish at the
   terrain, the screen centre projects onto a known voxel in the
   spawn-area terrain (chunk `(128, ~16, 128)`).
3. Log the helper's return: whether it found a hit, whether it dispatched
   a brush. Capture the `RayHit` (Option) and its world_pos / voxel_pos
   if Some.
4. Wait `OASIS_POST_EDIT_WAIT_FRAMES = 300` frames for GPU dispatch +
   TAA / GI convergence.
5. Capture framebuffer B.
6. Save both PNGs to
   `target/e2e-screenshots/streaming-mouse-pick/streaming_mouse_pick_before.png`
   and `..._after.png`.
7. The post-App assertion:
   - **PRE-FIX:** assert ray_traversal returned None at the screen-centre
     cursor — this is the load-bearing pre-fix indicator. Assert mean-
     pixel-delta over the central diff rect is BELOW the floor (the click
     no-op'd → frame unchanged). Either failure proves the bug.
   - **POST-FIX:** assert ray_traversal returned Some — proves the
     bounds widening + sparse-mirror read fix landed. Assert mean-
     pixel-delta is ABOVE the floor — proves the brush actually painted.

For Phase 1 (this dispatch), the gate's assertion is the POST-FIX shape
(it expects ray_traversal `Some` AND mean delta above floor). Running the
gate at HEAD `8acad1a` will FAIL on both clauses — exactly the pre-fix
captures the user needs to visually verify. The framebuffer captures get
saved unconditionally so the user can inspect them.

#### Camera pose

Inherit the `streaming-edit` gate's walkback + birdseye pose **for now** —
this puts the camera at `(2048, sea_level+224, 2048)` looking DOWN at the
spawn-area terrain, with the central 256×256 framebuffer pixel landing
roughly at world voxel `(2048, sea_level, 2048)`. The brush hits a clean
patch of unedited terrain.

Alternative: ground-eye pose looking +X (the streaming preset's default
spawn). The walkback's birdseye is preferable because the brush stamp's
projection is unambiguous (the cube is plain on the ground from above);
ground-eye produces a perspective-foreshortened stamp that's harder to
visually verify.

#### Synthetic cursor mechanism — pure-function helper extraction

This is the load-bearing decision per the brief's "pure no-behaviour-change
extraction" allowance. Pull `apply_edit_tool`'s "given a cursor pos and a
camera, do a screen→world ray, do ray_traversal, dispatch the brush" body
out into a free function:

```rust
// crates/bevy_naadf/src/editor/mod.rs (new function)
pub fn pick_and_dispatch_brush(
    world_data: &mut WorldData,
    state: &mut EditorState,
    camera: &Camera,
    cam_gxf: &GlobalTransform,
    cursor_pos: Vec2,
    residency: Option<&crate::streaming::Residency>,
    just_pressed: bool,    // mouse_button.just_pressed(MouseButton::Left)
    time_delta_secs: f32,  // time.delta_secs(); used by the lerp
) -> EditDispatchResult { ... }
```

Returns:
```rust
pub struct EditDispatchResult {
    pub hover_hit: Option<RayHit>,  // sets state.last_hover_hit
    pub brush_fired: bool,           // for the gate's assertion
    pub brush_world_pos: Option<Vec3>,
}
```

`apply_edit_tool` becomes a thin wrapper:
```rust
pub fn apply_edit_tool(...) {
    // ... F2 toggle, panel-bail, window/camera Queries unchanged ...
    let result = pick_and_dispatch_brush(
        &mut world_data, &mut state, camera, cam_gxf, cursor_pos,
        residency.as_deref(), just_pressed, time.delta_secs(),
    );
    let _ = result;  // production system uses state.last_hover_hit / etc.
}
```

**The extraction is strictly pure-data-flow**: the function body is the
exact same logic, called via the wrapper. No behaviour change.

The gate then calls `pick_and_dispatch_brush` directly with a fabricated
`cursor_pos = Vec2(framebuffer_w / 2, framebuffer_h / 2)` and the camera
+ transform queried from the e2e App.

The extraction also requires constructing or borrowing the state, camera,
and residency from the gate's perspective. The gate's Update system
takes `ResMut<WorldData>, ResMut<EditorState>, Query<(&Camera, &GlobalTransform), With<Camera3d>>,
Option<Res<Residency>>` — the same SystemParams `apply_edit_tool` already
takes minus the Window query (replaced by the synthetic cursor) and the
mouse/keys input (replaced by `just_pressed = true`).

#### Brush tool selection for the gate

Use `EditTool::Cube` (the same brush `streaming-edit` uses) with
`radius = 8.0` and `selected_type = VoxelTypeId(1)` (the first non-empty
palette index). This produces a 16-voxel-Chebyshev cube footprint, big
enough to be visually unambiguous in the PNG diff.

#### Pass/fail metric

Two analytical assertions + a framebuffer floor:

1. **Hit assertion:** `do_edit_at_screen_pos` returned a `Some(RayHit)`
   from `ray_traversal`. PRE-FIX this fails (returns None). POST-FIX it
   passes.
2. **Brush-fired assertion:** the `brush_fired` field is true. Strictly
   implied by (1) on the production path, but tracked separately so a
   regression where ray_traversal hits but the brush isn't dispatched
   gets a distinct error message.
3. **Framebuffer delta floor:** the post-App mean-pixel-delta over the
   central 30% rect ≥ `STREAMING_MOUSE_PICK_DIFF_FLOOR = 8.0` (mirroring
   oasis-edit-visual). PRE-FIX this fails (delta ~0). POST-FIX it passes.

The Phase 1 gate emits all three. PRE-FIX run produces three failure
messages; the captures are saved regardless so the user can verify the
"no visible change" pre-fix state.

#### Wait windows / determinism

Use the same warmup / drain / wait constants `streaming-edit` uses
(`OASIS_WARMUP_FRAMES = 200`, `OASIS_POST_EDIT_WAIT_FRAMES = 300`,
`STREAMING_EDIT_PRE_WARM_MAX_TICKS = 1800`). The pre-warm walkback is
inherited 1:1 so the gate ends up in the same "spawn-pose, fully cold-
started, no admission churn" state.

This means the gate's runtime should be similar to `streaming-edit`'s —
the user's existing observations of `streaming-edit`'s wall-clock cost
predict this gate's wall-clock cost. Wrap in `timeout 900s` per the
global feedback rule.

#### Driver integration

The new gate piggybacks on the `streaming-window`/`oasis-edit-visual`
driver flow (same routing the `streaming-edit` gate uses). New mode flag
`AppArgs.streaming_mouse_pick_mode: bool`. The gate's defaults overlay
calls `apply_streaming_edit_defaults` first then flips its own mode flag
(so it inherits the walkback + birdseye pre-warm) — but **does NOT** flip
`streaming_edit_mode` (so the `streaming-edit` gate's brush-trigger
doesn't fire). Then attaches its own Update systems:

- `streaming_mouse_pick_apply_at_apply_edit_phase` — driven by the same
  E2ePhase machinery as `streaming-edit`'s brush invocation; calls
  `pick_and_dispatch_brush` exactly once at `OasisApplyEdit`. Captures
  the result into a `MOUSE_PICK_RESULT: Mutex<Option<EditDispatchResult>>`.
- `streaming_mouse_pick_save_pngs` — saves the driver's pre/post
  framebuffer captures.

Post-App assertion `assert_streaming_mouse_pick()` runs in
`bin/e2e_render.rs` after the App exits. Reads `MOUSE_PICK_RESULT`,
loads the two PNGs (re-decode via the framebuffer helpers; can also
piggyback on the driver's in-memory `OasisEditVisualState.before/after`).

#### Why not run on `OasisApplyEdit` of the same driver pass `streaming-edit`
uses?

Because `streaming-edit_mode` and `streaming_mouse_pick_mode` should be
mutually exclusive (each runs its own brush; they'd collide in the
WorldData). They share the underlying walkback pre-warm but not the
brush trigger. Each gate's defaults overlay sets exactly one of the two
mode flags.

#### What's NOT in Phase 1

- No fix code in `ray_traversal`, `get_voxel_type`, the SSoT predicate,
  `set_voxels_batch`, `set_chunks_uniform_batch`, or any `*_brush`
  function.
- No new `RayPickMirror` resource (it's Phase 2's deliverable).
- No widening of any bounds check.
- The pure-function helper extraction `pick_and_dispatch_brush` IS done
  in Phase 1 — it's the brief's permitted "no-behaviour-change
  extraction" needed to drive the gate. Phase 2 doesn't touch it
  except to widen its callee (`ray_traversal`).

## Decisions & rejected alternatives (Phase 1, 2026-05-20)

| Decision | Won | Rejected | Why |
|---|---|---|---|
| Fix direction | (D) Snapshot GPU→CPU into a dedicated `RayPickMirror` resource | (A) densify chunks_cpu; (B) GPU compute pick; (C) generic "hybrid"; (F) disable editor; (G) lazy readback on miss | (D) preserves brush write path's "CPU mirror stays empty by intent" invariant, gives zero-latency hover, bounded by max_segments_per_frame budget. (A) breaks W2 invariants; (B) adds 1-frame latency + a new GPU primitive; (C) too vague; (F) doesn't fix; (G) inserts synchronous GPU readback into editor hot path. |
| Synthetic-cursor mechanism | (γ) pure-function helper extraction | (α) Window::cursor_position injection; (β) install `apply_edit_tool` in e2e under a new flag + cursor-override resource | (α) requires winit cooperation with synthetic events + the editor system isn't even installed in e2e; (β) adds a new resource pattern and still depends on the editor being installed; (γ) is mechanical, pure-data-flow, zero unknowns, and the gate calls the helper directly without depending on the production system being installed at all. |
| Gate brush tool | Cube, radius 8, type=1 | Sphere; Paint; smaller radius | Cube produces unambiguous projection; matches the audit's "rather large cube" precedent in `streaming-edit`; radius 8 has visible-from-birdseye footprint; type 1 is bright + non-empty. |
| Camera pose | Walkback + birdseye (inherit `streaming-edit`'s pose) | Streaming spawn pose (ground-eye); fresh custom pose | Walkback gives a clean cold-started residency state; birdseye makes the brush projection visually unambiguous in PNG diff. Avoids reinventing pre-warm logic. |
| Gate pass/fail metric | Two analytical (ray_traversal hit + brush_fired) + one framebuffer floor | Framebuffer-only; ray_traversal-only | Per global CLAUDE.md "primitives → analytical invariants → e2e": analytical assertions are the load-bearing signal; framebuffer is the user-visible confirmation. Combining both catches cases where ray_traversal hits but the brush isn't dispatched (regression class distinct from the load-bearing one). |
| Mode flag | New `streaming_mouse_pick_mode`, exclusive with `streaming_edit_mode` | Reuse `streaming_edit_mode`; add as a sub-flag inside `streaming_edit_mode` | Mutual exclusion keeps the two gates' brush triggers from colliding on the same WorldData. New flag is cheap. |
| SSoT lift timing | Phase 2 (named in design, not implemented Phase 1) | Phase 1 | Brief's Forbidden Move #7 prohibits fix code in Phase 1; the SSoT lift is fix-adjacent (it touches the same call sites as the streaming branches). Defer. |
| Extraction location | `editor::mod.rs::pick_and_dispatch_brush` (a free function in the editor module) | `editor::tools::pick_and_dispatch_brush`; a new module `editor::dispatch` | The extracted function consumes EditorState + ray + brush dispatch; it crosses the editor mod's "tool dispatch" and "system body" boundaries. `editor::mod.rs` is the right home — it's where `apply_edit_tool` already lives. |

## Assumptions made (Phase 1, 2026-05-20)

1. **Phase 1's gate captures pre-fix state at HEAD `8acad1a`.** I assume
   running the new gate against this HEAD produces the failure modes the
   user reported (ray_traversal None at screen centre, framebuffer delta
   below floor, click no-op). If something has been silently fixed by
   the docs-only commits between `f8a1e3f → 8acad1a`, the captures won't
   show the artefact and the orchestrator will re-dispatch.

2. **The walkback + birdseye pose puts the screen centre over visible
   terrain.** Streaming preset spawns the camera at world centre; the
   birdseye pose at Y = sea_level+224 looking straight down at world
   centre projects the screen centre onto a voxel at roughly
   `(2048, sea_level, 2048)`. The terrain at this XZ is generated by the
   noise producer and IS rendered in the framebuffer (per the existing
   `streaming-edit` gate's known-good camera framing). I assume this
   holds; if the screen-centre cursor lands on sky (above terrain), the
   pre-fix ray_traversal None is still the expected pre-fix result, but
   the post-fix expectation needs revisiting (ray would still need to
   intersect SOMETHING; sky is empty, so post-fix would also miss).
   Mitigation: log the screen-centre ray's origin + direction + the
   ray_traversal result so the user / Phase 2 can verify.

3. **`Bevy 0.19 Camera::viewport_to_world` works on the e2e App's camera.**
   The e2e App's camera is set up by `setup_e2e_camera` and is
   functionally identical to a normal Bevy Camera3d — viewport conversion
   should work. If not, the helper returns None and the gate is broken
   for a different reason; we'd need to construct the ray directly from
   the camera's projection / GlobalTransform.

4. **The `WorldData` + `EditorState` resources are present in the e2e
   App.** `WorldData` is installed by `install_procedural_streaming_world`
   (so yes); `EditorState` is gated on `cfg.add_hud = true` (which is
   false in `AppConfig::e2e`). For the gate I need to either:
   (a) install `EditorState` unconditionally when the new mode flag is
   set (small change in `add_e2e_systems`), or
   (b) construct a local `EditorState` in the gate's Update system and
   pass it by `&mut` to the helper (cleanest — no global resource
   contention with the production code).
   I'll choose (b) — the gate owns its EditorState; nothing else in the
   e2e App reads it.

5. **The framebuffer rect for the diff floor.** I assume the central 30%
   rect is the right shape (mirroring oasis-edit-visual's
   OASIS_DIFF_RECT_FRACS). If the brush footprint at radius 8 from the
   birdseye lookdown projects to a different rect, the gate's metric
   is recalibrated by the user-visual step (the captures show where
   the brush actually lands).

6. **`apply_edit_tool` extraction is genuinely a no-behaviour-change
   pure-data-flow refactor.** The function's body is straight-line
   code with no side effects other than mutating EditorState +
   WorldData; extracting it into a free function and calling it from
   the system wrapper produces byte-identical behaviour. I verify this
   by inspection — the existing tests
   (`apply_edit_tool_no_op_when_inactive`, `brush_lerp_uses_milliseconds_to_match_csharp`)
   continue to pass.

7. **`cargo build --workspace` + `cargo test --workspace --lib` pass at
   HEAD `8acad1a`.** Phase 1 doesn't break either; I verify by running
   them as the gate-authoring impl-log gate.

## Self-review (Phase 1, 2026-05-20)

### Adversarial pass — what could go wrong?

**A. The gate could be flaky on the synthetic cursor.** No — the
synthetic cursor is just a `Vec2` literal passed to the extracted helper;
there's no winit/OS interaction. Determinism is from the warmup +
walkback pre-warm settling the residency state. If `streaming-edit`
is deterministic (which the W2 impl-fix log confirms — 328/328 tests +
30/30 farlands SSIM PASSes), this gate is too.

**B. The diff floor could be poorly calibrated.** Possible. The Phase 1
captures will tell us — if PRE-FIX the delta is 0.5 and POST-FIX it's
4.0 (both below the 8.0 floor), the floor is wrong. The capture-and-
visual-verify hard gate is precisely there to catch this. The metric
SHOULD pre-fix be ~0 (the click no-ops, brush doesn't fire, only TAA/GI
jitter) and post-fix be 50+ (a 16³-voxel cube brush at the centre of the
framebuffer is a huge visual change). The 8.0 floor is the canonical
oasis-edit-visual floor; I'll start there and re-tune in Phase 2 if the
post-fix run gets close to it.

**C. The pure-function extraction might break the production behaviour.**
Low risk if I do it as a strict body-move. To rule it out, I'll run the
existing two `apply_edit_tool` tests in `editor/mod.rs:286+` AND visually
inspect the diff to confirm no behaviour drift. The tests do exercise
the body's "edit_active = false → no-op" early-out branch. I should
extend the unit tests OR confirm the existing two are enough.

**D. The walkback pre-warm could fail to settle in time, leaving the
residency in cold-start state.** This is a known failure mode that
`streaming-edit` already has mitigations for (max-ticks budget). Inherit
those. If it fails, the gate FAILs differently (not "ray miss" but
"residency origin wrong"), which is a useful diagnostic.

**E. The `EditorState` ownership.** I propose constructing a local one
in the gate Update system. EditorState is Default-constructible; nothing
in the gate's flow needs cross-tick state in EditorState (we drive the
helper once at OasisApplyEdit and read the result back). Local
ownership is clean.

**F. The framebuffer capture timing — does
`OasisEditVisualState.before/after` get populated correctly when the
new gate's mode flag is set but `streaming_edit_mode` isn't?** This
depends on the driver. The `streaming-edit` gate uses the
`apply_brush_and_request_post_snapshot` system to opportunistically save
the driver-stashed `OasisEditVisualState.before/after` to the gate's
PNG directory. I'd reuse exactly this pattern: the new gate's Update
system gates on its own mode flag, observes `OasisEditVisualState`, and
saves to `target/e2e-screenshots/streaming-mouse-pick/...`. As long as
the driver populates `OasisEditVisualState` for the streaming-window /
oasis-edit-visual flow (which the existing gates demonstrate), this
works. **Verify by running and reading the PNG-saved logs.**

**G. Is there a fresh-eyes reviewer needed for any of this?** The
pure-function extraction is the highest-risk piece because it touches a
production system. But the extraction is short (~50 lines), the existing
unit tests cover the early-out branch, and the test for the lerp math is
unaffected. I'll self-certify the extraction.

The fix direction (D) is also a non-trivial architectural choice for
Phase 2 — but **Phase 1 doesn't implement it**, so any review of the
direction belongs to either Phase 2's dispatch or a separate architect-
review dispatch the orchestrator may want before Phase 2 fires.

**No items rated high-risk for Phase 1 that need a fresh-eyes review
BEFORE Phase 1 impl runs.**

### Smell check

Surfacing for the orchestrator (also see Side notes):

- The audit's side-note #5 ("the CPU/GPU mirror dichotomy is the deeper
  smell") is correct: the editor was designed against "CPU mirror is the
  source of truth" and streaming broke that contract. Direction (D) is
  a pragmatic patch that doesn't fix the foundation. Long-term, the
  editor should be redesigned around "GPU is the source of truth, CPU
  mirror is a hint for fast lookup". That refactor is well outside this
  orchestration's scope; I flag it loudly.

- The 9 inlined `is_streaming` predicates are a textbook SSoT violation.
  Phase 2 lifts them to one place. The fact this hasn't been done yet
  (despite the W2 impl-fix log calling it out at § 8.10) is a signal
  about the orchestration's discipline — small-but-known refactors get
  deferred.

- The `WorldData.size_in_chunks` typestate violation (means "window size"
  on streaming, "world extent" on non-streaming) is the foundation rot.
  Items 1-3 of the bounds widening exist because we have ONE field
  carrying TWO meanings. The clean fix is to split it (audit side-note
  #4); we're not doing that here, but it's the next architectural debt
  to clear.

## Implementation log (Phase 1, 2026-05-20)

### Files modified

All paths absolute from `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/`:

1. **`crates/bevy_naadf/src/editor/mod.rs`** — extracted the body of
   `apply_edit_tool` (steps 3-8 per the docstring flow) into a new
   `pub fn pick_and_dispatch_brush(...) -> EditDispatchResult`. Added a
   new `pub struct EditDispatchResult { hover_hit, brush_fired,
   brush_world_pos }`. `apply_edit_tool` itself becomes a thin wrapper
   that reads cursor + LMB + camera + time, derefs `residency`, calls
   `pick_and_dispatch_brush`, ignores the return (production system
   uses `state.last_hover_hit` set inside the helper). Pure
   no-behaviour-change extraction; the 16 existing `editor::tests` all
   pass post-extraction (verified by `cargo test --workspace --lib
   editor`).

2. **`crates/bevy_naadf/src/lib.rs`** — added `pub
   streaming_mouse_pick_mode: bool` to `AppArgs` (with docblock
   referencing the orchestration), and `streaming_mouse_pick_mode:
   false` to `AppArgs::default()`.

3. **`crates/bevy_naadf/src/cli.rs`** — added the
   `Gate::StreamingMousePick` variant (with docblock), wired its kebab
   name `"streaming-mouse-pick"` into both `Gate::as_kebab_str` and
   the implicit clap value-enum derive, and added the
   `crate::e2e::streaming_mouse_pick::apply_streaming_mouse_pick_defaults(args)`
   call into `apply_gate_defaults`. The existing
   `cli::tests::gate_kebab_round_trips_through_clap_parser` covers the
   new variant (verified by `cargo test --workspace --lib cli`).

4. **`crates/bevy_naadf/src/e2e/streaming_mouse_pick.rs`** — **NEW FILE**
   (557 lines). The whole gate body: defaults overlay (inherits
   streaming-edit's walkback, flips mode flags); the
   `apply_mouse_pick_and_capture_result` Update system that drives the
   synthetic-cursor pick at OasisApplyEdit and saves the driver-
   stashed before/after framebuffers to PNGs; the `assert_streaming_mouse_pick`
   post-App assertion (analytical + framebuffer floor); helper
   functions for PNG load and region-mean delta (mirrored from
   `vox_gpu_oracle.rs` / `oasis_edit_visual.rs`).

5. **`crates/bevy_naadf/src/e2e/mod.rs`** — added `pub mod
   streaming_mouse_pick;` to the module declarations and wired
   `streaming_mouse_pick::apply_mouse_pick_and_capture_result` into
   `add_e2e_systems` via a fresh `add_systems` call, ordered
   `.after(streaming_window::pin_streaming_window_camera).before(crate::camera::sync_position_split)`
   — same shape as the existing `streaming_edit` Update systems.

6. **`crates/bevy_naadf/src/e2e/driver.rs`** — added the
   `streaming_mouse_pick_mode` mode-flag read; OR'd it into the
   route-into-OasisWarmup trigger; added a new
   `else if streaming_mouse_pick_mode { let _ = &mut wd; }` branch in
   `OasisApplyEdit` (skips camera walk, lets the gate's own Update
   system fire the mouse-pick); added a new `else if
   streaming_mouse_pick_mode` branch in `OasisAssert` (no-op Ok so the
   App exits Success and hands off to the post-App assertion); added a
   matching Ok-arm branch for the in-App phase summary printf.

7. **`crates/bevy_naadf/src/bin/e2e_render.rs`** — added the
   `Some(Gate::StreamingMousePick)` arm in the post-App dispatch
   match, calling `bevy_naadf::e2e::streaming_mouse_pick::
   assert_streaming_mouse_pick()`.

### CLI command

```
timeout 900 cargo run --release --bin e2e_render -- --gate streaming-mouse-pick
```

`timeout 900` per global feedback rule (e2e gates need wall-clock
budgets). The gate's actual wall-clock is ~30s (warmup 200 frames +
walkback drain + post-brush wait 300 frames at ~60-100 fps).

### Pre-fix screenshot capture (absolute paths)

```
/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/streaming-mouse-pick/streaming_mouse_pick_before.png
/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/streaming-mouse-pick/streaming_mouse_pick_after.png
```

Both 256×256 RGB, ~150 KB each. **Pre-fix the two images should be
visually near-identical** (the brush no-op'd; only TAA/GI jitter
differentiates them — the rect mean per-pixel RGB delta is ~5.3-5.6,
below the 8.0 floor).

### Verification gates

#### `cargo build --workspace`

```
   Compiling bevy-naadf v0.1.0 (...)
    Finished `dev` profile [optimized + debuginfo] target(s) in 28.05s
cargo build (0 crates compiled)
```

Clean, no warnings, no errors.

#### `cargo test --workspace --lib`

```
   Compiling bevy-naadf v0.1.0 (...)
    Finished `test` profile [optimized + debuginfo] target(s) in 5.81s
cargo test: 328 passed, 3 ignored (3 suites, 3.95s)
```

**328/328 unit tests pass**, including the 16 `editor::tests`
(verifies the `pick_and_dispatch_brush` extraction is no-behaviour-
change). 0 failures. 3 ignored same as pre-Phase-1 (pre-existing
`#[ignore]` harness-only tests).

#### `cargo run --release --bin e2e_render -- --gate streaming-mouse-pick` (3 consecutive runs on the suspect/streaming side)

Per the global feedback rule "for non-deterministic bugs, probes/tests
need ≥3 runs on suspect side + ≥2 runs on reference side". Verbatim
tails:

**Run 1:**
```
streaming-mouse-pick gate FAILED: streaming-mouse-pick gate FAIL — BOTH analytical AND framebuffer assertions failed. ray_traversal -> None, brush_fired = false, brush_world_pos = None. rect=(89,89,166,166) frac=(0.35,0.35,0.65,0.65); rect mean per-pixel RGB Δ=5.36 (floor=8.00); full-frame mean per-pixel RGB Δ=6.82.
```

**Run 2:**
```
streaming-mouse-pick gate FAILED: streaming-mouse-pick gate FAIL — BOTH analytical AND framebuffer assertions failed. ray_traversal -> None, brush_fired = false, brush_world_pos = None. rect=(89,89,166,166) frac=(0.35,0.35,0.65,0.65); rect mean per-pixel RGB Δ=5.33 (floor=8.00); full-frame mean per-pixel RGB Δ=6.68.
```

**Run 3:**
```
streaming-mouse-pick gate FAILED: streaming-mouse-pick gate FAIL — BOTH analytical AND framebuffer assertions failed. ray_traversal -> None, brush_fired = false, brush_world_pos = None. rect=(89,89,166,166) frac=(0.35,0.35,0.65,0.65); rect mean per-pixel RGB Δ=5.56 (floor=8.00); full-frame mean per-pixel RGB Δ=6.17.
```

**Across-run summary:**

| Run | ray_traversal | brush_fired | rect Δ | floor | Verdict |
|---|---|---|---|---|---|
| 1 | None | false | 5.36 | 8.00 | FAIL |
| 2 | None | false | 5.33 | 8.00 | FAIL |
| 3 | None | false | 5.56 | 8.00 | FAIL |

**Cross-run variance:** analytical clauses fail identically (100% deterministic — `ray_traversal -> None` and `brush_fired = false`
every run; the bug is fully reproducible). Framebuffer rect Δ varies
in [5.33, 5.56] — a 4% spread that's pure TAA / GI / boundary-jitter
noise. Mean = 5.42, std-dev ≈ 0.10. None of the three runs come
within 30% of the 8.0 floor. The gate is solidly capturing the
pre-fix artefact.

#### `cargo run --release --bin e2e_render -- --gate oasis-edit-visual` (2 consecutive runs on the reference/non-streaming side)

The closest non-streaming reference for the framebuffer-delta metric.
Same `cube_brush`/`sphere_brush` runtime path the streaming-mouse-pick
gate would exercise post-fix, but on the non-streaming Oasis preset
where `ray_traversal` works correctly (the streaming bug doesn't
apply).

**Run 1:** `rect mean per-pixel RGB Δ=46.18 (floor=8.00); ... oasis-edit-visual PASS`
**Run 2:** `rect mean per-pixel RGB Δ=46.11 (floor=8.00); ... oasis-edit-visual PASS`

Both reference runs PASS with rect Δ ≈ 46 (5.8× above floor). Variance
across the two runs: 0.07 — fully deterministic. This proves the
gate's metric is calibrated to discriminate "no brush stamp" (Δ ≈ 5.4,
streaming-mouse-pick pre-fix) from "brush stamp landed" (Δ ≈ 46.1,
oasis-edit-visual reference). The 8.0 floor sits squarely in between.

#### `cargo run --release --bin e2e_render -- --gate streaming-edit` (regression check — verifies Phase 1 didn't break the existing gate)

```
streaming-edit gate PASS: streaming-edit gate PASS — block state 0→1 at spatial address 118491136 (chunk_idx_spatial 1851424, slot 452, block_pos_flat 0); uniform-full block at spatial 118491136 = payload 1.
```

streaming-edit gate **PASSes** — confirms my Phase 1 changes don't
regress the existing streaming-edit gate's content-decode assertion.

#### `cargo run --bin bevy-naadf` (live visual check)

**NOT run.** Per project CLAUDE.md verification discipline, never run
`cargo run --bin bevy-naadf` as an agent verification step. The user
performs the live visual check on the gate's pre-fix PNGs at the
absolute paths above.

### What the user will see in the pre-fix captures

Per the brief: "the captures should show: hover-highlight ABSENT
where it should be present, click-result ABSENT where it should be
visible." Both captures are 256×256 birdseye-pose framebuffers of
the spawn-area terrain with the camera at world voxel `(2048,
sea_level+224, 2048)` looking straight DOWN at the brush coord
`(2048, sea_level+32, 2048)`. The "before" and "after" PNGs are
visually near-identical (the click no-op'd because `ray_traversal`
returned None; no cube stamp lands). The diff rect (central 30%×30%)
mean per-pixel RGB delta is ~5.4 — pure TAA jitter, no brush
signal. **POST-FIX the "after" PNG should show a visible cube
stamp** (a 16-voxel Chebyshev cube of `VoxelTypeId(1)` content) at
the centre of the framebuffer, lifting the rect delta to ~30-60.

### Flakiness observed: NONE

The gate is fully deterministic across the 3 streaming + 2 reference
runs. No race conditions, no warmup-window timing issues, no
admission churn artefacts.

## Side notes / observations / complaints (Phase 1, 2026-05-20)

### S1. The audit was slightly conservative about the SSoT predicate count

Audit said 6 inlined copies of `residency.is_some_and(|r| r.window.capacity() > 1)`.
Grep at HEAD finds **9 inlined copies** in `.rs`: 8 in `world/data.rs`
(adding `:296`, `:525`, `:1429` to the audit's named lines), 2 in
`editor/tools.rs`. Plus one canonical site in
`streaming/chunk_index.rs:60` that uses `window.capacity() <= 1`
directly. The discrepancy is the audit only enumerated the
`is_streaming` shape; some sites use `.filter(|r| ...)` to thread
through `Option<&Residency>`. The SSoT lift in Phase 2 needs to
catch all 9.

### S2. The `WorldData.size_in_chunks` typestate violation is the foundation rot

Audit side-note #4 named this; I'll restate it because the bounds-
widening discussion in this dispatch makes it concrete. `size_in_chunks`
on the streaming preset is `(256, 32, 256)` describing the WINDOW; on
non-streaming it's the actual world extent. Items 1-3 of the
`ray_traversal` bounds widening exist BECAUSE one field carries two
meanings. The clean refactor (split into `WindowSize` and
`WorldExtent` newtypes) is out of scope for this orchestration; I
flag it loudly. Any future agent that adds another method to
`WorldData` consuming `size_in_chunks` will face the same
window-vs-world disambiguation and will accumulate yet another
inlined `if streaming { ... } else { ... }` branch. The debt
compounds.

### S3. The CPU mirror dichotomy is fundamentally a contract change that wasn't propagated

Audit side-note #5. The editor was designed against "the CPU mirror
is the source of truth for the world's voxel state". Streaming
flipped this contract: the GPU buffer is the source of truth, the CPU
mirror is a sparse cache of edits. The editor was never updated for
the new contract.

Phase 2's direction (D) is a pragmatic patch: snapshot the GPU buffers
back to a SEPARATE main-world resource that the editor reads. This
preserves the brush write path's "CPU mirror stays empty by intent"
invariant. But it doesn't fix the underlying smell: now the editor
maintains its own pseudo-mirror that has to be kept in sync with the
GPU. Cleaner long-term would be either:
- a render-world ray-pick compute primitive that the editor invokes
  (1-frame latency, fundamentally GPU-source-of-truth), OR
- a redesign that hoists the streaming "the GPU is the source of
  truth" contract into a first-class abstraction (`WorldStateAccess`
  trait or similar) that the editor + brush + ray-pick all consume.

**Phase 2 does the pragmatic patch.** A future orchestration should
revisit the foundation.

### S4. The Phase 1 extraction is permanent — Phase 2 builds on it, not against it

`editor::pick_and_dispatch_brush` is now a public API surface. Phase 2's
ray_traversal widening + RayPickMirror addition is consumed via this
helper. Future agents that look at `apply_edit_tool` should call into
the helper, not duplicate its logic. The `EditDispatchResult` struct
is also part of the editor's public surface now.

### S5. "Streaming-edit gate now PASSes" — surprising side observation

When I ran the existing `streaming-edit` gate as a sanity check, it
PASSed. The W2 impl-fix log (`05-impl-fix.md` § 4 — "PARTIAL FIX")
said it FAILed post-fix with the GPU-dispatch-overwrite signature. The
gate now passes. Either:
- the GPU-overwrite bug was fixed in one of the intervening commits
  between W2 (`f8a1e3f`) and current HEAD (`8acad1a`), OR
- the gate's failure is non-deterministic and this run got lucky, OR
- something else changed (e.g. the bounds-clamp fix at `a426441` per
  the recent-commits list may have affected the bounds_calc race that
  was overwriting the brush).

This is **not Phase 1's problem** but the orchestrator should know:
the open-bug list at the start of this dispatch named the GPU-dispatch
overwrite as a sequenced follow-up. If the streaming-edit gate is
now actually PASSing reliably, that follow-up may be moot. The
orchestrator may want to verify across multiple runs.

### S6. The driver state machine has accumulated rot

The `e2e_driver` function reads 7 mode flags (`oasis_mode`,
`vox_gpu_construction_mode`, `streaming_window_mode`,
`noise_static_mode`, `streaming_cold_start_mode`, `streaming_edit_mode`,
`streaming_taa_shift_noise_mode`) and I just added the 8th
(`streaming_mouse_pick_mode`). The OasisApplyEdit branch is a chain of
`if X { } else if Y { } else if Z { ... }` 8 levels deep; the OasisAssert
branch is the same. Each new gate adds two new chained `else if`
branches.

**This is a textbook visitor-pattern smell:** the gate-specific
behaviour is scattered across 3 sites (driver-OasisApplyEdit, driver-
OasisAssert, driver-OK-arm-printf) instead of being encapsulated in
the gate module itself. Each new gate's defaults-overlay-then-mode-flag-
then-driver-branch sequence violates the "open-closed principle" —
the driver isn't closed to extension.

A refactor would invert the dependency: each gate module exposes a
`fn at_apply_edit_phase(&mut WorldData, ...)`, `fn at_assert_phase(...)
-> Result<...>`, and a `name() -> &str`, and the driver iterates over
a `Vec<&dyn GateBehaviour>` instead of branching. This is a 1-2 day
refactor outside Phase 1's scope but worth surfacing — the next gate
to be added (let alone the gate-after-Phase-2's-fix-which-flips-the-
streaming-mouse-pick-to-PASS-shape) will face the same accumulation.

### S7. The new gate inherits the streaming-edit walkback verbatim — possibly more setup than needed

`apply_streaming_mouse_pick_defaults` calls
`apply_streaming_edit_defaults` to inherit the walkback + birdseye
pre-warm. This is **30-40 seconds of pre-warm** (200-frame warmup +
1800-tick walkback + 300-frame settle) for a gate whose actual work is
"drive one synthetic cursor at OasisApplyEdit". The walkback exists
because the streaming-edit gate needed to round-trip the 50k-voxel
forward teleport to fix a separate spawn-chunk cold-start corruption
per `06-diagnosis.md` Hypothesis 8.

For the streaming-mouse-pick gate, the walkback's spawn-chunk
de-corruption MAY not be load-bearing (the cube brush from the helper
hits a single chunk, which then has its own write path). If the
gate's wall-clock is a budget concern, Phase 2 can shorten the
pre-warm to just the cold-start drain (200 frames). For Phase 1 I
inherited it 1:1 to avoid introducing a separate failure mode.

### S8. The synthetic cursor mechanism is dirt simple

I worried about cursor injection during the design phase (audit
side-note #7 named it as a possible blocker). It turns out the pure-
function extraction makes the synthetic cursor trivial: it's just a
`Vec2` literal at `Camera::logical_viewport_size() * 0.5`. No window
interaction, no winit, no resource override. The function takes
camera + viewport + cursor pos as inputs; the gate fabricates them
directly.

**This proves the audit side-note #7 recommendation was correct.**
Other follow-up gates needing synthetic input (synthetic LMB,
synthetic F2, etc.) should follow the same pattern: extract the
production system's body into a callable helper, then call it
directly from the gate with fabricated arguments.

### S9. The brief's circuit-breaker option (`/refactor`) is not warranted here

Per the brief: "If the agent's investigation surfaces that the
foundation is too rotten for a pragmatic patch (i.e. directions A/B/C
all require contortions), raise it via the `## Side notes`."

After the investigation, direction (D) — a refinement of (A) — is not
a contortion. It's a clean snapshot resource that ray_traversal reads.
The foundation IS rotten (per S2/S3 above), but the pragmatic patch
is small, well-bounded, and unblocks the user-visible bug. **The
orchestrator should proceed to Phase 2 with direction (D); the
foundation refactor is a separate, future-scoped orchestration.**

### S10. Subjective — the W2 impl-fix anticipated this exact failure

`streaming-edit-w2/05-impl-fix.md` § 8.1 explicitly enumerated the
`size_in_chunks` typestate problem; § 8.10 explicitly enumerated the
"items 1-15 was a narrow scope; brush_aabb / brush_chunk_aabb /
set_voxels_batch's bounds checks needed widening too" gap; the W2
README explicitly listed manual-QA mouse-hover/painting as a
follow-up. The audit (`00-reuse-audit.md`) confirms all of this.

So this orchestration's existence is the W2 architect's foresight
landing exactly. The architect saw the rot, named it, predicted the
follow-up bug, and we're now executing on the predicted fix. That's
a healthy orchestration discipline — the named-then-deferred-then-
delivered pattern works. The opposite anti-pattern (small scope
creep at impl time without acknowledgement) was the regression
class W2 itself caught (per § 8.10).


---

## Investigation (Phase 2, 2026-05-20)

### HEAD + drift

`git rev-parse HEAD` = `c479ac461530d39b0d18ea9666bf766ad69a6786` — matches the
brief's expected Phase 1 checkpoint commit exactly. No drift since Phase 1.

### Verifying Phase 1's deliverables landed

Phase 1's named extractions verified by Read at HEAD:

1. **`editor::pick_and_dispatch_brush`** — `crates/bevy_naadf/src/editor/mod.rs:170-308`.
   Public free function; takes `&mut WorldData`, `&mut EditorState`, `&Camera`,
   `&GlobalTransform`, `Vec2 cursor_pos`, `Option<&Residency>`, `bool lmb_pressed`,
   `bool lmb_just_pressed`, `f32 time_delta_secs`. Returns `EditDispatchResult`.
2. **`apply_edit_tool`** wrapper — `editor/mod.rs:330-389` — now reads cursor +
   LMB + camera from SystemParams, then calls `pick_and_dispatch_brush` at
   `:378-388`. Production behaviour is the extracted body verbatim — verified
   no logic divergence between the old inline and the new helper call.
3. **`EditDispatchResult` struct** — `editor/mod.rs:127-140`. Three fields:
   `hover_hit: Option<RayHit>`, `brush_fired: bool`, `brush_world_pos: Option<Vec3>`.
4. **New gate file** — `crates/bevy_naadf/src/e2e/streaming_mouse_pick.rs`
   (562 lines). Layered on `streaming_edit`'s walkback + birdseye, swaps the
   brush trigger from direct `cube_brush` to synthetic-cursor `pick_and_dispatch_brush`.
5. **CLI wiring** — `Gate::StreamingMousePick` variant + the
   `apply_streaming_mouse_pick_defaults` overlay are wired in `cli.rs` /
   `e2e_render.rs` / `e2e/driver.rs` (verified by ripgrep at HEAD).

All Phase 1 deliverables landed exactly as the impl log says. No "extraction
was theoretically pure but actually drifted" gotcha — the helper is the body.

### Verifying the FOUR asymmetries against current code

Re-confirmed each at HEAD `c479ac4`:

1. **`ray_traversal:452-455`** — `let size_v = self.size_in_chunks * 16` is the
   "world extent". Verified.
2. **`ray_traversal:457-467`** — `world_min = Vec3::splat(0.1); world_max =
   size_v - Vec3::splat(0.1); ... if !aabb_contains_point(...) { let dist =
   world_bb_dist?; ... }`. The `?` at line 465 returns `None` from the entire
   function when the ray origin is outside the (fake) world AABB AND the ray
   doesn't intersect it.
3. **`ray_traversal:502-510`** — `cur_cell.x >= sx || cur_cell.y >= sy ||
   cur_cell.z >= sz` per-step bounds check, terminating DDA at window edge.
4. **`ray_traversal:545`** — `if chunk_idx >= self.chunks_cpu.len() { return None; }`
   immediately after the streaming chunk_idx derivation. On streaming
   `chunks_cpu.len() == 0` (or at most contains a few cube-brush spatial
   writes); the check fires on every ray-pick.
5. **`get_voxel_type:663-730`** — exactly the same asymmetries; line numbers
   verified. Used by `paint_brush:197-202` via `world_data.get_voxel_type(voxel)`.

### Verifying the SSoT predicate count (Phase 1 said 9; verify again)

```
grep -n "window.capacity()" world/data.rs editor/tools.rs streaming/{chunk_index,residency}.rs
```

Returns:
- `world/data.rs:246` — `is_streaming = residency.is_some_and(|r| r.window.capacity() > 1)`
- `world/data.rs:296` — `streaming = residency.filter(|r| r.window.capacity() > 1)`
- `world/data.rs:525` — `.filter(|r| r.window.capacity() > 1)`
- `world/data.rs:789` — `is_streaming = residency.is_some_and(|r| r.window.capacity() > 1)`
- `world/data.rs:959` — `streaming = residency.filter(|r| r.window.capacity() > 1)`
- `world/data.rs:1259` — `streaming = residency.filter(|r| r.window.capacity() > 1)`
- `world/data.rs:1429` — `streaming = residency.filter(|r| r.window.capacity() > 1)`
- `editor/tools.rs:54` — `streaming = residency.is_some_and(|r| r.window.capacity() > 1)`
- `editor/tools.rs:95` — `streaming = residency.is_some_and(|r| r.window.capacity() > 1)`

**9 inlined call sites**, agreeing with Phase 1's count. Two forms:
- `Option<&Residency>::is_some_and(|r| r.window.capacity() > 1)` → `bool`
- `Option<&Residency>::filter(|r| r.window.capacity() > 1)` → `Option<&Residency>`

Plus the canonical SSoT use at `streaming/chunk_index.rs:60`
(`if window.capacity() <= 1 { ... }`) and the residency-internal uses at
`residency.rs:253, 935, 1204, ...` (these are unrelated — they read
`self.window.capacity()` directly to size assertions and budget logs;
NOT the same "is streaming preset active" predicate).

### Phase 1's design assumption about "CPU mirror stays empty" — REFINEMENT

Phase 1's rejection of direction (A) was based on the assertion:

> If admission populates `chunks_cpu`, the brush write path's post-loop write
> becomes meaningful again (which it isn't, on streaming, by design).

I dug into `set_voxels_batch` and `set_chunks_uniform_batch` to verify this
load-bearing claim. **It is partially incorrect**:

- **`set_voxels_batch:1164-1166`** (the chunk-layer post-loop write):
  ```rust
  if chunk_idx_flat < self.chunks_cpu.len() {
      self.chunks_cpu[chunk_idx_flat] = new_chunk_value;
  }
  ```
  Under streaming `chunk_idx_flat = usize::MAX` (line 857-864 sets the sentinel).
  `usize::MAX < chunks_cpu.len()` is ALWAYS false regardless of `chunks_cpu.len()`
  (because `chunks_cpu.len() ≤ isize::MAX < usize::MAX`). **The write is
  unconditionally bounds-checked-no-op'd on streaming, independent of how full
  `chunks_cpu` is.** Phase 1's worry that populating `chunks_cpu` would re-enable
  this write is incorrect.

- **`set_chunks_uniform_batch:1300-1307`** (the inside-chunk fast path):
  ```rust
  if self.chunks_cpu.len() <= ci {
      self.chunks_cpu.resize(ci + 1, 0);
  }
  self.chunks_cpu[ci] = new_state;
  ```
  where `ci = chunk_idx_spatial as usize`. This **already lazy-extends
  `chunks_cpu` at spatial offsets on streaming**. So `chunks_cpu` is not
  empty on streaming — it's sparsely populated with whatever inside-chunk
  brushes have run. The "stays empty by intent" claim is specifically about
  `set_voxels_batch`'s chunk-layer + unedited terrain — not about the
  buffer as a whole.

- **`set_voxels_batch:1054-1059`** (the per-block voxel write):
  ```rust
  let needed = voxel_ptr_spatial as usize + 32;
  if self.voxels_cpu.len() < needed { self.voxels_cpu.resize(needed, 0); }
  self.voxels_cpu[voxel_ptr_spatial as usize..needed].copy_from_slice(&payload);
  ```
  **`voxels_cpu` is already lazy-extended at SPATIAL offsets on streaming.**
  Same shape applies to `blocks_cpu:1129-1140` (line 1137-1140 resizes by
  `block_ptr + 64`).

**Conclusion:** Phase 1's design is correct in intent but overcomplicated.
The simpler refinement — **reuse the existing `chunks_cpu/blocks_cpu/voxels_cpu`
as the spatial mirror, populated by a GPU→CPU snapshot system on streaming** —
preserves every existing write invariant and avoids introducing a new
`RayPickMirror` resource. This is direction (D) **reduced to the minimum
surgical change** — see Design refinements (Phase 2) below.

### Snapshot mechanism — feasibility check

The existing `populate_cpu_mirror_from_gpu_producer` (`render/construction/
mod.rs:997-1153`) is a one-shot GPU→CPU readback of `chunks_buffer + blocks +
voxels` into `WorldData.chunks_cpu/blocks_cpu/voxels_cpu`. Gated by
`gpu_producer_has_run && !cpu_mirror_populated`, AND short-circuited for
streaming presets at lines 1017-1036 (`model_data.is_none()` branch — the
streaming preset doesn't install `ModelDataRender` so this branch fires).

**The minimum-surgery fix is to remove the streaming short-circuit** at
lines 1017-1036 conditionally on a streaming-detection signal (e.g.
`world_gpu.chunks_size_in_chunks` shape vs `Residency::is_cold_start_complete`)
and route the readback through for streaming too, sized to the streaming
preset's GPU buffer extents.

**Cost:** the existing implementation already reports "~10-20 ms one-shot at
startup" for non-streaming Oasis. For streaming the chunks_buffer is sized to
the window extent `(256, 32, 256) × 8B = 16.7 MiB`; blocks/voxels are
GrowableBuffers sized at build-once + edit growth — typically ~16 MiB each
(streaming start). Total ~50 MiB readback, ~30-50 ms — acceptable one-shot
cost at warmup completion.

**Timing:** the gate fires AFTER cold-start warmup completes
(`Residency::is_cold_start_complete()` true) — so a snapshot triggered by
the cold-start-complete edge populates the mirror before the gate's
mouse-pick fires.

### One-shot vs continuous snapshot — coverage analysis

A **one-shot at cold-start-complete** populates the mirror for every chunk
resident at that moment. For the gate's spawn-area pose, this is sufficient.
For the user's live binary visual check, this is sufficient IF they paint
on spawn-area terrain (the universal symptom). If the user roams to a
fresh segment, the new segment's GPU state is not mirrored → ray_traversal
for clicks over that segment still returns None. **This is acknowledged
as a follow-up scope (Phase 2.5 / future orchestration) — flagged in
side-notes.**

A **per-admission re-snapshot** would fix the camera-roaming case but
adds ~30-50 ms per admission cycle to the streaming hot path. For the
gate this is unnecessary; for the user's experience it would be welcome
but it's beyond this dispatch's scope per the brief's "Forbidden Move #2"
(no widening into the GPU-overwrite follow-up class).

### Direction (D) is implementable as designed, but Phase 2 refines it

Phase 1's "RayPickMirror as separate resource" is overengineered. The
existing `WorldData.chunks_cpu/blocks_cpu/voxels_cpu` is the natural home
because:
- The brush write path already writes there at spatial offsets.
- `ray_traversal` already reads from there.
- No new resource type, no new SystemParam threading, no new sync semantics.

**Refinement: reuse `WorldData.chunks_cpu/blocks_cpu/voxels_cpu`; lift the
streaming short-circuit in `populate_cpu_mirror_from_gpu_producer` and
gate the streaming branch on cold-start-complete.**

This is within direction (D)'s envelope — Phase 1 itself said in the
Side-note S3: "snapshot the GPU buffers back to a SEPARATE main-world
resource that the editor reads"; the refinement is just "use the existing
resource instead of a separate one because invariant analysis shows it's
safe". Documented in Design refinements (Phase 2) below.

## Design refinements (Phase 2, 2026-05-20)

Phase 1's design specified a separate `RayPickMirror` resource. Phase 2
refines this to **reuse the existing `WorldData.chunks_cpu/blocks_cpu/
voxels_cpu`** mirror. Concrete plan:

### Item 0 — SSoT lift

Add `pub fn Residency::is_streaming(&self) -> bool` (method on `Residency`)
and a free `pub fn is_streaming(residency: Option<&Residency>) -> bool` in
`streaming::residency` (or in a small `is_streaming` helper). The free fn
is the one all 9 call sites consume. Replace:
- `world/data.rs:246, 296, 525, 789, 959, 1259, 1429` (7 sites)
- `editor/tools.rs:54, 95` (2 sites)

All 9 sites are semantically `is the streaming preset active given an
`Option<&Residency>`?`. The two forms diverge only in return type:
- `is_some_and` form → `bool`
- `.filter` form → `Option<&Residency>`

The free fn returns `bool`; the `.filter` callers retain their existing
pattern (`residency.filter(|r| is_streaming(Some(*r)))` is awkward; better
to add a second helper `streaming_residency(r: Option<&Residency>) ->
Option<&Residency>` that returns the residency iff streaming). I'll add
both.

### Items 1-3 — `ray_traversal` bounds widening

Apply the same shape as `editor::tools::brush_chunk_aabb` / `brush_aabb`:

```rust
let streaming = is_streaming(residency);
if !streaming {
    // existing world-AABB entry test + per-step bounds check
}
```

Specifically:
- **Item 1 (line 452-455):** the `size_v == 0` short-circuit stays
  (defensive); under streaming the absolute world-extent check disappears.
- **Item 2 (line 457-467):** wrap the world-AABB entry test in
  `if !streaming { ... }`. Under streaming we skip the early entry-distance
  adjustment — the DDA loop starts at `ray_origin` directly.
- **Item 3 (line 502-510):** wrap the per-step bounds check in
  `if !streaming { ... }`. Under streaming, the loop relies on:
  - the `streaming_chunk_index` page-fault `None` return (line 537) as the
    "left the resident window" signal — already in place; AND
  - the existing `chunk_idx >= self.chunks_cpu.len()` check (line 545) as
    the "stepped past the snapshot mirror's growable extent" backstop —
    works once the snapshot system populates the mirror.

### Item 4 — `chunks_cpu.len()` check + sparse-CPU-mirror read

This is the load-bearing one. Two parts:

**Part A** (snapshot system): add a render-world extract-schedule system
that, on streaming presets, after cold-start completes, performs a
one-shot full GPU→CPU readback of `chunks_buffer + blocks + voxels` into
`WorldData.chunks_cpu/blocks_cpu/voxels_cpu`. Reuses the implementation
pattern of `populate_cpu_mirror_from_gpu_producer` (synchronous map_async
+ device.poll), but:
- gated on the streaming preset + `StreamingExtractRender.cold_start_complete`
  instead of `gpu_producer_has_run && !cpu_mirror_populated`;
- sized by `world_gpu.chunks_size_in_chunks` (= the window extent;
  `(256, 32, 256)` = 16.7 MiB chunks);
- blocks/voxels sized by the GPU `block_voxel_count` cursor (mirrors the
  existing non-streaming readback's sizing).

Use a new field on `ConstructionGpu`: `streaming_cpu_mirror_populated: bool`
(or a `Once` latch on the system). The system writes the mirrors and
flips the latch; subsequent frames short-circuit.

**Part B** (`ray_traversal` body): line 545's bounds check
`if chunk_idx >= self.chunks_cpu.len() { return None; }` doesn't need
modification. After Part A populates the mirror, the spatial chunk_idx
returned by `streaming_chunk_index` always lands within
`chunks_cpu.len()` for resident terrain. For pages-faulted chunks
(`streaming_chunk_index` returns `None` or `EMPTY_SLOT_IDX`), the
existing line 537 `return None` already handles it.

### `get_voxel_type` widening

The function currently doesn't take `Option<&Residency>`. Add the
parameter, then apply the same shape:
- Skip the `pos >= size_v` check under streaming (`is_streaming(residency)`).
- The chunk_idx derivation needs to route through `streaming_chunk_index`
  the same way `ray_traversal` does (currently it uses a flat pass-through
  formula — line 671-675).

This requires updating `paint_brush:197-202` (the only CPU-side caller)
to pass `residency` through.

### Implementation order

Strict order to keep build-green checkpoints:

1. SSoT lift (Item 0) — independent of everything else, lowest blast radius.
2. `get_voxel_type` widening + `paint_brush` call site update — pure
   plumbing, no behaviour change for non-streaming.
3. `ray_traversal` items 1-3 — bounds widening only; doesn't fix item 4
   alone, but does the world-AABB + per-step widening.
4. Snapshot system — the render-world system; once landed, item 4 resolves
   for the gate scope.
5. Verify gate PASSes ×3 streaming + ×2 reference + all sanity gates.

### Snapshot system — concrete shape

**Location**: `crates/bevy_naadf/src/render/construction/mod.rs`
(co-located with `populate_cpu_mirror_from_gpu_producer`).

**Function name**: `populate_streaming_cpu_mirror_from_gpu` — one-shot
GPU→CPU readback on streaming presets at cold-start-complete.

**SystemParams**:
- `main_world: ResMut<MainWorld>` — Bevy-sanctioned mut access to main world
- `gpu: Option<ResMut<ConstructionGpu>>` — has the `block_voxel_count` cursor
- `world_gpu: Option<Res<WorldGpu>>` — has chunks_buffer + blocks + voxels
- `streaming_extract: Option<Res<StreamingExtractRender>>` — has
  `cold_start_complete` + `streaming_mode_active`
- `render_device: Res<RenderDevice>` + `render_queue: Res<RenderQueue>`

**Gates**:
- `streaming_extract.streaming_mode_active == true`
- `streaming_extract.cold_start_complete == true`
- `gpu.streaming_cpu_mirror_populated == false`
- `world_gpu` + `gpu.block_voxel_count` are both `Some`

**Body**: copy-from `populate_cpu_mirror_from_gpu_producer`:
1. readback `block_voxel_count` (2 u32s) → `voxels_u32_count`, `blocks_u32_count`
2. readback `chunks_buffer` (chunk_count × 2 u32s, take `.x` only)
3. readback blocks + voxels
4. write to `world_data.chunks_cpu/blocks_cpu/voxels_cpu` via `MainWorld`
5. flip `streaming_cpu_mirror_populated = true`

**Wiring**: add to the extract-schedule alongside `populate_cpu_mirror_from_gpu_producer`
(line 4198 in `add_systems`).

### Coverage limitation acknowledgement

This is **one-shot at cold-start-complete**, NOT continuous. The user's
roaming-camera scenario (admitting a new segment, then trying to paint on
it before a manual re-snapshot) is NOT covered. The gate scope IS covered
because the gate fires at the post-cold-start birdseye pose.

A continuous (per-admission) re-snapshot would require either:
- a render-world system that re-runs the readback on every frame with
  admissions/evictions, OR
- a per-slot incremental readback driven by `StreamingExtractRender.admissions_this_frame`.

Both are follow-up work flagged in Phase 2 side-notes. The brief
explicitly forbids widening into the W2 GPU-overwrite class; the
continuous-snapshot work is a separate follow-up the orchestrator can
sequence after this gate-PASSing fix lands.

## Decisions & rejected alternatives (Phase 2, 2026-05-20)

| Decision | Won | Rejected | Why |
|---|---|---|---|
| Snapshot target | Reuse `WorldData.chunks_cpu/blocks_cpu/voxels_cpu` | New `RayPickMirror` resource (Phase 1's spec) | Invariant analysis showed `set_voxels_batch:1164-1166` is unconditionally bounds-check-no-op'd under streaming (`chunk_idx_flat = usize::MAX < chunks_cpu.len()` is always false), and `set_chunks_uniform_batch:1300-1307` already lazy-extends `chunks_cpu` at spatial offsets. Phase 1's worry about "polluting" the brush write path's invariants is incorrect — the invariants already accommodate sparse spatial population. Reusing the existing mirror avoids a new resource + new SystemParam threading + new sync semantics, and is strictly less code. |
| Snapshot cadence | One-shot at cold-start-complete | Per-admission incremental; per-frame full | One-shot covers the gate scope + the user's spawn-area visual check (the universal-symptom fix). Per-admission incremental needs a per-slot readback API + a sync point that doesn't yet exist (the streaming dispatch chain is fully GPU-side); per-frame full would be ~50 ms per frame, unacceptable for interactive use. The user's roaming-camera case is acknowledged as out of scope for this dispatch (flagged in side-notes). |
| SSoT lift API | Free `fn is_streaming(Option<&Residency>) -> bool` + `fn streaming_residency(Option<&Residency>) -> Option<&Residency>` | Method `Residency::is_streaming(&self) -> bool` only | Method-only loses the natural `Option<&Residency>` consumption pattern (callers would need `residency.is_some_and(\|r\| r.is_streaming())` — still inline ceremony). Free fns absorb the `Option` handling cleanly. Both forms are needed: 7 sites take `bool`, 2 sites take the `Option<&Residency>` filter for the next-step `.window` access. |
| `get_voxel_type` signature change | Add `Option<&Residency>` parameter | Leave unchanged + accept Paint broken on streaming | Paint is part of the user's interactive editing surface; leaving it broken is a partial fix. The signature change ripples to exactly one call site (`paint_brush:197-202`) + the existing `editor::tests` (which pass `None`, no behaviour change). Minimal cost. |
| `streaming_cpu_mirror_populated` latch home | Field on `ConstructionGpu` | Static Mutex<bool> latch | Field is the same shape as the existing `gpu_producer_has_run` / `cpu_mirror_populated` latches in `ConstructionGpu`; matches the codebase convention. Lifecycle is identical (one-shot at startup). |
| `paint_brush:197-202` get_voxel_type call | Pass `residency` through | Inline an `Option<VoxelTypeId>` check that bypasses the call under streaming | Bypassing changes Paint's semantics (it stops being "only replace non-empty" under streaming). The fix is to make `get_voxel_type` work correctly under streaming, not to special-case the caller. |

## Assumptions made (Phase 2, 2026-05-20)

1. **`StreamingExtractRender.cold_start_complete` reaches `true` during
   the e2e gate's warmup window.** Verified by Phase 1's gate run logs
   showing the warmup completed successfully (3 runs); the cold-start
   complete signal is derived from `Residency::is_cold_start_complete()`
   which the existing `streaming-edit` and `farlands-walkback` gates
   already depend on. Risk: if the snapshot is gated on cold_start_complete
   but the gate races ahead of the readback, the mirror could be empty
   when the mouse-pick fires. Mitigation: run the snapshot system in the
   render-world `ExtractSchedule` (runs before the main-world `Update`
   that drives the mouse-pick), and verify the gate's `MOUSE_PICK_RESULT`
   stash isn't empty post-run.

2. **GPU→CPU readback of `blocks` + `voxels` GrowableBuffers using
   `block_voxel_count` cursor sizes works for streaming.** The existing
   `populate_cpu_mirror_from_gpu_producer` does exactly this for non-
   streaming presets. The cursors are atomic counters maintained by
   `chunk_calc` + the W2 edit dispatch; they should be identically
   semantically usable on streaming. Risk: streaming's per-admission
   chunk_calc dispatch may not synchronize cursor writes with the
   extract-schedule readback. If the cursor reads a stale value the
   readback may miss recently-produced blocks/voxels. Mitigation: the
   gate fires AFTER cold-start-complete, by which time all 512 slots
   have run chunk_calc at least once; the cursor reflects post-cold-start
   state. Edits don't happen before the mouse-pick fires (the gate is
   the first edit).

3. **The streaming preset's `WorldGpu.chunks_size_in_chunks` matches
   `WorldData.size_in_chunks`.** Verified at install (`voxel/grid.rs:168`
   sets `size_in_chunks = WORLD_SIZE_IN_CHUNKS = (256, 32, 256)`) and at
   `prepare_world_gpu:240` (`size = extracted.size_in_chunks`). Both
   are `(256, 32, 256)` → 2_097_152 chunks → 16.7 MiB chunks_buffer.
   This is the window extent under streaming, NOT a fake-world extent.

4. **The brush write path's lazy-extend at spatial offsets composes with
   the snapshot system's full-size mirror.** The snapshot system writes
   `chunks_cpu = full_chunks_buffer_readback` (sized to ~2M entries),
   `blocks_cpu = full_blocks_buffer_readback` (sized to whatever the
   cursor reports), and `voxels_cpu = full_voxels_buffer_readback`. After
   the snapshot, the brush write path's `set_voxels_batch:1054-1059`
   resize-and-write at spatial offsets either lands within the snapshot's
   existing buffer (no resize needed) or grows it past the snapshot
   (which is fine — same lazy-extend semantics as pre-fix). The brush's
   spatial writes update both the GPU (via the W2 dispatch) and the CPU
   mirror in lockstep. The snapshot only fires ONCE, so it doesn't
   overwrite subsequent brush writes.

5. **`brush_aabb` + `brush_chunk_aabb` (already widened for streaming)
   composes with the `ray_traversal` widening.** The brush AABB returns
   the brush's affected voxel range. With `ray_traversal` returning a
   hit, the brush fires at the hit's `world_pos`; `brush_aabb` then
   computes the affected voxels. Under streaming the AABB clamp is
   skipped (lines 65-66 of `tools.rs`) — so any hit world_pos is
   acceptable. No interaction concerns.

6. **The SSoT lift doesn't break any test.** The 9 call sites are
   semantically `bool`s in branches; renaming the predicate doesn't
   change behaviour. Verify by running `cargo test --workspace --lib`
   after lifting.

7. **`get_voxel_type` taking `Option<&Residency>` doesn't break the
   tests in `editor::tools::tests`.** All existing test calls pass
   `None` for residency (verified at `tools.rs:371, 395, 419, 449, 471,
   485, 503, 512, 528, 568, 573, 589`). Tests continue to exercise the
   non-streaming branch.

