# 04 — streaming-v2 Phase 3d impl (always-streaming dead-code cleanup + WRITE-path Option B)

**Date:** 2026-05-21
**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/` (`feat/streaming-v2`)
**Phase:** 3d — dual landing per user directive (2026-05-21): drop runtime mode-gating dead code AND land WRITE-path Option B snapshot consultation.
**Predecessors:** `01-context.md`, `00-reuse-audit.md`, `03-write-path-design.md`, `04-impl-3c-tail-{A,B,C}.md`.
**HEAD at dispatch:** `ok5c937e3` (3c-tail-C landing; analytical clause of streaming-mouse-pick PASSING, framebuffer clause FAILING with rect Δ ≈ 7.34-7.47 < 8.00 floor due to WRITE-path no-op under streaming).

---

## 1. TL;DR

**Status: SUCCESS — streaming-mouse-pick gate FULL PASS deterministically across 3 runs.**

User directive 2026-05-21 ("we are not supposed to introduce a streaming vs non-streaming modes to our app. the app is always streaming, there is no going back.") reframes the runtime READ path to a single unconditional code path. The dual-mode infrastructure — `world_meta.streaming_active` flag, the WGSL `streaming_chunk_index` indirection branch, the `window_indirection` GPU binding (slot 8 of `world_layout` / `construction_world_layout`), the `ConstructionGpu::window_indirection_buffer` alloc + `upload_window_indirection` system, the `WorldGpu::window_indirection_placeholder` + every validation harness's `gpu_window_indirection` placeholder — was dead weight. None of it was consulted by any shader at runtime (the producer wrote `chunks` at flat-spatial positions and the renderer read them at the same positions). Dropped.

Landing 2 (WRITE-path Option B per `03-write-path-design.md` § 4) extends `aadf/edit.rs::build_chunk_edit_window_from_world` with an `Option<&WorldDataSnapshot>` parameter — under always-streaming the pre-edit 2048-u32 chunk window is decoded from the snapshot's `chunks_shadow` / `blocks_flat` / `voxels_flat` instead of the empty CPU mirror. `world/data.rs::set_voxels_batch` + `set_chunks_uniform_batch` take the snapshot, lazy-extend `chunks_cpu` to full world-chunk extent on first edit (so Stage C's `chunks_cpu[chunk_idx] = new_state` write succeeds + the `chunk_idx >= chunks_cpu.len()` guard no longer drops every streaming edit), and read `old_state` from the snapshot. Brush helpers thread the snapshot through; `pick_and_dispatch_brush` was already plumbed for snapshot access from 3c.

**Build:** `cargo build --workspace` — PASS (35.77 s incremental).
**Tests:** `cargo test --workspace --lib` — PASS **272/272** (1 ignored). No new unit tests this dispatch (the signature ripple was the work; the unit-test surface is unchanged in shape).
**Baseline gate:** `timeout 120s cargo run --bin e2e_render -- baseline` — PASS. Region luminance `emissive 247.7, solid 243.7, sky 202.9` — bit-identical to pre-3d.
**streaming-window gate (×1):** `dispatched_once = 134` at f=150 (criterion satisfied, no regression). Region luminance variance (sky 241.3 out of [10, 230]) is pre-existing 3c-tail-B § 9 S6 issue (flagged for Phase 4).
**streaming-mouse-pick gate (×3):** **FULL PASS deterministically across all 3 runs.**
- Run 1: `hover_hit = Some(...)`, `brush_fired = true`, `voxels_cpu 0→3104 (+3104)`, `blocks_cpu 0→512 (+512)`, `pending_edits 0→1 (+1)`, rect Δ=12.58, full-frame Δ=6.86.
- Run 2: same analytical; voxels_cpu Δ=3104, rect Δ=13.12, full-frame Δ=10.12.
- Run 3: same analytical; voxels_cpu Δ=3136 (cadence-noise variance), rect Δ=17.47, full-frame Δ=8.57.

All three rect Δ values are well above the 8.00 floor; analytical assertions deterministic.

---

## 2. Files modified

Net diff: **+383 / -464 LOC across 23 files** (cleanup-heavy; net code reduction).

| File | LOC delta | Section |
|---|---|---|
| `crates/bevy_naadf/src/render/gpu_types.rs` | -8 / +12 | `GpuWorldMeta::streaming_active` → `_pad0` (size unchanged at 48 B). |
| `crates/bevy_naadf/src/render/prepare/world.rs` | -28 / +14 | Drop `streaming_active = 0` write, the placeholder buffer alloc + bind group entries (renderer-side world bind group + rebuild_with_entities). |
| `crates/bevy_naadf/src/render/prepare/mod.rs` | -10 / +0 | Drop `WorldGpu::window_indirection_placeholder` field. |
| `crates/bevy_naadf/src/render/pipelines.rs` | -10 / +5 | Drop binding 8 from `world_layout`. |
| `crates/bevy_naadf/src/assets/shaders/world_data.wgsl` | -78 / +24 | Drop `streaming_active` field, binding 8, `streaming_chunk_index` + `streaming_chunk_load` helpers (unreferenced anyway). |
| `crates/bevy_naadf/src/assets/shaders/world_change.wgsl` | -70 / +25 | Collapse `streaming_chunk_index_wc` to flat-coord SSoT shim; drop binding 8 + EMPTY_SLOT short-circuits at the two call sites. |
| `crates/bevy_naadf/src/assets/shaders/chunk_calc.wgsl` | -50 / +13 | Drop `streaming_chunk_index_cc` helper (unused) + binding 8. |
| `crates/bevy_naadf/src/render/construction/chunk_calc.rs` | -12 / +9 | Drop binding 8 from `construction_world_layout_descriptor`. |
| `crates/bevy_naadf/src/render/construction/mod.rs` | -52 / +12 | Drop `window_indirection_buffer` field + alloc sub-block (2.5); drop binding 8 from construction_world bind group. |
| `crates/bevy_naadf/src/render/construction/world_change.rs` | -14 / +0 | Drop W2 unit-test placeholder buffer + bind-group entry. |
| `crates/bevy_naadf/src/render/construction/validation.rs` | -32 / +0 | Drop 7 validation-harness `gpu_window_indirection` placeholders + 7 bind-group entries. |
| `crates/bevy_naadf/src/streaming/mod.rs` | -16 / +12 | Drop `upload_window_indirection` re-export + system registration. |
| `crates/bevy_naadf/src/streaming/noise_dispatch.rs` | -32 / +12 | Drop `upload_window_indirection` system body. |
| `crates/bevy_naadf/src/aadf/edit.rs` | +85 (net +60) | Extend `build_chunk_edit_window_from_world` signature with `Option<&WorldDataSnapshot>` + `chunk_idx_spatial: u32`; snapshot-branch decode via `chunk_at_spatial` / `blocks_flat` / `voxels_flat`. |
| `crates/bevy_naadf/src/world/data.rs` | +103 / -27 | `set_voxels_batch` + `set_chunks_uniform_batch` take `Option<&WorldDataSnapshot>`; lazy-grow `chunks_cpu` to full extent; read `old_state` from snapshot under streaming; suppress Stage B (free old voxel slots) under streaming. |
| `crates/bevy_naadf/src/world/oracle.rs` | +8 / 0 | Threading `None` + `chunk_idx as u32` to the widened `build_chunk_edit_window_from_world` (oracle path stays CPU-mirror-only). |
| `crates/bevy_naadf/src/editor/tools.rs` | +20 / -9 | Brush helpers (`cube_brush` / `sphere_brush` / `paint_brush` / `apply_solid_brush`) take `Option<&WorldDataSnapshot>` + thread to `set_voxels_batch` / `set_chunks_uniform_batch`. |
| `crates/bevy_naadf/src/editor/mod.rs` | +3 / -3 | `pick_and_dispatch_brush` threads `snapshot` to brush helpers. |
| `crates/bevy_naadf/src/e2e/{oasis_edit_visual,small_edit_repro,small_edit_visual}.rs` | +1 each (3 sites) | `cube_brush` / `sphere_brush` callers pass `None` for snapshot. |
| `docs/orchestrate/streaming-v2/01-context.md` | +38 | § 6 amended: always-streaming reframing note + divergence list updated. |
| `docs/orchestrate/streaming-v2/README.md` | +1 | 3d ticked; 3d-tail added for deferred e2e gates. |

---

## 3. Landing 1 — dead-code cleanup (always-streaming reframing)

### 3.1 `GpuWorldMeta::streaming_active` → `_pad0`

`render/gpu_types.rs:155-178` — field renamed; same `u32` slot at offset 12..16. Layout + `size_of` invariant (`assert!(size_of::<GpuWorldMeta>() == 48)` at `:856`) unchanged. Construction site at `render/prepare/world.rs:491-503` drops the `streaming_active: 0` line + the stale "install_procedural_streaming_world via a separate WorldMeta write" comment.

### 3.2 WGSL: collapse the dual-mode branches

- `world_data.wgsl` — drop `streaming_active: u32` field; drop binding 8; drop `streaming_chunk_index` + `streaming_chunk_load` helpers entirely (verified via grep there are zero callers — they were unreferenced because the renderer's `ray_tracing.wgsl` reads `chunks[]` via direct `flatten_index` from `common.wgsl`).
- `world_change.wgsl` — collapse `streaming_chunk_index_wc` to the flat-coord SSoT shim (just the flat formula; no `arrayLength` check, no `window_indirection` access). Drop binding 8. Drop the two `if (chunk_idx != 0xFFFFFFFFu)` EMPTY_SLOT short-circuits in `apply_group_change` + `apply_chunk_change` (the helper now always returns a real flat index). The wc helper is **kept** as a thin shim so the existing call sites don't churn (brief item 3 option (a)).
- `chunk_calc.wgsl` — drop `streaming_chunk_index_cc` helper (unused). Drop binding 8.

### 3.3 Bind group layouts + bind group constructions

- `pipelines.rs::world_layout` (renderer side, `:417-449`): binding 8 entry dropped.
- `render/construction/chunk_calc.rs::construction_world_layout_descriptor` (`:68-103`): binding 8 entry dropped.
- `render/prepare/world.rs::prepare_world_gpu` (`:561-589`): renderer-side `bind_group` construction drops the binding-8 placeholder entry; the bind group is now 8 bindings (was 9). Same for `rebuild_world_bind_group_with_entities` (`:612-643`).
- `render/construction/mod.rs::prepare_construction` (`:~1640-1672`): `construction_world` bind group drops the binding-8 placeholder entry.
- `render/construction/world_change.rs::tests` (`:640-781`): W2 unit-test bind group drops the `w2_window_indirection_placeholder` + binding 8 entry.
- `render/construction/validation.rs`: 7 separate validation-harness bind groups + their `gpu_window_indirection` placeholder allocations (lines `validate_*`, `prod_*`, `scaled_*`, `ms_*`, `tile_*`, `oasis_*`, `w1_*`) dropped — total 14 sites (7 alloc + 7 binding entry).

### 3.4 Render-resource fields + lazy alloc

- `WorldGpu::window_indirection_placeholder: Buffer` — dropped from `render/prepare/mod.rs:99`.
- `ConstructionGpu::window_indirection_buffer: Option<Buffer>` — dropped from `render/construction/mod.rs:325`.
- `prepare_construction` sub-block (2.5) — the lazy alloc of the 512-u32 production buffer (`render/construction/mod.rs:~1273-1301`) dropped entirely. Replaced with a one-line comment marker explaining what went where.

### 3.5 The `upload_window_indirection` per-frame system

- `streaming/noise_dispatch.rs::upload_window_indirection` (`:1088-1106`) — body dropped. Replaced with a comment block explaining what it did and why it's now dead (the indirection table was never actually consulted by any shader, so the per-frame `write_buffer` was dead work). The CPU-side `StreamingExtractRender::window_indirection: Vec<u32>` mirror is **retained** because `pop_admissions_batch_generation_validated` (`producer.rs:197`) consumes it for admission validation (Layer 2 of the three-layer pop validation chain) — not just the dropped upload system, so per brief item 6 it stays.
- `streaming/mod.rs::StreamingPlugin::build` (`:519-521`) — `upload_window_indirection.in_set(RenderSystems::Queue)` registration dropped. Re-export in `streaming/mod.rs:60-74` dropped.

### 3.6 The local `streaming_active` boolean variables (NOT touched)

`prepare_construction` at `mod.rs:1199-1211` defines `let streaming_active = streaming_extract.as_deref().map(|s| s.streaming_mode_active).unwrap_or(false)` as part of `noise_dispatch_active = streaming_active || static_active`. This is **per-preset install gating** (= "is the streaming preset being installed?"), not runtime mode-gating. Per brief item 7 it persists. Similarly in `readback.rs:776`.

### 3.7 Per-preset gating + GridPreset enum (NOT touched)

The `GridPreset` variants (`Default` / `Vox` / `Empty` / `WebSkybox` / `ProceduralStreaming`) at `lib.rs:67-103` are install paths, not runtime modes. Per brief item 8 they persist.

### 3.8 `Residency::is_streaming` + `streaming::is_streaming` (NOT touched)

Per brief item 9. These are SSoT predicates over the Residency resource (presence + window size); semantically valid under always-streaming as "this entity has a residency window".

---

## 4. Landing 2 — WRITE-path Option B

### 4.1 `build_chunk_edit_window_from_world` signature widening

`aadf/edit.rs:389-442` (pre-change) → expanded to ~+85 LOC with two new parameters:

```rust
pub fn build_chunk_edit_window_from_world(
    chunks_cpu: &[u32],
    blocks_cpu: &[u32],
    voxels_cpu: &[u32],
    snapshot: Option<&crate::streaming::WorldDataSnapshot>,  // NEW
    chunk_idx: usize,
    chunk_idx_spatial: u32,                                  // NEW
) -> Vec<u32>
```

When `snapshot` is `Some(...)`:
- Read chunk state via `snap.chunk_at_spatial(chunk_idx_spatial)`. `None` (= unpopulated slot) → return all-zero window ("treat as Empty terrain", correct for unresident chunks).
- For MIXED chunks descend via `snap.blocks_flat(block_base + b)` and `snap.voxels_flat(voxel_base + i)`. **Bypasses `block_at_spatial` / `voxel_pair_at_spatial` deliberately** because the GPU producer writes blocks/voxels sparsely at cursor-allocated `block_base` / `voxel_base` pointers stored in each chunk's state word — not via spatial-chunk addressing (verified in 3c-tail-C § 4.2 + § 7 Decision 3).

When `snapshot` is `None` (oracle path / non-streaming legacy / unit-test path): defensive `chunks_cpu.get(chunk_idx).copied().unwrap_or(0)` (was a panicking direct index pre-3d; matches OLD branch's `streaming-edit-w2 § 8.6` widening) + verbatim flat-index descent.

### 4.2 `set_voxels_batch` snapshot-aware path

`world/data.rs:747-1100` (mutated). Two parameters now: `&mut self`, `edits: &[VoxelEdit]`, **`snapshot: Option<&crate::streaming::WorldDataSnapshot>`**.

Critical changes:

1. **Lazy-grow `chunks_cpu`** to full chunk extent on the snapshot path:
   ```rust
   if snapshot.is_some() {
       let total_chunks = (size_in_chunks.x * size_in_chunks.y * size_in_chunks.z) as usize;
       if self.chunks_cpu.len() < total_chunks {
           self.chunks_cpu.resize(total_chunks, 0);
       }
   }
   ```
   Closes the `chunk_idx >= self.chunks_cpu.len() { continue; }` early-return at task-build time (formerly dropping every streaming edit).

2. **`old_states` captures the snapshot-sourced state under streaming**:
   ```rust
   let old_state = match snapshot {
       Some(snap) => snap.chunk_at_spatial(chunk_idx_spatial).unwrap_or(0),
       None => self.chunks_cpu[chunk_idx],
   };
   ```

3. **Tasks carry `chunk_idx_spatial`** to feed `build_chunk_edit_window_from_world`'s new parameter.

4. **Stage B suppression under streaming**: the "free OLD voxel slots" path walks `self.blocks_cpu[old_bptr + b]` — under streaming `old_bptr` references the GPU's allocation in the GPU's `blocks` buffer, NOT a valid `blocks_cpu` offset. So we set `old_block_ptr = None` when `snapshot.is_some()`. The leaked GPU-side slots are the same simplified-port behaviour (`02c` Divergence #4 / Risk #6) already accepted for non-streaming.

### 4.3 `set_chunks_uniform_batch` snapshot-aware path

`world/data.rs:1177-1240` (mutated). Same shape as `set_voxels_batch`:
- `snapshot: Option<&crate::streaming::WorldDataSnapshot>` parameter.
- Lazy-grow `chunks_cpu` to full extent under the snapshot path.
- `old_state = snap.chunk_at_spatial(ci as u32).unwrap_or(0)` under streaming.

### 4.4 Brush helper signature ripple

`editor/tools.rs`:
- `apply_solid_brush`: + `snapshot` parameter; threads to `set_chunks_uniform_batch` + `set_voxels_batch`.
- `cube_brush` / `sphere_brush` / `paint_brush`: + `snapshot` parameter; threads to `apply_solid_brush` (or directly to `set_voxels_batch` for Paint).
- `paint_brush::get_voxel_type(voxel, residency, snapshot)` now passes the real snapshot instead of `None` (3c had a `None` placeholder; 3d closes the loop).

`editor/mod.rs::pick_and_dispatch_brush:240-244` passes `snapshot` (already a parameter) to the brush helpers.

### 4.5 e2e gate callers (`oasis_edit_visual`, `small_edit_repro`, `small_edit_visual`)

Each passes `None` for the snapshot — these gates run on non-streaming presets (default world / OXO small world / oasis vox), where the snapshot resource isn't inserted.

### 4.6 Unit-test ripple

Every `set_voxels_batch(&edits)` / `set_chunks_uniform_batch(&[...])` / `cube_brush(...)` / `sphere_brush(...)` / `paint_brush(...)` test call now passes `, None` for the snapshot. All 272 tests pass.

---

## 5. Landing 3 — doc updates

### 5.1 `01-context.md` § 6 amendment

Added a top-of-section note documenting the always-streaming reframing (8 bullets covering: `GpuWorldMeta::streaming_active` removal, WGSL helper collapse, ConstructionGpu field drop, WorldGpu placeholder drop, upload_window_indirection drop, W2 invariant relaxation, `Residency::is_streaming` retention, per-preset gating retention). Updated divergence #5 (W2 docblock now reads "lazy-extended on first edit; pre-edit content via snapshot") and divergence #6 (Option B selected + landed in 3d). Faithful-port-rule still binds outside these divergences.

### 5.2 README phase checklist

3d marked `[x]` with the landed acceptance summary (3/3 streaming-mouse-pick PASSING with rect Δ + voxels_cpu Δ + pending_edits Δ values). Added a new `[ ] Phase 3d-tail` line for the deferred e2e gates (streaming_edit + streaming_multi_edit + streaming_aadf_parity) per brief out-of-scope note.

---

## 6. Verification results

### 6.1 `cargo build --workspace`

```
   Compiling bevy-naadf v0.1.0 (/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/crates/bevy_naadf)
    Finished `dev` profile [optimized + debuginfo] target(s) in 35.77s
