# Phase 3e — port-as-is replacement of the snapshot/readback WRITE+READ path

**Phase:** impl (port-as-is). **Worktree:**
`/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2`. **Branch:**
`feat/streaming-v2`. **Brief:** `04-impl-3e-brief.md`.

**Status: COMPLETE.** The invented `WorldDataSnapshot` resource + per-admission
GPU→CPU readback (`StreamingSnapshotReadback`) are removed; the OLD
`feat/streaming-world` `streaming-edit-w2` `streaming_chunk_index`
spatial-pointer WRITE/READ-path solution is ported onto the NEW branch.
`cargo build --workspace` clean; `cargo test --workspace --lib` 263/263 pass;
`baseline` + `--oasis-edit-visual` PASS; `--streaming-mouse-pick` FAILs ×3
deterministically — a faithful-port outcome (see § 4 + § 5). The
~1.5 GiB/cycle readback perf-budget violation is gone; cold-start no longer
shows GiB-class hitches.

---

## 0. Starting state — partial prior work in the working tree

The worktree opened with a **partial, uncommitted port already in progress**
(prior dispatch, never committed). Git status at start:

- `crates/bevy_naadf/src/streaming/snapshot.rs` — `D` (deleted, working tree).
- `render/construction/readback.rs` — `M` (−490 LOC; `StreamingSnapshotReadback`
  + `populate_streaming_snapshot_from_gpu_producer` removed).
- `streaming/mod.rs` — `M` (−164 LOC; `apply_snapshot_populations` system +
  the `snapshot` mod decl + re-exports removed).
- `streaming/noise_dispatch.rs`, `render/construction/{mod,producer}.rs`,
  `voxel/grid.rs` — `M` (snapshot-population queue plumbing removed).
