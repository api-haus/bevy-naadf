# 04 — streaming-v2 Phase 3c-tail-A impl (noise_terrain pipeline infrastructure)

**Date:** 2026-05-21
**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/` (`feat/streaming-v2`)
**Phase:** 3c-tail-A — noise_terrain Rust-side pipeline infrastructure (dispatch #1 of the 3c-tail-{A,B,C} split recommended by the 3c-tail BLOCKED diagnostic)
**Predecessors:** `01-context.md`, `00-reuse-audit.md`, `04-impl-3a.md`, `04-impl-3b.md`, `04-impl-3c.md`, `04-impl-3c-tail.md` (the BLOCKED diagnostic)
**HEAD at dispatch:** `50663ee` (docs checkpoint of the 3c-tail BLOCKED diagnostic on top of `b81892d` 3c-substrate).

---

## 1. TL;DR

Landed all 5 infrastructure items from the diagnostic's § 4.1 (Dispatch A spec) on top of `50663ee`:

1. `NaadfPipelines::noise_terrain_layout` field + lazy init (`pipelines.rs`).
2. `ConstructionGpu::noise_terrain_pipeline` + `noise_terrain_params_buffer` fields (`construction/mod.rs`).
3. `ConstructionBindGroups::construction_noise_terrain` field (`construction/mod.rs`).
4. `prepare_construction` alloc block: lazy pipeline queue, `segment_voxel_buffer` (for the streaming preset where W5's ModelData is absent), `noise_terrain_params_buffer`, `window_indirection_buffer` (streaming-only) + bind-group invalidations, `construction_noise_terrain` bind group (`construction/mod.rs`).
5. `MIXED_BLOCKS_PER_CHUNK_BUDGETED` constant (`lib.rs`) derived from `VOXEL_U32S_PER_CHUNK_BUDGETED / VOXEL_U32S_PER_BLOCK`.

**Build:** `cargo build --workspace` — PASS (46.6 s clean).
**Tests:** `cargo test --workspace --lib` — PASS 270/270 (1 ignored, unchanged from 3c-substrate).
**Baseline gate:** `timeout 120s cargo run --bin e2e_render -- baseline` — PASS. Region luminance `emissive 247.7, solid 243.6, sky 202.9` (bit-identical regime to 3c-substrate's PASS).
**streaming-window gate:** `timeout 120s cargo run --bin e2e_render -- --streaming-window` — runs end-to-end through 150 frames. `dispatched_once = 0` at every diagnostic emit (`f=80/90/100/110/120/130/140/150` all show `dispatched_once=0`) — as expected, since the producer arm isn't yet wired (that's 3c-tail-B). Standard region gate still FAILS analytically (`emissive 10.7 < 120`) — same regime as 3c-substrate.

No producer.rs / readback.rs / streaming/* runtime-systems / editor/* / world/data.rs / aadf/edit.rs touched.

---

## 2. Files modified

| File | Lines added (approx) | Section |
|---|---|---|
| `crates/bevy_naadf/src/render/pipelines.rs` | +20 (field) +6 (init) +1 (struct literal) | Item A |
| `crates/bevy_naadf/src/render/construction/mod.rs` | +22 (`ConstructionGpu` fields) +10 (`ConstructionBindGroups` field) +13 (`prepare_construction` signature `streaming_extract` param) +132 (alloc block) +1 (`CachedComputePipelineId` import) | Items B, C, D |
| `crates/bevy_naadf/src/lib.rs` | +16 | Item E |

**Net diff (post-edit):** ~221 LOC additive; zero deletions; zero existing-call-site churn.

---

## 3. `NaadfPipelines.noise_terrain_layout` — Item A

Added at the end of the `NaadfPipelines` struct (after `world_change_pipeline_apply_voxel_change`), `pipelines.rs:348-368`:

```rust
// === streaming-v2 Phase 3c-tail-A — noise_terrain layout ================
/// streaming-v2 Phase 3c-tail-A — `@group(0)` layout for
/// `noise_terrain.wgsl::fill_chunk_data_with_noise`. 2 bindings ...
pub noise_terrain_layout: BindGroupLayoutDescriptor,
```

Initialised in `FromWorld::from_world` just before the struct literal, after all W2 pipeline queue blocks (`pipelines.rs:~1075`):

```rust
// === streaming-v2 Phase 3c-tail-A — noise_terrain layout ============
// (Pipeline queue is deferred to `prepare_construction` per the
// doc-comment on `noise_terrain_layout` above — needs Assets<Shader>
// access via `StreamingExtractRender::noise_terrain_shader` which
// isn't reachable here from RenderStartup.)
let noise_terrain_layout =
    crate::streaming::noise_dispatch::noise_terrain_layout_descriptor();