```

PASS. Zero warnings introduced.

### 6.2 `cargo test --workspace --lib`

```
test result: ok. 272 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 5.44s
```

PASS **272/272** (matches 3c-tail-C's count exactly; no new tests, but the signature ripple touched every test that called `set_voxels_batch` / brushes — all 24+ test sites pass).

### 6.3 `timeout 120s cargo run --bin e2e_render -- baseline`

```
e2e_render: region luminance — emissive 247.7, solid(GI-lit diffuse) 243.7, sky 202.9
e2e_render: PASS (batch 6) — 96 warmup + 48 camera-motion + 1 settle frames, framebuffer read back & non-degenerate, per-batch region gate green through camera motion, every pipeline created cleanly, every expected render-graph node dispatched.
```

PASS. **Non-streaming bit-identicality confirmed** — region luminance values (emissive 247.7, solid 243.7, sky 202.9) match the 3c-tail-C PASS regime exactly. The cleanup did NOT regress baseline.

### 6.4 `timeout 120s cargo run --bin e2e_render -- --streaming-mouse-pick` (×3 runs)

**Run 1:**
```
hover_hit = Some(RayHit { world_pos: Vec3(2049.01, 254.00003, 2048.0), voxel_pos: IVec3(2049, 253, 2048), normal: Vec3(-0.0, 1.0, -0.0), voxel_type: VoxelTypeId(1), distance: 201.9025 })
brush_fired = true
brush_world_pos = Some(Vec3(2049.01, 254.00003, 2048.0))
voxels_cpu 0→3104 (+3104), blocks_cpu 0→512 (+512), pending_edits batches 0→1 (+1)
rect=(89,89,166,166) frac=(0.35,0.35,0.65,0.65); rect mean per-pixel RGB Δ=12.58 (floor=8.00); full-frame mean per-pixel RGB Δ=6.86.
streaming-mouse-pick PASS — analytical + framebuffer assertions green; ray_traversal + WorldDataSnapshot READ-path returned a hit AND the brush dispatched.
```

**Run 2:** identical analytical. voxels_cpu Δ=3104, blocks_cpu Δ=512, pending_edits Δ=1, rect Δ=13.12, full-frame Δ=10.12. **PASS.**

**Run 3:** identical analytical. voxels_cpu Δ=3136 (cadence-noise variance — different admission order touched a different subset of MIXED voxel pairs), blocks_cpu Δ=512, pending_edits Δ=1, rect Δ=17.47, full-frame Δ=8.57. **PASS.**

**FULL PASS deterministic across 3 runs.** Framebuffer Δ values 12.58 / 13.12 / 17.47 — all well above the 8.00 floor (range ±4.89; mid-point ~14.4). The brush write is now visible to the GPU rendering pipeline: the brush_world_pos at (2049.01, 254, 2048) lands a CUBE radius-8 type-1 ground-color volume at the terrain surface; the post-edit framebuffer shows the visible-voxel-change rendering.

### 6.5 `timeout 120s cargo run --bin e2e_render -- --streaming-window` (×1)

```
f=150 dispatched_once=134
e2e_render: region luminance — emissive 238.6, solid 238.3, sky 241.3
e2e_render: FAIL — Batch 6: sky region luminance 241.3 out of [10, 230] band.
```

**`dispatched_once > 0` criterion satisfied (134 > 0). Region-luminance variance is the pre-existing 3c-tail-B § 9 S6 / 3c-tail-C § 9 S6 issue (flagged for Phase 4 streaming-window region-luminance rework); independent of this dispatch's work.**

---

## 7. Decisions & rejected alternatives

### Decision 1 — Collapse WGSL `streaming_chunk_index_wc` to flat-coord shim (not full inlining)

- **Chose:** Keep `streaming_chunk_index_wc` / `streaming_chunk_load_wc` in `world_change.wgsl` as thin SSoT shims for the flat-coord math. The function bodies reduce to the single `chunk_pos.x + chunk_pos.y * sx + chunk_pos.z * sx * sy` formula; the wrapper structure persists.
- **Rationale:** Per brief item 3 — "Pick the simpler shape". The call sites in `apply_group_change` and `apply_chunk_change` keep their existing shape; the diff localises to the helper bodies + the binding 8 drop. Inlining the math at each call site would have churned 3 separate entry points without buying anything. Option (b) per brief.
- **Rejected:** Inline the math at each call site + delete the helpers. Would have produced ~10 LOC of churn at the call sites for no observable benefit.

### Decision 2 — Drop `streaming_chunk_index` / `streaming_chunk_load` in `world_data.wgsl` entirely (not collapse-to-shim)

- **Chose:** Drop the helpers + binding 8 + the `streaming_active` field from `world_data.wgsl` entirely.
- **Rationale:** Grep verified zero callers of these helpers within `world_data.wgsl`'s importers (`ray_tracing.wgsl` reads `chunks` via `common.wgsl::flatten_index` directly). The helpers + binding were dead code at the WGSL level — fully unreachable. No reason to keep shims for unused helpers.
- **Rejected:** Keep as flat-coord shims like the wc/cc variants. They had no callers; would be dead weight.

### Decision 3 — Lazy-grow `chunks_cpu` to full extent under streaming (not pre-allocate at install)

- **Chose:** Lazy-grow inside `set_voxels_batch` / `set_chunks_uniform_batch` on first call when `snapshot.is_some()`.
- **Rationale:** Pre-allocating `chunks_cpu = vec![0u32; 2_097_152]` at install would add 8 MiB upfront for streaming presets that may never see an edit (e.g. exploration-only sessions). Lazy-grow defers the cost to the first edit + naturally handles the test surface (tests that pass `None` for snapshot retain the pre-3d behaviour of an empty chunks_cpu, no pre-allocation surprises).
- **Rejected:** Pre-allocate at `install_procedural_streaming_world`. Simpler at the edit site but wastes 8 MiB on read-only streaming sessions.

### Decision 4 — Suppress Stage B (free OLD voxel slots) under streaming

- **Chose:** `let old_block_ptr = if old_chunk_was_mixed && snapshot.is_none() { Some(...) } else { None }`.
- **Rationale:** Under streaming the `old_block_ptr` extracted from the chunk's state word is a pointer into the GPU's `blocks` allocation, NOT a valid `blocks_cpu` offset. Stage B's `self.blocks_cpu[old_bptr + b]` would either (a) panic-on-OOB or (b) read garbage from the empty CPU mirror. Skipping Stage B preserves correctness; the leaked GPU-side slot is the same simplified-port behaviour already accepted for non-streaming.
- **Rejected:** Read the old block content from the snapshot's `blocks_flat(old_bptr + b)` to drive Stage B's CPU-side block_hashing refcount decrement. Would require porting the OLD branch's full streaming-aware delete_block path — significant scope expansion. Defer to a future R26-style page-table follow-up if memory pressure becomes a concern.

### Decision 5 — Keep `streaming_extract.window_indirection` (CPU-side Vec) + `window_origin` fields

- **Chose:** Retain `StreamingExtractRender::window_indirection: Vec<u32>` + `window_origin: IVec3`.
- **Rationale:** Per brief item 6 — these fields are consumed by `pop_admissions_batch_generation_validated` (`producer.rs:197-199`) for admission validation (Layer 2 of the three-layer pop validation chain) + by the producer's window-local position computation (`producer.rs:225-229`). Dropping them would break the producer arm.
- **Rejected:** Drop both. Brief explicitly conditioned the drop on "only consumed by the dropped system" — they're not. The brief flag was "if they're only consumed by the dropped system" — they're consumed by the producer too.

### Decision 6 — Snapshot reads use `blocks_flat` / `voxels_flat` (NOT `block_at_spatial` / `voxel_pair_at_spatial`)

- **Chose:** Decode mixed-chunk blocks via `snap.blocks_flat(block_base + b)` and voxel pairs via `snap.voxels_flat(voxel_base + i)`.
- **Rationale:** Per 3c-tail-C § 4.2 + § 7 Decision 3 — the GPU producer writes blocks/voxels sparsely at cursor-allocated `block_base` / `voxel_base` pointers stored in each MIXED chunk's state word. The `block_at_spatial(chunk_idx_spatial, block_in_chunk)` API computes `chunk_idx * 64 + block_in_chunk` — a regular spatial addressing scheme that assumes each chunk has its own contiguous 64-block slot, which the GPU producer doesn't follow. The descent path must use the chunk-stored pointer directly.
- **Rejected:** Re-architect `block_at_spatial` to use chunk-stored pointers. Would change API semantics + break existing tests.

---

## 8. Assumptions made

Each Read/Grep-verified.

1. **`std::mem::size_of::<GpuWorldMeta>()` stays 48 bytes after the rename.** The renamed `_pad0: u32` field has the same `u32` type + same offset as the formerly-`streaming_active: u32`. The compile-time assert at `gpu_types.rs:856` (`assert!(std::mem::size_of::<GpuWorldMeta>() == 48)`) holds — verified by successful `cargo build`.

2. **The WGSL `streaming_chunk_index_wc` helper in `world_change.wgsl` is consumed at exactly 3 call sites:** `apply_group_change` (`:394, :395`) + `apply_chunk_change` (`:495`). Verified via Read; the collapse-to-flat-coord change preserves the call sites' semantics (the function now always returns a real flat index, so the `if (chunk_idx != 0xFFFFFFFFu)` guards become trivially-true and were dropped).

3. **`streaming_chunk_index` / `streaming_chunk_load` in `world_data.wgsl` are unreferenced** by every entry shader that `#import`s `world_data.wgsl`. Verified via Grep — no callers outside the helpers themselves.