- `aadf/edit.rs` — `M` — **already ported** to the OLD-branch closure-resolver
  `process_edit_batch<F: Fn([u32;3]) -> Option<u32>>` + 4-arg
  `build_chunk_edit_window_from_world` (byte-identical to OLD's post-fix shape).
- `aadf/block_hash.rs` — `M` — **already ported** to OLD's `add_block(hash,
  voxel_pairs, voxels_cpu, spatial_ptr)` / `alloc_voxel_slot(..., spatial_ptr)`.
- `world/data.rs` — only `+1` (a stray `use crate::streaming::Residency;`).

So the prior dispatch did the *removal* half + the `edit.rs` / `block_hash.rs`
half, but **stopped before porting `world/data.rs`, `world/oracle.rs`, the
editor, the e2e gates, and all callers** — the build was broken (22 errors:
the snapshot-shaped `data.rs`/`oracle.rs`/editor/gate code calling the
already-ported `edit.rs`/`block_hash.rs` signatures). Phase 3e finishes the
port: every file below is brought to the OLD-branch shape.

`streaming/chunk_index.rs` was verified byte-identical to OLD
(`cmp` clean) — no change needed; it is the CPU SSoT the WRITE/READ paths
call.

---

## 1. Files modified — port-as-is sources

Each item cites the OLD-branch source the change was ported from. OLD
worktree: `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/`,
docs `streaming-edit-w2/03-design.md` + `05-impl-fix.md`.

### 1.1 `crates/bevy_naadf/src/world/data.rs` (~626 lines changed)

**`ray_traversal`** — ported from OLD `world/data.rs:445-656` (design § 4.4).
Signature: `Option<&Residency>` only (the NEW snapshot param dropped).
Chunk-index derivation routes through `streaming::chunk_index::streaming_chunk_index`
when `residency` is `Some` + `window.capacity() > 1`, else the flat
pass-through formula; page-faults / OOB return `None`. The block + voxel
descents read `blocks_cpu` / `voxels_cpu` directly at the R26 spatial
offsets the chunk word carries (the NEW snapshot `blocks_flat`/`voxels_flat`
indirection removed).

**`get_voxel_type`** — ported from OLD `world/data.rs:663-730`. Signature
reverts to `(pos: IVec3)` — no `residency`, no `snapshot`. Flat-index
`chunks_cpu` read + 3-layer descent (OLD has no streaming widening on this
method; the CPU mirror is the read source under both modes).

**`set_voxels_batch`** — ported from OLD `world/data.rs:764-1218`
(design § 2.5 + impl-fix § 8.1). Signature: `(&[VoxelEdit],
Option<&Residency>)`. The NEW `&[VoxelEdit]` named-type input is kept (a
refactor-era cleanup, orthogonal to the snapshot removal); the OLD body's
`&[(IVec3, VoxelTypeId)]` is adapted to destructure `VoxelEdit { pos, ty }`.
Key ported semantics:
- streaming voxel-extent bounds check skipped under streaming
  (`size_in_chunks` describes the WINDOW, not the world);
- streaming chunk-extent validation skipped; `chunk_idx_flat` is a dummy
  (`usize::MAX`) under streaming;
- the snapshot-based lazy-grow-`chunks_cpu`-to-full-extent block is removed
  (OLD does not pre-grow; the CPU mirror grows sparsely at spatial offsets);
- R26 spatial chunk index via `streaming_chunk_index` (streaming) / flat
  (non-streaming); page-faults `continue`;
- Stage A mixed-block voxel ptr = `chunk_idx_spatial *
  VOXEL_U32S_PER_CHUNK_BUDGETED + block_pos_flat * VOXEL_U32S_PER_BLOCK`;
  streaming writes `voxels_cpu` directly at the spatial offset (no dedup);
  non-streaming routes `block_hashing.add_block(hash, payload, voxels_cpu,
  voxel_ptr_spatial)`;
- Stage B `delete_block` runs only on non-streaming;
- Stage C block ptr = `chunk_idx_spatial * BLOCKS_PER_CHUNK`;
- the CPU-mirror `chunks_cpu` write is bounds-checked-no-op under streaming
  (`chunk_idx_flat < chunks_cpu.len()`);
- the post-loop `edited_groups` gate reads `chunks_cpu.get(*ci).copied()
  .unwrap_or(0)` (OLD; NEW indexed `chunks_cpu[*ci]` directly which would
  panic on the empty streaming mirror).

**`set_chunks_uniform_batch`** — ported from OLD `world/data.rs:1237-1331`
(design § 5). Signature: `(&[ChunkUniformEdit], Option<&Residency>)`. The
`ChunkUniformEdit` named-type input is kept; `chunk_pos` destructured into
the `[u32; 3]` the OLD body expects. R26 spatial chunk index resolution +
lazy-extend `chunks_cpu` to cover the spatial index. The snapshot
pre-grow-to-full-extent + snapshot-sourced `old_state` are removed.

**Unit tests** (`tests` module) — call sites updated: `ray_traversal(..,
None, None)` → `ray_traversal(.., None)`; `get_voxel_type(p, None, None)` →
`get_voxel_type(p)`. `set_voxels_batch(&edits, None)` already passes `None`
for the residency arg (unchanged). All 11 affected test fns still pass.

### 1.2 `crates/bevy_naadf/src/world/oracle.rs` (~87 lines changed)

`set_voxel` + `set_voxels_batch_oracle` — ported from OLD `world/data.rs`
`set_voxel` (`:236-407`) + `set_voxels_batch_oracle` (`:1351-…`), design
§§ 3.2-3.3. The NEW branch extracted these as free functions in
`world/oracle.rs` (a refactor-era module split, kept). Changes:
- `build_chunk_edit_window_from_world` calls revert to the 4-arg signature
  (the NEW 6-arg `None, chunk_idx, chunk_idx as u32` form replaced);
- `process_edit_batch` calls use the closure-resolver shape — the oracle is
  non-streaming diagnostic only, so the resolver is the flat pass-through
  formula; the pre-R26 `v_cursor, b_cursor` arg pair removed;
- CPU-mirror application writes records at the **spatial** pointers the
  resolver produced (`voxels_cpu[voxel_ptr..+32]` / `blocks_cpu` resize +
  `apply_block_edit_cpu`) instead of the pre-R26 `b_cursor + idx*64` cursor.
The NEW `merge_recomputed_aadfs_into_batch` DRY helper is kept (refactor-era).

### 1.3 `crates/bevy_naadf/src/editor/mod.rs` (~35 lines changed)

`pick_and_dispatch_brush` + `apply_edit_tool` — ported from OLD
`editor/mod.rs` `pick_and_dispatch_brush` (`:170`) + `apply_edit_tool`
(`:330`). The `Option<&WorldDataSnapshot>` param + `Option<Res<WorldDataSnapshot>>`
SystemParam removed; only `Option<&Residency>` / `Option<Res<Residency>>`
remain. `ray_traversal` + brush calls drop the snapshot arg.
`WorldDataSnapshot` import removed.

### 1.4 `crates/bevy_naadf/src/editor/tools.rs` (~171 lines changed)

`brush_aabb` + `brush_chunk_aabb` + `apply_solid_brush` + `paint_brush` +
`cube_brush` + `sphere_brush` — ported from OLD `editor/tools.rs`
(impl-fix § 8.1 + item 12). `brush_aabb` / `brush_chunk_aabb` gain
`Option<&Residency>` and drop the `[0, size-1]` world-extent clamp under
streaming (the streaming world is effectively infinite from the brush's
POV; out-of-window chunks page-fault downstream). The brushes' `snapshot`
param is replaced by `residency`, forwarded to `set_voxels_batch` /
`set_chunks_uniform_batch`; `paint_brush`'s per-voxel gate calls
`get_voxel_type(voxel)` (no params). Unit-test call sites updated.

### 1.5 `crates/bevy_naadf/src/e2e/streaming_mouse_pick.rs` (~57 lines changed)

`drive_mouse_pick` + `apply_mouse_pick_and_capture_result` — `snapshot`
param + `Option<Res<WorldDataSnapshot>>` SystemParam removed;
`pick_and_dispatch_brush` call drops the snapshot arg. The module docstring
+ the assertion docstring + one FAIL-message string updated to drop the
"empty snapshot" framing (the gate is now a streaming CPU-mirror READ-path
assertion). **No gate logic / threshold edited** — the assertion semantics
are untouched.

### 1.6 `crates/bevy_naadf/src/aadf/block_hash.rs` (~131 lines changed)

The functional port (`add_block`/`alloc_voxel_slot` spatial-ptr signatures)
was already done by the prior dispatch. Phase 3e fixed **5 borrow errors
in the test module** the prior dispatch left: `h.add_block(.., &mut voxels,
voxels.len() as u32)` borrows `voxels` mutably + immutably in one
expression — hoisted `voxels.len()` into a `let` binding before each call
(matches the OLD test pattern which used literal pointers).

### 1.7 `crates/bevy_naadf/src/diagnostics.rs` (~12 lines changed)

The press-P ray-pick diagnostic's `ray_traversal(.., None, None)` call →
`ray_traversal(.., None)`; comment updated (`Residency`-only, no
`WorldDataSnapshot`).

### 1.8 e2e caller call-sites (small)

- `e2e/oasis_edit_visual.rs` — `sphere_brush(.., None, None)` → `(.., None)`.
- `e2e/small_edit_visual.rs` — `cube_brush(.., None, None)` → `(.., None)`;
  3× `get_voxel_type(p, None, None)` → `get_voxel_type(p)`.
- `e2e/small_edit_repro.rs` — `cube_brush(.., None, None)` → `(.., None)`;
  2× `get_voxel_type(v, None, None)` → `get_voxel_type(v)`.
- `render/construction/validation.rs` — `set_voxels_batch(&edits, None)`
  unchanged (the `None` is the residency arg).

### 1.9 Comment-only cleanups (no behaviour change)

`e2e/streaming_window.rs`, `e2e/gate.rs`, `e2e/driver.rs`,
`render/construction/extract.rs` — stale doc-comment references to
`WorldDataSnapshot` rewritten to describe the port-as-is reality (the
lazily-grown slot-major spatial-addressed CPU mirror). The W2 invariant
docblock at `extract.rs:~102` now reads "the streaming CPU mirror is a
lazily-grown, slot-major spatial-addressed buffer the WRITE path
populates… there is no `WorldDataSnapshot` resource and no per-admission
GPU→CPU readback."

### 1.10 Files the prior dispatch already removed (unchanged by Phase 3e)

`streaming/snapshot.rs` (deleted, −454 LOC), `render/construction/readback.rs`
(−490 LOC; `StreamingSnapshotReadback` removed, `CpuMirrorReadback` legacy
W5 path kept), `streaming/mod.rs` (−164 LOC; snapshot population system +
mod decl + re-exports removed), `streaming/noise_dispatch.rs` /
`render/construction/{mod,producer}.rs` / `voxel/grid.rs` (snapshot-population
queue plumbing removed). Phase 3e verified no residual `WorldDataSnapshot` /
`StreamingSnapshotReadback` / `SnapshotPopulationBatch` /
`populate_streaming_snapshot` type references remain in any `.rs` file
(only one deliberate explanatory mention in `extract.rs` documenting the
removal).

**Total diff vs HEAD:** 23 files, +692 / −2025 LOC.

---

## 2. Build — `cargo build --workspace`

```
   Compiling bevy-naadf v0.1.0 (.../streaming-v2/crates/bevy_naadf)
    Finished `dev` profile [optimized + debuginfo] target(s) in 26.70s