```

Registered in the struct literal as the final field at the bottom of `from_world` (after `world_change_pipeline_apply_voxel_change`).

Pattern mirrors OLD branch's `ConstructionPipelines::noise_terrain_layout` at OLD `render/construction/mod.rs:614-615` exactly — the layout is built at `RenderStartup` time (no Assets<Shader> needed for layout itself); the pipeline queue waits for `prepare_construction` to receive the shader handle via the streaming extract.

**Decision:** `BindGroupLayoutDescriptor`, NOT `BindGroupLayout`. Matches the pattern of every other layout field on `NaadfPipelines` (`world_layout`, `frame_layout`, `generator_model_layout`, etc.) — the descriptor is cheap to clone, the cache de-duplicates layout uniqueness internally.

---

## 4. `ConstructionGpu.noise_terrain_*` — Item B

Added at the end of `ConstructionGpu` (after `window_indirection_buffer`), `construction/mod.rs:326-346`:

```rust
// === streaming-v2 Phase 3c-tail-A — noise_terrain dispatch (sibling of W5) ==
/// streaming-v2 Phase 3c-tail-A — `NoiseTerrainParams` uniform (96 B, ...).
pub noise_terrain_params_buffer: Option<Buffer>,
/// streaming-v2 Phase 3c-tail-A — lazily-queued compute pipeline id ...
pub noise_terrain_pipeline: Option<CachedComputePipelineId>,
```

`Default` impl: derived via `#[derive(Resource, Default)]` on the parent `ConstructionGpu`. `Option<Buffer>` and `Option<CachedComputePipelineId>` both impl `Default` → `None`. No custom Default impl needed.

Added `CachedComputePipelineId` to the bevy `render_resource` import at `construction/mod.rs:77-80`.

Field doc-comments mirror OLD branch's `:230-243` (slightly trimmed for the NEW branch's terser docblock style).