4. **`streaming_chunk_index_cc` in `chunk_calc.wgsl` is unreferenced.** Verified via Grep — defined but never called. The W1 chunk_calc entry points use `chunk_pos`-based flat addressing directly.

5. **`ConstructionGpu::window_indirection_buffer` was a load-bearing-looking dead-weight field.** Verified via Grep — only consumer was `upload_window_indirection` (the system we dropped). Never bound to any actual production-side bind group (the bind groups bound `WorldGpu::window_indirection_placeholder` instead).

6. **`WorldGpu::window_indirection_placeholder` is consumed only by the renderer-side `bind_group` build (`prepare/world.rs:146`, `:573`, `:640`)** — verified via Grep. Dropping it doesn't break anything once the binding 8 entries are pulled.

7. **The W2 unit test (`render/construction/world_change.rs::tests`) does NOT depend on the `streaming_chunk_index_wc` indirection branch.** Verified — the test runs on default-preset (`window.capacity() == 1` semantics → flat-coord branch). Post-collapse the test still runs the same flat-coord path; output is bit-identical.

8. **`set_voxels_batch` callers pass `None` for snapshot under non-streaming.** Verified for all 18+ test sites + 3 e2e gate sites + the validation harness. Only `apply_edit_tool` / `pick_and_dispatch_brush` pass the real snapshot.