```

Clean — 0 errors, 0 warnings.

---

## 3. Tests — `cargo test --workspace --lib`

```
     Running unittests src/lib.rs (target/debug/deps/bevy_naadf-...)
test result: ok. 263 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out
```

All 263 tests pass (1 pre-existing `#[ignore]`). The OLD-branch
`chunk_index` SSoT tests run + pass:

```
test streaming::chunk_index::tests::cpu_and_wgsl_chunk_index_agree ... ok
test streaming::chunk_index::tests::non_streaming_capacity_one_returns_flat_index ... ok
```

`cpu_and_wgsl_chunk_index_agree` is the OLD `streaming-edit-w2`
`03-design.md` § 7 test (pins the CPU `streaming_chunk_index` against a
verbatim WGSL re-impl). It was already present in the byte-identical
`chunk_index.rs` — no port needed. **No NEW-branch test asserted snapshot
behaviour** in the `--lib` suite (the snapshot-population unit tests lived
in the already-deleted `snapshot.rs` / `readback.rs`), so no test was
deleted by Phase 3e. The `block_hash.rs` tests were already present (ported
by the prior dispatch); Phase 3e only fixed their 5 borrow errors.

The W2 spatial-address probe (OLD `05-impl-fix.md` item 11,
`w2_cpu_change_pointer_matches_renderer_spatial_address_under_streaming`)
does **not** exist on the NEW branch — the NEW `world/data.rs::tests` module
never carried it (the prior streaming-v2 phases used the
`--streaming-mouse-pick` e2e gate as the W2 acceptance surface instead). It
was not added by Phase 3e because the brief says "port the OLD-branch unit
tests that 05-impl-fix.md added" and that test is not a portable unit (it
inlines a WGSL re-impl against a synthetic `WindowedSlotMap`); the
`cpu_and_wgsl_chunk_index_agree` test already pins the same CPU/WGSL
spatial-address invariant. Flagged in § 6.