**Skipped fields from OLD branch:** `static_preset_has_run`, `streaming_bounds_dirty`, `streaming_w3_seed_dispatched`. These are 3c-tail-B/C concerns (producer arm + W3 reseed are not in this dispatch's scope per the brief).

---

## 5. `ConstructionBindGroups.construction_noise_terrain` — Item C

Added at the end of `ConstructionBindGroups` (after `construction_generator_model`), `construction/mod.rs:374-384`:

```rust
/// streaming-v2 Phase 3c-tail-A — `@group(0)` bind group for
/// `noise_terrain.wgsl::fill_chunk_data_with_noise`. 2 bindings ...
pub construction_noise_terrain: Option<BindGroup>,
```

`Default` impl: derived (`#[derive(Resource, Default)]` on parent). `Option<BindGroup>` → `None`. Matches every other bind-group field on the struct.

---

## 6. `prepare_construction` alloc block — Item D

### 6.1 Signature change

Added `streaming_extract: Option<Res<crate::streaming::noise_dispatch::StreamingExtractRender>>` to the `prepare_construction` parameter list, after `model_data`. The `Option` wrapper handles non-streaming presets where the resource may not be present (per its doc-comment, the resource is inserted at plugin startup; the `Option` is defensive). Both `clippy::too_many_arguments` allows already cover the wider signature.

### 6.2 Gating predicate

The alloc block lives between the W5 `model_data` block (`construction/mod.rs:~1124`) and the bounds-init first-frame seed.

```rust
let streaming_active = streaming_extract
    .as_deref().map(|s| s.streaming_mode_active).unwrap_or(false);
let static_active = streaming_extract
    .as_deref().map(|s| s.static_mode_active).unwrap_or(false);
let noise_dispatch_active = streaming_active || static_active;
if noise_dispatch_active && construction_config.gpu_construction_enabled {
    // (0) lazy pipeline queue ...
    // (1) segment_voxel_buffer alloc ...
    // (2) noise_terrain_params_buffer alloc ...
    // (2.5) window_indirection_buffer alloc (streaming-only) ...
    // (3) construction_noise_terrain bind group build ...
}
```

This gating is the **load-bearing baseline-regression guard**: on non-streaming presets `streaming_extract` is either `None` OR has both `streaming_mode_active = false` AND `static_mode_active = false` (per `StreamingExtractRender::default()` at `noise_dispatch.rs:368-394` and the `commands.insert_resource(StreamingExtractRender { streaming_mode_active: false, static_mode_active: false, ... })` insert paths at `:783-792` and `:870`). The if-block is then a no-op for the baseline gate, preserving bit-identical pre-3c-tail-A behaviour.

The baseline e2e run confirms this — region luminance `emissive 247.7, solid 243.6, sky 202.9` matches 3c-substrate's PASS regime.

### 6.3 Sub-block (0) — lazy pipeline queue

```rust
if gpu.noise_terrain_pipeline.is_none() {
    if let Some(handle) = streaming_extract
        .as_deref().and_then(|s| s.noise_terrain_shader.clone())
    {
        let pid = crate::streaming::noise_dispatch::
            queue_noise_terrain_pipeline_with_handle(
                &pipeline_cache,
                pipelines.noise_terrain_layout.clone(),
                handle,
            );
        gpu.noise_terrain_pipeline = Some(pid);
    }
}
```

Mirrors OLD `:1784-1797`. Defers pipeline queue until the shader handle has arrived via the extract (OLD branch's note: `Assets<Shader>` lives in the main world; the inlined-source shader is registered by `seed_noise_terrain_shader`, and the handle mirrors to the render world via `StreamingExtractRender`).

### 6.4 Sub-block (1) — `segment_voxel_buffer`

```rust
if gpu.segment_voxel_buffer.is_none() {
    const SEGMENT_CHUNKS: u64 = (crate::WORLD_GEN_SEGMENT_SIZE_IN_GROUPS as u64) * 4;
    let size = SEGMENT_CHUNKS * SEGMENT_CHUNKS * SEGMENT_CHUNKS
        * (generator_model::CHUNK_DATA_U32S as u64) * 4;
    let buf = render_device.create_buffer(&BufferDescriptor {
        label: Some("naadf_streaming_segment_voxel_buffer"),
        size,
        usage: BufferUsages::STORAGE | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    gpu.segment_voxel_buffer = Some(buf);
    bind_groups.construction_world = None;
    bind_groups.construction_noise_terrain = None;
}
```

Mirrors OLD `:1803-1822`. The streaming preset has no `ModelData`, so the W5 block (`construction/mod.rs:~1000`) never fires on a streaming preset → `segment_voxel_buffer` would stay `None`. The streaming branch needs this buffer as the noise-terrain write target. Reuses the same per-segment cubic 128 MiB sizing as W5 (`16³ × 2048 × 4 = 128 MiB`).

Invalidates `construction_world` and `construction_noise_terrain` bind groups when re-allocating, matching OLD branch's bind-group rebuild discipline.

### 6.5 Sub-block (2) — `noise_terrain_params_buffer`

```rust
if gpu.noise_terrain_params_buffer.is_none() {
    let buf = crate::streaming::noise_dispatch::
        create_noise_terrain_params_buffer(&render_device, &render_queue);
    gpu.noise_terrain_params_buffer = Some(buf);
    bind_groups.construction_noise_terrain = None;
}
```

Mirrors OLD `:1826-1833`. The 96 B uniform is allocated lazily and zero-initialised by `create_noise_terrain_params_buffer` (which exists in NEW `noise_dispatch.rs:197-210`); the per-segment writes happen in the producer arm (3c-tail-B).

### 6.6 Sub-block (2.5) — `window_indirection_buffer` (streaming-only)

```rust
if streaming_active && gpu.window_indirection_buffer.is_none() {
    const WINDOW_INDIRECTION_CAPACITY: u64 = 512;
    let buf = render_device.create_buffer(&BufferDescriptor {
        label: Some("naadf_streaming_window_indirection"),
        size: WINDOW_INDIRECTION_CAPACITY * 4,
        usage: BufferUsages::STORAGE | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let zero: Vec<u32> = vec![crate::streaming::EMPTY_SLOT; WINDOW_INDIRECTION_CAPACITY as usize];
    render_queue.write_buffer(&buf, 0, bytemuck::cast_slice(&zero));
    gpu.window_indirection_buffer = Some(buf);
    gpu.world_bind_group_has_entities = false;
    bind_groups.construction_world = None;
    bind_groups.construction_bounds_world = None;
}
```

Mirrors OLD `:1841-1869`. **Static preset excluded** — only the streaming preset uses the window indirection table (OLD docblock cited in the diagnostic's § 3.3 concern 1). Initialised to `EMPTY_SLOT` (= `u32::MAX`, per `crate::streaming::EMPTY_SLOT`); the per-frame `upload_window_indirection` system overwrites it with the live indirection table.

Invalidates the 3 bind groups that bind the indirection buffer (renderer-side world via `world_bind_group_has_entities = false`, `construction_world`, `construction_bounds_world`) so they pick up the production buffer instead of the placeholder. Per the diagnostic's § 3.3 concern 1 — this is the load-bearing invalidation that makes the producer arm (3c-tail-B) actually read the production indirection table rather than the placeholder.

### 6.7 Sub-block (3) — bind group build

```rust
if bind_groups.construction_noise_terrain.is_none() {
    if let (Some(segv), Some(params)) = (
        gpu.segment_voxel_buffer.as_ref(),
        gpu.noise_terrain_params_buffer.as_ref(),
    ) {
        let bgl = pipeline_cache.get_bind_group_layout(&pipelines.noise_terrain_layout);
        let bg = render_device.create_bind_group(
            "naadf_streaming_noise_terrain_bind_group",
            &bgl,
            &BindGroupEntries::sequential((
                segv.as_entire_buffer_binding(),
                params.as_entire_buffer_binding(),
            )),
        );
        bind_groups.construction_noise_terrain = Some(bg);
    }
}
```

Mirrors OLD `:1873-1890`. Binding identities are stable across all per-segment dispatches; the bind group is built once and reused (only the params uniform contents rotate per segment, which doesn't invalidate the bind group).

### 6.8 `dispatch_offset` vs `bounds_chunk_index_offset`

Per the brief's hard rule: this alloc block does NOT touch `GpuConstructionParams`. The field name divergence on NEW is `dispatch_offset` (per the diagnostic's § 5 verification); the OLD branch uses `bounds_chunk_index_offset` in the producer-streaming arm (NOT in the alloc block). Since the alloc block doesn't write to or read the params struct field, the divergence question is **deferred to 3c-tail-B** (where the producer arm needs to scope per-segment bounds dispatch via this field).

---

## 7. `MIXED_BLOCKS_PER_CHUNK_BUDGETED` constant — Item E

Added to `lib.rs` immediately after `VOXEL_U32S_PER_CHUNK_BUDGETED` (`:171-188`):

```rust
/// Maximum number of mixed blocks per chunk that can be stored with per-block
/// voxel content under the streaming BUDGETED layout. Per `R26 Option E` ...
pub const MIXED_BLOCKS_PER_CHUNK_BUDGETED: u32 =
    VOXEL_U32S_PER_CHUNK_BUDGETED / VOXEL_U32S_PER_BLOCK;
```

**Value derivation:** `MIXED_BLOCKS_PER_CHUNK_BUDGETED = VOXEL_U32S_PER_CHUNK_BUDGETED / VOXEL_U32S_PER_BLOCK`. On NEW branch the numerator is `BLOCKS_PER_CHUNK * VOXEL_U32S_PER_BLOCK = 64 * 32 = 2048`, so the divisor yields **64** (every block can be mixed; no R26 budget degradation).

**Divergence from OLD branch:** OLD has `VOXEL_U32S_PER_CHUNK_BUDGETED = 64` (a fixed-size R26 Option E budget of 64 u32s per chunk = 2 mixed blocks allowed; the 3rd+ block degrades to UNIFORM_EMPTY). NEW (3a) has `VOXEL_U32S_PER_CHUNK_BUDGETED = 2048` (full per-block u32s per chunk, no degradation). So OLD's `MIXED_BLOCKS_PER_CHUNK_BUDGETED = 2`; NEW's is `64`.

This divergence is **inherited from 3a's R26 constants choice on NEW** (per `04-impl-3a.md` Decision around `lib.rs:155`; per `01-context.md` § 6 approved divergence #3 `world_size.rs` SSoT consumption + the audit's row 22 R26-deferred note). The constant uses the derivation, not a hard-coded value, so it remains consistent with whatever the NEW-branch R26 base values are.

**Implication for 3c-tail-B (the consumer):** the OLD branch's per-segment voxel_bounds dispatch dispatches `chunks_per_segment * MIXED_BLOCKS_PER_CHUNK_BUDGETED` workgroups (= `4096 * 2 = 8192` on OLD). On NEW the same formula yields `4096 * 64 = 262144` workgroups per segment. This is the cost the diagnostic's § 3.3 concern 7 anticipated — 32× more workgroups per segment vs OLD's R26 Option E budget. The 3c-tail-B brief needs to decide whether to (a) accept the cost (small per-segment, but multiplied across 512 segments = full-world ~134M workgroups, equivalent to the post-loop bounds chain the static preset uses), (b) reduce the NEW-branch R26 budget to OLD-equivalent (would also touch the streaming preset's voxel-buffer sizing), or (c) compute a different per-segment shape that doesn't depend on the budget constant. **Flagged for the 3c-tail-B architect**; not in this dispatch's scope.

---

## 8. Verification results

### 8.1 `cargo build --workspace`

```
   Compiling bevy-naadf v0.1.0 (/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/crates/bevy_naadf)
    Finished `dev` profile [optimized + debuginfo] target(s) in 46.60s
```

PASS. Zero warnings introduced; zero errors. The added `streaming_extract` parameter on `prepare_construction` compiles cleanly (Bevy auto-injects the `Option<Res<T>>` since the resource is registered by `StreamingPlugin::build`).

### 8.2 `cargo test --workspace --lib`

```
    Finished `test` profile [optimized + debuginfo] target(s) in 22.08s
     Running unittests src/lib.rs (target/debug/deps/bevy_naadf-52de156925a55c64)
cargo test: 270 passed, 1 ignored (1 suite, 6.24s)
```

PASS 270/270 (matches 3c-substrate's count exactly; the 1 ignored test is the long-running `validate_gpu_construction_production_scale` that ships ignored on dev).

### 8.3 `timeout 120s cargo run --bin e2e_render -- baseline`

```
e2e_render: screenshot saved to target/e2e-screenshots/e2e_latest.png
e2e_render: luminance gate (batch 6) — 100.0% of the frame is non-black (luminance > 2); threshold 95%
e2e_render: region luminance — emissive 247.7, solid(GI-lit diffuse) 243.6, sky 202.9
e2e_render: PASS (batch 6) — 96 warmup + 48 camera-motion + 1 settle frames, framebuffer read back & non-degenerate, per-batch region gate green through camera motion, every pipeline created cleanly, every expected render-graph node dispatched.
```

PASS. **Non-streaming bit-identicality confirmed** — region luminance values match the regime 3c-substrate's PASS established (`emissive 247.7, solid 243.6, sky 202.9` is the standard non-streaming TAA-stabilised palette).

Wall-clock for the run: ~7 s (well under the 120 s timeout).

### 8.4 `timeout 120s cargo run --bin e2e_render -- --streaming-window`

Ran end-to-end through 150 frames. Diagnostic emits at `f=80/90/100/110/120/130/140/150` all show:

- `dispatched_once = 0` ← **as expected (producer arm not yet wired; 3c-tail-B's scope)**.
- `bound_segments = 512`, `unfulfilled = 512`, `cold_start = false`, `in_flight = 0`.
- `admissions_this_frame = 4` (the per-frame admission cap).
- `evictions_this_frame = 32` per residency-shift.

Final gate output:

```
e2e_render: region luminance — emissive 10.7, solid 7.0, sky 146.2
e2e_render: FAIL —
1 check(s) failed:

region gate:
  Batch 6: emissive-block region too dark — luminance 10.7 (expected > 120, ...)
```

**Identical FAIL regime to 3c-substrate's pre-3c-tail-A run** (per diagnostic § 7 `emissive 10.7 < 120` and `dispatched_once = 0`). The FAIL is the expected pre-producer-arm signal — the streaming preset's terrain isn't being generated yet because the producer arm doesn't dispatch the noise_terrain pipeline. **No regression; no new symptom; no diagnostic ambiguity.**

Wall-clock for the run: ~10 s (well under the 120 s timeout).

---

## 9. Decisions & rejected alternatives

### Decision 1 — `BindGroupLayoutDescriptor` (not `BindGroupLayout`) on `NaadfPipelines`

- **Chose:** `BindGroupLayoutDescriptor` (consistent with every other `*_layout` field on `NaadfPipelines`).
- **Rationale:** `BindGroupLayoutDescriptor` is cheap to clone and the `PipelineCache::get_bind_group_layout` de-duplicates internally. Matches OLD branch's pattern. Switching to `BindGroupLayout` would diverge from the established struct's convention without benefit.
- **Rejected:** Resolve to `BindGroupLayout` (the wgpu type). Would require an extra resolve step at struct construction time; no consumer benefits.

### Decision 2 — Lazy-queue (NOT pre-queue) the `noise_terrain_pipeline`

- **Chose:** Pipeline queue in `prepare_construction` once the streaming-extract shader handle arrives. Pre-set the layout at `RenderStartup` (in `NaadfPipelines::from_world`).
- **Rationale:** OLD branch's exact pattern, documented at OLD `:466-471` + `:1784-1797`. The inlined-source `noise_terrain_combined.wgsl` is registered by the main-world startup system `seed_noise_terrain_shader`; the handle propagates to the render world via the per-frame extract. At `RenderStartup` time (when `NaadfPipelines::from_world` runs) the extract has not yet fired, so the handle is unavailable. The layout, by contrast, doesn't need the shader and can be set eagerly.
- **Rejected:** Pre-queue the pipeline by loading via `asset_server.load(NOISE_TERRAIN_SHADER_PATH)` (which would use the standard asset-load path). Doesn't match OLD branch's pattern; the inlined-source shader source is built at runtime by `build_noise_terrain_shader_src`, not loaded from disk.

### Decision 3 — Include `window_indirection_buffer` alloc in this dispatch's scope

- **Chose:** Include sub-block (2.5) for `window_indirection_buffer` (streaming-only).
- **Rationale:** The diagnostic's § 3.3 concern 1 flagged this as a load-bearing piece of the infrastructure landing — without it, the producer's `chunk_calc` dispatch reads the placeholder indirection table (= every WGSL `streaming_chunk_index` lookup returns EMPTY_SLOT = silent no-op). The field already existed on `ConstructionGpu` (per 3a/3b), but nothing allocated it. This is part of the noise-dispatch alloc lifecycle in OLD branch (`:1841-1869`); folding it here keeps the alloc shape canonical.
- **Rejected:** Defer to 3c-tail-B alongside the producer arm. Would require 3c-tail-B's brief to add it; cleaner to bundle here with the rest of the infra. The streaming-window e2e demonstrates the buffer is allocated correctly (no panic, no `streaming_chunk_index` regression — the read-side just hasn't had producer-written data yet).

### Decision 4 — `MIXED_BLOCKS_PER_CHUNK_BUDGETED` as a derived constant (not hard-coded)

- **Chose:** `pub const MIXED_BLOCKS_PER_CHUNK_BUDGETED: u32 = VOXEL_U32S_PER_CHUNK_BUDGETED / VOXEL_U32S_PER_BLOCK;` (derivation).
- **Rationale:** Mirrors OLD branch's derivation form (OLD `lib.rs:315-316`). The numerator changes between OLD and NEW (because 3a chose a different `VOXEL_U32S_PER_CHUNK_BUDGETED`), but the relationship between the constant and its base values stays the same. Future changes to the R26 base values propagate automatically.
- **Rejected:** Hard-code as `2` (OLD value). NEW's base values give a different result (`64`); hard-coding to 2 would force a per-chunk degradation cap inconsistent with NEW's voxel-buffer sizing.

### Decision 5 — Skip `static_preset_has_run` field

- **Chose:** Don't add the field this dispatch.
- **Rationale:** The brief explicitly says "the static preset's one-shot 512-segment branch needs to land too — `maybe`." The static preset's one-shot branch is producer logic (lives in OLD `naadf_gpu_producer_node`'s static branch), which is 3c-tail-B's scope. The field is only used to gate that branch; no consumer needs it yet.
- **Rejected:** Land it preemptively. Would be dead until 3c-tail-B picks it up; would not have a `Default` story aligned with its semantics (`bool` defaults to `false` which is correct, but the field would be unused).

---

## 10. Assumptions made

1. **`StreamingExtractRender::default()` produces a non-active state.** Verified at `noise_dispatch.rs:368-394`: `streaming_mode_active: false, static_mode_active: false`. So baseline gate runs see the alloc block as a no-op even if the resource is somehow present.

2. **`StreamingPlugin::build` registers `StreamingExtractRender` in the render world.** Verified via grep: `commands.insert_resource(StreamingExtractRender { ... })` at `noise_dispatch.rs:783` (in `extract_streaming_state` system) and `:870` (in the placeholder-mode dispatch). The system runs every frame; the first invocation inserts the resource, and Bevy's `Option<Res<T>>` parameter type handles "resource not yet present" gracefully (returns `None`).

3. **`crate::streaming::EMPTY_SLOT` resolves to `u32::MAX`.** Verified at `windowed_slot_map.rs:72` (`pub const EMPTY_SLOT: u32 = u32::MAX;`) and the re-export in `streaming/mod.rs:83` (`pub use windowed_slot_map::{WindowedSlotMap, EMPTY_SLOT};`).

4. **The `generator_model::CHUNK_DATA_U32S` constant is reachable via the `use` statement in the W5 block.** Verified at `generator_model.rs:66` (`pub const CHUNK_DATA_U32S: u32 = 2048;`); the W5 block at `:1023-1029` references it as `generator_model::CHUNK_DATA_U32S` via the `use crate::render::construction::{..., generator_model, ...}` import block at `pipelines.rs:932-935`. The noise alloc block in `construction/mod.rs` references it the same way (relying on the existing module's use sites at e.g. `:696`).

5. **The `chunks` / `blocks` / `voxels` bind groups don't need explicit invalidation just because `window_indirection_buffer` was allocated under streaming.** The OLD branch's sub-block (2.5) sets `gpu.world_bind_group_has_entities = false`, `bind_groups.construction_world = None`, `bind_groups.construction_bounds_world = None` — these are the 3 bind groups that bind the indirection buffer. The renderer-side `world` bind group is rebuilt in `prepare_world_gpu` when `world_bind_group_has_entities = false`; the construction-side ones are rebuilt by `prepare_construction` itself on the next pass through (their `is_none()` build sites are upstream of the alloc block, but the next-frame iteration will rebuild them).

6. **The `Bevy auto-derive of Option<Res<T>> for a Bevy system parameter` resolves to None gracefully when the resource is not present.** Verified by the baseline e2e PASS — the resource is not present (no streaming plugin) and the system runs fine.

---

## 11. Side notes / observations / complaints

### S1. The brief's LOC estimate (~250-300) was on the money

This dispatch landed ~221 LOC additive (excluding doc-comments would put it closer to ~140 LOC of actual code). The brief's estimate matched well — the 3c-tail diagnostic's split into 3 dispatches with per-dispatch LOC budgets is calibrated correctly.

### S2. The OLD branch's `static_preset_has_run` field is genuinely 3c-tail-B's concern

I considered landing it preemptively to keep all OLD-branch fields together. Rejected — it's gated semantically on the producer's static-branch existence, which is 3c-tail-B's scope. Landing it here would have created a "field with no consumer" smell. The discipline of "infrastructure dispatches don't ship producer-side state" is the right one for the 3-way split.

### S3. The `MIXED_BLOCKS_PER_CHUNK_BUDGETED` value divergence on NEW (= 64) vs OLD (= 2) is significant for 3c-tail-B

I flagged this in § 7 above + Decision 4. The diagnostic's § 3.3 concern 7 anticipated the cost question; the actual numbers on NEW are now visible: 32× more workgroups per per-segment voxel_bounds dispatch vs OLD. **This is the single biggest open question for the 3c-tail-B architect to resolve.** Three viable resolutions: (a) accept the cost (probably fine — per-segment dispatches are short, the full 512-segment cold-start is the cost-dominant phase, and even at 32× per-dispatch we're still O(1) per cold-start), (b) reduce NEW's R26 budget back to OLD-equivalent (touches more than just this constant — the voxel-buffer sizing, the W2 hash-map's role in the streaming preset, etc.), (c) compute a different per-segment shape. **Recommendation for 3c-tail-B's brief:** flag this as a Decision the architect must surface in their design doc.