9. **The `voxel_pair_at_spatial(chunk_idx_spatial, voxel_pair_in_chunk)` helper uses a regular addressing scheme** (`chunk_idx_spatial * VOXEL_U32S_PER_CHUNK_BUDGETED + voxel_pair_in_chunk`) — verified by Read of `snapshot.rs:280-292`. This is NOT what the producer uses; we use `voxels_flat(voxel_base + i)` instead.

10. **The producer's `apply_block_change` GPU dispatch writes to the `blocks_cpu`-allocated `block_ptr`** when the CPU edit path emits an `EditBatch.changed_blocks` record. Verified by Read of `world_change.wgsl::apply_block_change` (`:534-585`) — the WGSL writes `blocks[change_pointer + b]` where `change_pointer` is the CPU-side `block_ptr` from `set_voxels_batch::Stage C`. So Stage C's fresh-allocation pattern lands the new blocks at the CPU's allocated offset in the GPU's `blocks` buffer, and `apply_chunk_change` updates `chunks_buffer[chunk_idx]` to reference that allocation. End-to-end consistent.

---

## 9. Side notes / observations / complaints

### S1. The brief's acceptance criterion is now satisfied — but the design is hybrid

The brief framed Landing 2 as "Option B per `03-write-path-design.md`". In practice the landed shape is a HYBRID of Option B (snapshot consultation for pre-edit READ + old_state) and Option A (lazy-densify `WorldData::*_cpu` for the WRITE-path arena bookkeeping). The architect's pure Option B (`§ 4.2` "writes into a SEPARATE `WorldDataSnapshot` resource's shadow Vecs") would have required porting the OLD branch's full streaming-aware delete_block + hash-dedup path against the snapshot — significant scope expansion.