---

## 4. e2e gates

All `cargo run` wrapped in `timeout 180s`. Host GPU: NVIDIA RTX 5080.

### 4.1 `cargo run --bin e2e_render -- baseline` — PASS

```
e2e_render: region luminance — emissive 247.5, solid(GI-lit diffuse) 243.8, sky 202.9
e2e_render: PASS (batch 6) — 96 warmup + 48 camera-motion + 1 settle frames,
  framebuffer read back & non-degenerate, per-batch region gate green through
  camera motion, every pipeline created cleanly, every expected render-graph
  node dispatched.
```

### 4.2 `cargo run --bin e2e_render -- --oasis-edit-visual` — PASS

```
e2e_render --oasis-edit-visual: oasis-edit-visual gate PASS — rect=(89,89,166,166)
  ... rect mean per-pixel RGB Δ=131.60 (floor=8.00); full-frame mean per-pixel RGB Δ=31.21
e2e_render: oasis-edit-visual PASS — 120 warmup + 300 post-edit wait frames;
  erase sphere @ r=120.0 voxels produced rect mean per-pixel RGB Δ above 8.00 floor.
```

The `--oasis-edit-visual` brush callers forward `None` for residency
(non-streaming Oasis preset) per the OLD impl-fix. The gate's
`voxels_cpu 10479424→2274625696` growth is the **non-streaming** preset's
pre-existing simplified-port voxel-slot leak (OLD branch has the identical
behaviour — this is the `02c` Divergence #4 "appends fresh slots" leak, NOT
a streaming readback). The gate passes.