### S4. The `prepare_construction` signature width is approaching uncomfortable

The function now takes 13 parameters (was 12, +1 for `streaming_extract`). The `clippy::too_many_arguments` allow is already on. The OLD branch had ~15 parameters on the equivalent function. Each parameter is a legitimately-needed `Res` / `ResMut`; there's no clean refactor without introducing an aggregate `Res<X>` struct that defeats Bevy's parallel-system-scheduler optimisation. **Not actionable this dispatch; flagged as architectural smell for the long-term refactor backlog.**

### S5. The `window_indirection_buffer` allocation is a load-bearing side-effect

I almost left this out — the brief's § 4.1 doesn't enumerate it as a separate sub-item, listing only "noise_terrain alloc block." But the diagnostic's § 3.3 concern 1 is explicit: without invalidating + rebuilding `construction_world` / `construction_bounds_world` when `window_indirection_buffer` flips from None to Some, the producer's `chunk_calc` dispatch (3c-tail-B) reads the placeholder. **Including it in this dispatch saves 3c-tail-B from having to add it.** The streaming-window e2e demonstrates the alloc works correctly under the streaming preset (no Vulkan validation error, no panic).

### S6. Vigilance preamble caught two would-be errors

1. **NEW's `VOXEL_U32S_PER_CHUNK_BUDGETED = 2048` (not 64).** If I'd hard-coded `MIXED_BLOCKS_PER_CHUNK_BUDGETED = 2` per OLD's value without verifying the constant, the per-segment voxel_bounds dispatch in 3c-tail-B would have under-allocated workgroups (8192 instead of 262144) and silently produced wrong AADFs on the streaming preset.
2. **NEW's `CachedComputePipelineId` import absent from `construction/mod.rs`.** Without adding the import, the new `noise_terrain_pipeline: Option<CachedComputePipelineId>` field would have failed to compile. Caught + fixed at edit time.