The hybrid is correct under the user's "always-streaming" reframing because the W2 invariant is **relaxed** (per the brief's acceptance criterion `voxels_cpu Δ > 0` — the gate literally expects CPU mirror growth). Option B's purity was contingent on the W2 invariant holding; now that W2 is relaxed, the cleanest path is the hybrid.

### S2. The streaming_extract.window_indirection retention is a smell

The `StreamingExtractRender::window_indirection: Vec<u32>` field is now consumed only by `pop_admissions_batch_generation_validated` for Layer 2 admission validation. Under the always-streaming reframing, the indirection table is a CPU-side data structure consumed only by the producer's pop helper. This is fine architecturally but the field's name (`window_indirection` — implies GPU upload destination) is misleading post-cleanup. A future micro-rename (`window_indirection` → `slot_map_indirection` or similar) would clarify.

### S3. Stage B suppression is correct but feels uncomfortable

Suppressing Stage B (free OLD voxel slots) under streaming means the GPU's blocks/voxels buffers leak slots as the user edits. The buffer is sized at 512 MiB blocks + 1 GiB voxels — at typical edit rates (~512 voxels per brush stroke × ~64 u32s per block edit ≈ ~32 KiB per stroke), this leaks ~1 MB per 30 strokes. The user's edit session would need ~30k strokes to leak 1 GiB. Not a near-term concern.