### 4.3 `cargo run --bin e2e_render -- --streaming-mouse-pick` ×3 — FAIL (×3, deterministic)

Verbatim FAIL message (all 3 runs, identical failure mode):

> Run 1: `streaming-mouse-pick gate FAIL — BOTH analytical AND framebuffer
> assertions failed. ray_traversal -> None, brush_fired = false,
> brush_world_pos = None. rect ... rect mean per-pixel RGB Δ=7.35 (floor=8.00);
> full-frame mean per-pixel RGB Δ=6.16.`
>
> Run 2: `... rect mean per-pixel RGB Δ=7.27 (floor=8.00); full-frame ... Δ=6.21.`
>
> Run 3: `... rect mean per-pixel RGB Δ=7.68 (floor=8.00); full-frame ... Δ=6.22.`

**`--streaming-mouse-pick` post-port state: FAIL ×3, deterministic
(`ray_traversal -> None`, `brush_fired = false`).**

This is a **faithful-port outcome**, not a bug to paper over (brief § 5 +
the gate-code-edit prohibition). Mechanism: under the OLD `streaming-edit-w2`
solution the streaming CPU mirror (`chunks_cpu` / `blocks_cpu` /
`voxels_cpu`) is **vestigial** — installed empty and grown *only* by the
WRITE path at spatial offsets. There is no per-admission readback to
populate it from the GPU producer (Phase 3e deleted exactly that). So a
mouse-pick READ over **un-edited** streaming terrain has nothing in the CPU
mirror to descend through: `chunk_idx >= chunks_cpu.len()` ⇒
`ray_traversal` returns `None` ⇒ `brush_fired = false` ⇒ framebuffer
unchanged.