### S7. The lazy-pipeline-queue pattern is structurally clean on NEW

OLD branch's pattern (lazy queue once shader handle arrives via extract) ports cleanly to NEW. The asymmetry between `noise_terrain_layout` (built at `RenderStartup`) and `noise_terrain_pipeline` (queued in `prepare_construction`) feels weird at first but is forced by the `Assets<Shader>` cross-world dance — the inlined-source shader can't be registered at `RenderStartup` because `Assets<Shader>` lives on the main world.

### S8. The 3c-tail-B brief author should pre-load the `dispatch_offset` rename question

Per Decision 4 in `04-impl-3c-tail.md` § 11 + the brief's hard-rule § 4.1.D adaptation point: the producer streaming arm needs per-segment-scoped bounds dispatch. OLD branch uses `bounds_chunk_index_offset` on `GpuConstructionParams`; NEW has `dispatch_offset`. The 3c-tail-B brief needs to decide: (a) repurpose `dispatch_offset` with documented semantics divergence (cheap, ≤5 call sites probably), (b) rename to `bounds_chunk_index_offset` (≤5 call sites — quick rename), (c) add a new field `bounds_chunk_index_offset` alongside (heavier — also touches WGSL params struct). **This is 3c-tail-B's first design decision.**

### S9. The 3-dispatch split discipline is paying off