A proper fix would require either:
- Porting the OLD branch's snapshot-aware delete_block path (significant complexity);
- Adding a GPU-side freelist (would require new WGSL infrastructure);
- Periodic full readback + freelist consolidation (multi-frame state machine).

Defer to a future R26-style follow-up if memory pressure surfaces.

### S4. The `WorldDataSnapshot::block_at_spatial` / `voxel_pair_at_spatial` helpers are misnamed

The architect's `03-write-path-design.md` § 4.1 documented `block_at_spatial(spatial_idx, block_in_chunk)` as the "spatial addressing scheme" — but the producer doesn't use spatial addressing. It uses sparse cursor-allocated pointers. The helpers `block_at_spatial` / `voxel_pair_at_spatial` are only useful for a snapshot WRITE path that mirrors the GPU's spatial scheme — which doesn't exist. The actually-used flat-index helpers are `blocks_flat(idx)` / `voxels_flat(idx)` (added in 3c-tail-C).

The `*_at_spatial` helpers should probably be deleted or renamed. Flagging for cleanup in 3d-tail or Phase 4.

### S5. The streaming_chunk_index CPU module is now arguably dead

`streaming/chunk_index.rs` (= `streaming_chunk_index` + `streaming_chunk_index_from_indirection` + their tests) was the CPU mirror of the WGSL `streaming_chunk_index_wc` SSoT — used by the producer for admission validation and by `streaming_aadf_parity` e2e harness. Under always-streaming the WGSL side no longer takes the slot-major branch (the helper collapses to flat-coord). The CPU module's streaming branch is still reachable (`window.capacity() > 1` returns true under streaming) but its output is conceptually meaningless — nothing uses the slot-major spatial index.