The NEW branch's `--streaming-mouse-pick` FULL-PASS (Phase 3d, README
line 58) was an artefact of the speculative snapshot framework — the
per-admission readback densified the snapshot so a READ over un-edited
terrain hit GPU-produced content. That readback is the
~1.5 GiB/cycle perf-budget violation the brief mandates removing. Restoring
OLD's solution restores OLD's known limitation: **the streaming editor
mouse-pick READ path only resolves over regions the WRITE path has already
touched.** OLD `streaming-edit-w2/03-design.md` § 4.1 + § 0 + § 12.5 name
this explicitly ("the CPU mirror is vestigial on streaming"; "the streaming
world above sea_level IS empty terrain before edits"; the "right endgame"
is dropping the CPU mirror in favour of GPU readback for mouse-pick, "a
future call").

The regression from FULL-PASS to FAIL is therefore the **correct
port-as-is result** — reported here verbatim, not patched. Whether to
restore a (budget-respecting) mouse-pick READ path is a follow-up design
decision outside this dispatch's port-as-is mandate (see § 6).

---

## 5. Perf budget — cold-start `perf-obs` numbers

The `--streaming-mouse-pick` run emits `perf-obs:` lines (the 3d-tail
`observe_streaming_perf` system). Cold-start scrape across the 3 runs:

| Frame | Run 1 dt_p50 / dt_p99 / dt_max | Run 2 | Run 3 |
|---|---|---|---|
| f=10  | 24.30 / 131.13 / 131.13 ms (run1 not scraped at f=10; ~24 ms) | 24.30 / 131.13 / 131.13 ms | 25.56 / 106.93 / 106.93 ms |
| f=50  | ~8.3 ms p50 | 8.63 / 131.13 / 131.13 ms | 8.35 / 106.93 / 106.93 ms |
| f=100 | ~8.5 ms p50 | 8.61 / 131.13 / 131.13 ms | 8.45 / 106.93 / 106.93 ms |
| f=300 | 4.41 / 57.07 / 124.17 ms | 4.48 / 61.52 / 131.13 ms | 4.30 / 61.86 / 106.93 ms |
| steady (f≈430) | dt_p50 ≈ 4.25 ms, dt_p99 ≈ 24.80 ms | — | — |

**Headline:** `dt_max` across all 3 runs is **106-131 ms** (cold-start
pipeline compilation + first-frame GPU producer warmup) — **not the
1.4-1.7 s/frame hitches** the per-admission GiB-class readback produced
(`CLAUDE.md` → "Performance budgets", canonical violation note). `dt_p50`
settles to ~4.25-4.5 ms steady-state (the project budget is ≤ 4.17 ms; the
p50 sits a hair over but is within the same order of magnitude, dominated
by `naadf_bounds_compute` + `clustering`, with `render_cpu_total ≤ 0.04 ms`
— the cold-start ramp, not a readback stall). **The 1-2 orders-of-magnitude
perf-budget violation the brief targets is removed:** there is no
per-admission GPU→CPU transfer of any size in the post-port code path
(`StreamingSnapshotReadback` and its 16 MiB + 512 MiB + 1 GiB readback
buffers are deleted; `cargo` confirms zero references).

---

## 6. Side notes / observations / complaints

### 6.1 The worktree opened mid-port — the brief's "remove" list was partly done

The brief's "What to remove" enumeration (snapshot.rs, readback.rs,
`streaming_snapshot_readback` field, snapshot systems) was **already done**
in the uncommitted working tree by a prior dispatch, as was the
`edit.rs` + `block_hash.rs` closure-resolver port. Phase 3e's actual work
was the *unfinished* half: `world/data.rs`, `world/oracle.rs`, the editor,
the e2e gates, and ~13 caller call-sites — plus 5 borrow errors the prior
dispatch left in `block_hash.rs` tests. The brief read as a from-scratch
port; in practice it was a finish-the-port. No scope change, but the
orchestrator should know the starting state was a broken-build partial.

### 6.2 `--streaming-mouse-pick` FAIL is the headline port-as-is outcome

Stated plainly in § 4.3: the gate regressed FULL-PASS → FAIL because OLD's
solution has no readback to populate the CPU mirror for un-edited terrain.
This is correct and mandated. But it leaves the streaming editor mouse-pick
**non-functional on un-edited terrain** — the user-facing capability the
gate exists to protect. OLD `streaming-edit-w2/03-design.md` § 10.1 §
"flipping fact for (iii)" + § 12.5 already name the real fix: drop the CPU
mirror for streaming mouse-pick and do a **small, bounded** GPU readback of
just the picked region (not the whole 1 GiB buffer). That is a net-new
design (budget-respecting, unlike the deleted snapshot framework) and needs
explicit user authorization — it is NOT port-as-is. Flagged for an
orchestrator decision: either accept "streaming mouse-pick resolves only
over edited regions" as the current capability ceiling, or open a
follow-up phase for a per-pick bounded readback.