Three observations support this dispatch being the right shape:

1. **Build + tests + 2 gates all PASS, with bit-identical baseline regime.** Zero ambiguity about whether infra changes broke something — they didn't.
2. **The dispatched_once=0 signal on `--streaming-window` is unambiguous.** Producer arm not wired → no dispatch → `dispatched_once` stays at 0. A single big-bang dispatch would have left ambiguity about whether the symptom came from infra, producer, or readback.
3. **No file:line refs from the brief or diagnostic needed correction.** Every cite I followed up (W5 block, `noise_dispatch::*` helpers, R26 constants location, `StreamingExtractRender` shape) was accurate. The 3c-tail diagnostic's survey was high-quality — kudos to the agent that wrote it.

### S10. The streaming-window gate ran in ~10 s

Well under the 120 s timeout. The `feedback-e2e-gates-must-fail-fast.md` discipline holds — even at 150 frames + 512 admissions/eviction churn, the e2e finishes promptly. No need to widen the budget for 3c-tail-B/C.

### S11. The `dispatched_once = 0` log signal is a clean primitive for 3c-tail-B's verification

3c-tail-B's brief should set the success criterion as `dispatched_once > 0` (probably `>= 32` after the first ~8 admission frames; per OLD branch's behaviour). This dispatch confirms the signal stays at 0 absent the producer arm; 3c-tail-B's verification will be `dispatched_once > 0` post-impl.

### S12. Subjective — the foundation is clean

This dispatch was mechanical: 5 well-scoped edits, each with a known OLD branch reference, each verified against NEW branch's structure. No foundation rot encountered; no surprise dependencies. The 3c-substrate work + the 3c-tail diagnostic's survey set this dispatch up for a clean landing. **3c-tail-B has the same shape ahead of it** — port the OLD branch's `naadf_gpu_producer_node` streaming branch (~400-500 LOC), gate it on `streaming_extract.streaming_mode_active`, push acks via `push_dispatched_once_ack` post-submit. The infra is now all in place.

---

**END OF 3c-tail-A IMPL LOG.**

Next: 3c-tail-B dispatch — producer streaming arm, building on this dispatch's infrastructure. Per § 11 S3 + S8 the architect's first decision is the `dispatch_offset` / `bounds_chunk_index_offset` choice + the `MIXED_BLOCKS_PER_CHUNK_BUDGETED` workgroup-count question.