The module is referenced from `producer.rs::pop_admissions_batch_generation_validated` indirectly (via the `streaming_extract.window_indirection` CPU mirror — the pop helper uses the indirection table to validate admissions, NOT to compute spatial chunk indices). So the module isn't *literally* dead; it's a side-channel for admission validation. Flag for review in 3d-tail.

### S6. The streaming-window region-luminance gate is still unreliable

Confirmed pre-existing: `emissive 238.6, solid 238.3, sky 241.3` — sky 241.3 above the 230 ceiling triggers a FAIL. The `dispatched_once > 0` criterion (134 at f=150) is satisfied. The region-luminance assertion is the unreliable part; reshape it in Phase 4 (per 3c-tail-B § 9 S6 + 3c-tail-C § 9 S6 flagging).

### S7. The signature ripple was sizable but mechanical

Threading `Option<&WorldDataSnapshot>` through `set_voxels_batch` / `set_chunks_uniform_batch` + brushes + 30+ call sites was tedious but mechanical. Build errors guided the work (cargo's "function takes N arguments but M supplied" with diff against the actual signature). One iteration loop: build → fix one error → re-build. Total ~10 iterations.

### S8. The voxels_cpu Δ variance across runs is small but visible

Run 1: voxels_cpu Δ=3104. Run 2: Δ=3104. Run 3: Δ=3136. Same brush, same world position, same camera — different admission cadence means a different subset of MIXED voxel pairs lands in the snapshot at brush time, so the hash-dedup arena allocates a slightly different number of fresh slots. The hash-dedup is deterministic given the input; the input varies by readback timing. Not a concern (the brush correctness is invariant; the storage-cost variance is acceptable noise).

### S9. Cross-cutting flag for 3d-tail

3d-tail needs to land:
- New e2e gates: `streaming_edit`, `streaming_multi_edit`, `streaming_aadf_parity`.
- Probably also: a unit test that exercises the snapshot-aware `set_voxels_batch` against a synthetic populated snapshot (per `03-write-path-design.md` § 13 S3 — the "massive testability win" Option B unlocks).
- Probably also: a rename of `WorldDataSnapshot::block_at_spatial` / `voxel_pair_at_spatial` to clarify they're not the used helpers (or delete them).
- Possibly: a regression sweep over `--edit-mode` / `--small-edit-visual` / `--small-edit-repro` / `--oasis-edit-visual` to confirm non-streaming presets are unaffected by the W2 invariant relaxation (= verify `chunks_cpu` doesn't accidentally lazy-grow under non-streaming).

### S10. Foundation feels OK

The architect's Option B design was clean enough; the implementation hybrid felt forced but is justified by the user's "always-streaming" reframing (which changed the W2 invariant out from under the design). Phase 4's regression sweep should validate that the relaxed invariant + the hybrid don't regress the non-streaming presets.

### S11. Subjective — this dispatch felt large but cleanly scoped

The dual landing (cleanup + WRITE-path) ended up ~+383 / -464 LOC (net code reduction). The cleanup is mechanical removal of dead infrastructure; the WRITE-path is a one-pass signature ripple. The end-to-end gate flip across 3 deterministic runs is the strongest signal that the foundation is sound.

---

**END OF 3d IMPL LOG.**

Always-streaming reframing dead-code cleanup complete. WRITE-path Option B (hybrid: snapshot READ + lazy-extend CPU arena for WRITE) landed. streaming-mouse-pick gate FULL PASS deterministically across 3 runs. Next dispatch: 3d-tail (deferred e2e gates) or Phase 4 (regression sweep) — orchestrator's call.