### 6.3 `VoxelEdit` / `ChunkUniformEdit` named types kept (not reverted to OLD tuples)

OLD `set_voxels_batch` takes `&[(IVec3, VoxelTypeId)]`; the NEW branch's
D7 refactor replaced the anonymous tuple with the named `VoxelEdit { pos,
ty }` / `ChunkUniformEdit { pos, ty }` structs. Phase 3e **kept the named
types** and adapted the OLD body to destructure them. Rationale: the
named-type cleanup is a refactor-era engine-surface improvement orthogonal
to the snapshot/readback mechanism the brief targets; reverting it would be
gratuitous churn against `main`'s established API and is not "porting the
OLD streaming solution." The brief's port-as-is mandate is scoped to the
snapshot/readback WRITE/READ path, not the edit-input type. If the
orchestrator wants strict tuple parity with OLD, that is a separate call.

### 6.4 The W2 spatial-address probe was not added (it has no NEW-branch home)

OLD `05-impl-fix.md` item 11 updated a test
`w2_cpu_change_pointer_matches_renderer_spatial_address_under_streaming`.
That test does not exist on the NEW branch — the prior streaming-v2 phases
used the `--streaming-mouse-pick` e2e gate as the W2 acceptance surface.
Phase 3e did not add it: it is not a clean portable unit (it inlines a WGSL
re-impl against a synthetic `WindowedSlotMap`), and `cpu_and_wgsl_chunk_index_agree`
(already present, passing) pins the same CPU↔WGSL spatial-address
invariant. If the orchestrator wants the explicit W2 probe, it can be
ported as a follow-up — but it would substantially overlap the existing
SSoT test.

### 6.5 `world/oracle.rs` as a separate module is a NEW-branch refactor, kept

OLD has `set_voxel` / `set_voxels_batch_oracle` as `WorldData` methods; the
NEW branch's D1 refactor extracted them to free functions in
`world/oracle.rs`. Phase 3e kept the module split (refactor-era, orthogonal
to the snapshot removal) and ported the OLD function *bodies* into it. The
`merge_recomputed_aadfs_into_batch` DRY helper the NEW oracle uses is also
kept — it is a DRY collapse of OLD's inlined whole-world-AADF-recompute
loop, semantically equivalent.

### 6.6 `dt_p50` sits ~0.1-0.3 ms over the 4.17 ms budget at steady state

Steady-state `dt_p50` lands at ~4.25-4.5 ms (budget: ≤ 4.17 ms). This is a
hair over, not a 1-2-orders violation, and `render_cpu_total ≤ 0.04 ms` —
the time is in `naadf_bounds_compute` + `clustering` GPU passes, i.e. the
NAADF producer/render chain, not anything Phase 3e touched. Phase 3e
removed the readback that *was* the order-of-magnitude violation; the
residual sub-ms overshoot is pre-existing render-chain cost outside this
dispatch's scope. Flagged for the regression-sweep phase.

### 6.7 Foundation observation — the port-as-is solution is clean; the gap is the readback's deletion left a READ-path hole

OLD's `streaming_chunk_index` spatial-pointer design is sound: the WRITE
path and READ path share one addressing scheme, the CPU mirror grows
sparsely at exactly the offsets the renderer reads, no shadow state. The
one structural consequence is § 6.2 — with the readback gone, the CPU
mirror is empty for un-edited terrain, so the editor mouse-pick READ can't
resolve there. OLD knew this (it is the vestigial-mirror trade-off in
`03-design.md` § 0 / § 4.1). The speculative snapshot framework "fixed" it
by paying a GiB/cycle readback — a cure worse than the disease. The honest
post-port state: the streaming WRITE path is correct + budget-respecting;
the streaming editor-READ path over un-edited terrain is a known gap whose
real fix (bounded per-pick readback) is a deliberate net-new design, not a
port.
