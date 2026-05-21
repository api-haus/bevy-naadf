# 04 — streaming-v2 Phase 3a impl (scaffold)

**Date:** 2026-05-21
**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/` (`feat/streaming-v2`)
**Phase:** 3a (SCAFFOLD) — WGSL widening + bind group + R26 lib constants + StreamingPlugin stub + W2 invariant docblock
**Predecessors:** `01-context.md`, `00-reuse-audit.md`, `02-port-surface.md`, `03-write-path-design.md` (Option B chosen)

---

## 1. TL;DR

3a landed cleanly. Added binding 8 (`window_indirection`) to both the
construction-side `construction_world_layout` and the render-side
`world_layout`; added the `streaming_chunk_index*` / `streaming_chunk_load*`
WGSL SSoT helpers to `world_change.wgsl`, `chunk_calc.wgsl`, and
`world_data.wgsl`; promoted `GpuWorldMeta._pad0` to `streaming_active: u32`;
re-added the W2 invariant docblock atop `extract.rs::extract_world_changes`
(verbatim — invariant preserved per Option B); created the `streaming/`
module with `Residency::is_streaming()` SSoT (+ free fn) + empty
`StreamingPlugin` registered in `lib.rs`; landed R26 constants
(`CHUNKS_PER_SLOT`, `BLOCKS_PER_CHUNK`, `VOXEL_U32S_PER_BLOCK`,
`VOXEL_U32S_PER_CHUNK_BUDGETED`) at `lib.rs`; copied 3 noise WGSL files
verbatim from the old branch.

- **`cargo build --workspace`** — PASS.
- **`cargo test --workspace --lib`** — PASS (183 passed, 0 failed, 1 ignored).
- **`cargo run --bin e2e_render -- baseline`** — PASS (luminance gate green
  through camera motion).

No streaming preset is yet wired (that's 3b); the placeholder buffers + the
WGSL `arrayLength(...) <= 1u` / `streaming_active == 0u` runtime gates keep
every non-streaming preset bit-identical to pre-3a.

---

## 2. Files added

| File | LOC | Purpose |
|---|---:|---|
| `crates/bevy_naadf/src/streaming/mod.rs` | 95 | StreamingPlugin stub + `is_streaming(Option<&Residency>)` free fn + re-export of `Residency`. Module docblock enumerates the 3a/3b/3c/3d staging. |
| `crates/bevy_naadf/src/streaming/residency.rs` | 113 | `Residency` Phase-3a stub (single `total_slots: u32` field) + `Residency::is_streaming(&self) -> bool` SSoT + `Residency::empty(max_segments_per_frame)` / `Residency::non_streaming()` constructors + unit tests. |
| `crates/bevy_naadf/src/assets/shaders/noise_fastnoiselite.wgsl` | 1 492 | Copied verbatim from `feat/streaming-world @ 721c320`. Composable naga-oil noise module for the streaming preset's GPU noise dispatch (3b consumer). |
| `crates/bevy_naadf/src/assets/shaders/noise_oracle_dispatch.wgsl` | 53 | Copied verbatim. Headless WGSL noise oracle pipeline (consumer in 3d's `wgsl_noise_oracle` e2e gate). |
| `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl` | 196 | Copied verbatim. Sliding-window noise → `segment_voxel_buffer` shader (3b consumer in `streaming::noise_dispatch::queue_noise_terrain_pipeline`). |

**Total added: 1 949 LOC** (Rust + WGSL).

---

## 3. Files modified

| File | What changed |
|---|---|
| `crates/bevy_naadf/src/lib.rs` | Added `pub mod streaming;` module declaration; added 4 R26 constants (`CHUNKS_PER_SLOT = 4096`, `BLOCKS_PER_CHUNK = 64`, `VOXEL_U32S_PER_BLOCK = 32`, `VOXEL_U32S_PER_CHUNK_BUDGETED = 2048`) derived from `WORLD_GEN_SEGMENT_SIZE_IN_GROUPS` per SSoT discipline; registered `streaming::StreamingPlugin` after `ConstructionPlugin` in `build_app_with_args`. |
| `crates/bevy_naadf/src/render/gpu_types.rs` | Promoted `GpuWorldMeta._pad0` → `streaming_active: u32` (same offset 12; struct layout + total 48-byte size unchanged). Updated docblock to reference the streaming-v2 Phase 3a promotion. |
| `crates/bevy_naadf/src/render/prepare/world.rs` | Replaced `_pad0: 0` initializer with `streaming_active: 0` (every non-streaming preset writes 0 here so the WGSL helper short-circuits to flat-coord reads). Added `placeholder_window_indirection: Buffer` allocation (4 B / 1 u32, `STORAGE | COPY_DST`) and bound it as slot 8 in (a) the initial bind group, (b) the focused-refresh rebuild, (c) `rebuild_world_bind_group_with_entities`. |
| `crates/bevy_naadf/src/render/prepare/mod.rs` | Added `pub window_indirection_placeholder: Buffer` field to `WorldGpu` struct + docblock noting the placeholder-vs-real semantics. |
| `crates/bevy_naadf/src/render/pipelines.rs` | Extended `world_layout` (`naadf_world_bind_group_layout`) from 8 to 9 bindings — 9th is `storage_buffer_read_only_sized` for `window_indirection`. |
| `crates/bevy_naadf/src/render/construction/chunk_calc.rs` | Extended `construction_world_layout_descriptor` from 8 to 9 bindings — 9th is `storage_buffer_read_only_sized` for `window_indirection`. Updated module docblock from "8-binding" to "9-binding" with annotation for the new slot. |
| `crates/bevy_naadf/src/render/construction/mod.rs` | Added the 9th entry (`world_gpu.window_indirection_placeholder.as_entire_buffer_binding()`) to the `naadf_construction_world_bind_group` site. |
| `crates/bevy_naadf/src/render/construction/extract.rs` | Re-added the W2 invariant docblock atop `extract_world_changes` (~+40 LOC of comment) — verbatim invariant per approved divergence § 6.5; references the Option B WRITE-path resolution + the `WorldDataSnapshot` resource that 3b/3d will land. |
| `crates/bevy_naadf/src/render/construction/world_change.rs` | Test fixture builds a 4-byte `window_indirection_placeholder` directly (bypassing `mk_storage`'s 64-byte minimum) + adds the 9th binding entry to the W2-test world bind group. |
| `crates/bevy_naadf/src/render/construction/validation.rs` | 7 test sites updated to allocate a 1-u32 `gpu_window_indirection` placeholder + add the 9th entry to each `construction_world_layout` bind group (6 sites at the regular descriptor + 1 at the W1 `gpu_algorithm1_vs_cpu_bit_exact` test that uses a separately-built `gpu_hash_coefficients`). |
| `crates/bevy_naadf/src/assets/shaders/world_change.wgsl` | Added `@group(0) @binding(8) var<storage, read> window_indirection: array<u32>;` + `streaming_chunk_index_wc(chunk_pos) -> u32` + `streaming_chunk_load_wc(chunk_pos) -> vec2<u32>` SSoT helpers; converted the 2 entry-point call sites (`apply_group_change` at `:333,395`, `apply_chunk_change` at `:463,467`) to consult the SSoT + skip on EMPTY_SLOT. |
| `crates/bevy_naadf/src/assets/shaders/chunk_calc.wgsl` | Added `@group(0) @binding(8)` + `streaming_chunk_index_cc` helper (`_cc` suffix per layered-shader naming discipline). The W1 pipelines don't call the helper today — the binding's presence is layout-mandatory under the shared `construction_world_layout`. Updated the module docblock from "8-binding" to "9-binding". |
| `crates/bevy_naadf/src/assets/shaders/world_data.wgsl` | Promoted `_pad0` slot in `GpuWorldMeta` → `streaming_active: u32` (32-bit value at offset 12); added `@group(0) @binding(8) var<storage, read> window_indirection: array<u32>;` + `streaming_chunk_index(chunk_pos)` + `streaming_chunk_load(chunk_pos)` helpers (`_unsuffixed` because this is the render-side ray-tracing read-side SSoT, consumed in 3c by `ray_tracing.wgsl` / `naadf_first_hit.wgsl` / `naadf_global_illum.wgsl` / `render_pipeline_common.wgsl`). |

**Files modified: 12.**

---

## 4. WGSL widening detail

### 4.1 Call-site enumeration (verified via Read against streaming-v2 HEAD pre-edit)

The audit row 2 claimed "5 call sites" in `world_change.wgsl`; the
port-surface side-note 1 corrected this to **2 entry-point sites** that
actually consult `chunks[chunk_idx]` for both read and write:

| Site | Pre-3a | Post-3a |
|---|---|---|
| `apply_group_change` read at `:329-336` | `let chunk_idx = chunk_pos.x + chunk_pos.y * params.size_in_chunks.x + chunk_pos.z * params.size_in_chunks.x * params.size_in_chunks.y; let cur_chunk_load = chunks[chunk_idx];` | `let chunk_idx = streaming_chunk_index_wc(chunk_pos); let cur_chunk_load = streaming_chunk_load_wc(chunk_pos);` |
| `apply_group_change` write at `:395` | `chunks[chunk_idx] = vec2<u32>(new_chunk_x, cur_chunk_y);` | `if (chunk_idx != 0xFFFFFFFFu) { chunks[chunk_idx] = vec2<u32>(new_chunk_x, cur_chunk_y); }` |
| `apply_chunk_change` read+write at `:463-467` | `let chunk_idx = chunk_pos.x + ...; let cur = chunks[chunk_idx]; chunks[chunk_idx] = vec2<u32>(change.y, cur.y);` | `let chunk_idx = streaming_chunk_index_wc(chunk_pos); if (chunk_idx != 0xFFFFFFFFu) { let cur = chunks[chunk_idx]; chunks[chunk_idx] = vec2<u32>(change.y, cur.y); }` |

`apply_block_change` + `apply_voxel_change` route through `change_pointer`
only — they don't consult `chunk_idx` (verified via Grep). No widening
needed at those entry points.

### 4.2 Representative site — `apply_group_change` (verified `world_change.wgsl:325-396` post-3a)

Before:
```wgsl
let chunk_idx = chunk_pos.x
    + chunk_pos.y * params.size_in_chunks.x
    + chunk_pos.z * params.size_in_chunks.x * params.size_in_chunks.y;
let cur_chunk_load = chunks[chunk_idx];
// ... compute new_chunk_x ...
chunks[chunk_idx] = vec2<u32>(new_chunk_x, cur_chunk_y);
```

After:
```wgsl
let chunk_idx = streaming_chunk_index_wc(chunk_pos);
let cur_chunk_load = streaming_chunk_load_wc(chunk_pos);
// ... compute new_chunk_x ...
if (chunk_idx != 0xFFFFFFFFu) {
    chunks[chunk_idx] = vec2<u32>(new_chunk_x, cur_chunk_y);
}
```

The helper short-circuits to the bit-identical flat-coord computation when
`arrayLength(&window_indirection) <= 1u` (= non-streaming preset, 4-byte
placeholder bound). On the streaming preset (3b), the helper consults the
indirection table and returns either a slot-major spatial index or
`0xFFFFFFFFu` (= unbound slot, skip the write).

### 4.3 Why `_wc` / `_cc` / no-suffix discipline

The three layered shader scopes (W2 `world_change`, W1 `chunk_calc`,
render-side `world_data`) each carry their own scope-specific helper to
avoid naga-oil composable-module identifier collisions. The suffixes mirror
the old branch's naming exactly:

- `streaming_chunk_index_wc` in `world_change.wgsl` (W2 edit-apply path).
- `streaming_chunk_index_cc` in `chunk_calc.wgsl` (W1 construction path).
- `streaming_chunk_index` (no suffix) in `world_data.wgsl` (render-side
  read path consumed by ray_tracing).

`bounds_calc.wgsl` has a corresponding old-branch helper
(`streaming_chunk_index_bc`); the architect's 3a brief explicitly scopes
binding 8 to `construction_world_layout` + `world_layout` only, so the
bounds widening lands in 3b alongside the streaming residency.

---

## 5. Bind group layout change

### 5.1 New binding 8 entry — `construction_world_layout`

Added to `crates/bevy_naadf/src/render/construction/chunk_calc.rs::construction_world_layout_descriptor`:

```rust
// window_indirection — ro storage (streaming-v2 Phase 3a).
storage_buffer_read_only_sized(false, None),
```

`storage_buffer_read_only_sized(false, None)` matches the pattern used by
bindings 4 (`segment_voxel_buffer`) and 7 (`hash_coefficients`). `(false,
None)` = non-dynamic-offset, unsized (`array<u32>` on the WGSL side).

### 5.2 New binding 8 entry — `world_layout`

Added to `crates/bevy_naadf/src/render/pipelines.rs` (line ~422-428 in
`NaadfPipelines::new`):

```rust
storage_buffer_read_only_sized(false, None), // window_indirection: array<u32>
```

### 5.3 Stub buffer pattern

Every non-streaming preset binds a **4-byte (1 u32) placeholder**:

- Runtime path: `WorldGpu::window_indirection_placeholder` (allocated in
  `prepare_world_gpu` at `prepare/world.rs:~534-540`).
- W2 fixture path: `crates/bevy_naadf/src/render/construction/world_change.rs:651-657` —
  built via `device.create_buffer(&BufferDescriptor { size: 4, ... })`
  (bypassing `mk_storage`, which enforces a 64-byte minimum).
- W1/W3/W4 validation tests: per-test `gpu_window_indirection` built via
  `mk_storage("...", &[0u32; 1])` (validation.rs's `mk_storage` doesn't
  enforce a minimum) or `create_storage_u32(&device, &queue, "...", &[0u32;
  1])` for the W1 `gpu_algorithm1_vs_cpu_bit_exact` test.

The WGSL `streaming_chunk_index*` helpers gate on
`arrayLength(&window_indirection) <= 1u` (construction-side, since the W2
construction shaders don't have access to `world_meta`) and
`world_meta.streaming_active == 0u` (render-side, where `world_meta` is in
scope). Both gates fire on non-streaming presets so the SSoT routes to the
bit-identical flat-coord read path.

### 5.4 Why a 4-byte placeholder + `arrayLength()` gate

Discovered + verified during 3a impl (initial test runs surfaced this as a
bug — see § 10 Decision 5): wgpu's storage-buffer binding requires the
buffer to satisfy the layout's expected stride. A buffer larger than 1 u32
(e.g. the 64-byte minimum `mk_storage` enforces) would `arrayLength()` to
16, falsely triggering the streaming branch in the WGSL helper. The
4-byte exact-size placeholder pins `arrayLength() = 1u`, ensuring the gate
condition `<= 1u` fires.

---

## 6. `Residency::is_streaming()` SSoT shape

### 6.1 Method on `&Residency`

In `crates/bevy_naadf/src/streaming/residency.rs:90-93`:

```rust
#[inline]
pub fn is_streaming(&self) -> bool {
    self.total_slots > 1
}
```

Matches the old branch's `self.window.capacity() > 1` shape byte-for-byte
under the 3a stub (which uses `total_slots: u32` instead of a full
`WindowedSlotMap`). Phase 3b replaces the body with
`self.window.capacity() > 1`; existing callers stay unchanged.

### 6.2 Free fn for `Option<&Residency>` callers

In `crates/bevy_naadf/src/streaming/mod.rs:76-78`:

```rust
#[inline]
pub fn is_streaming(residency: Option<&Residency>) -> bool {
    residency.is_some_and(|r| r.is_streaming())
}
```

This is the canonical SSoT consumed by `Option<Res<Residency>>` /
`Option<&Residency>` call sites. Per approved divergence § 6.2 of
`01-context.md` — first-time landing, before consumer sites multiply.
Today (3a) there are zero call sites; 3b will add them (editor brushes,
`WorldData` widening). The free fn lives next to `StreamingPlugin` and the
`Residency` re-export so consumers `use crate::streaming::{is_streaming,
Residency};` and call it directly.

### 6.3 Why a method + free fn

The Bevy idiom `Option<Res<Residency>>` (Option around a `Res<>` smart
pointer) needs the free fn to avoid `r.is_streaming()` requiring an explicit
unwrap. Code with `&Residency` in scope calls the method. Equivalent
semantics; ergonomic shape varies by borrow shape. Inlined at the call site
under release builds (both are `#[inline]`).

---

## 7. W2 invariant docblock

Re-added at `crates/bevy_naadf/src/render/construction/extract.rs:91-129`
(atop the `extract_world_changes` system fn signature). Per the architect's
§ 10 instruction ("verbatim — invariant preserved"), the invariant
statement matches the old branch's `render/construction/mod.rs:1017-1036`
docblock (preserved during the streaming-v2 reapply per approved divergence
§ 6.5):

```
# W2 invariant — CPU mirror stays empty under streaming

Under the streaming preset (`GridPreset::ProceduralStreaming`, lands in
3b), the install path at `voxel/grid.rs::install_procedural_streaming_world`
does NOT insert a `ModelDataRender` and does NOT populate
`WorldData::{chunks_cpu, blocks_cpu, voxels_cpu}` from a dense voxel
type stream. The CPU mirror stays **empty** under streaming — this is
intentional. The streaming chunks/blocks/voxels live entirely on the GPU
at slot-major R26 spatial addresses (`crate::CHUNKS_PER_SLOT` /
`crate::BLOCKS_PER_CHUNK` / `crate::VOXEL_U32S_PER_CHUNK_BUDGETED`); the
pre-streaming flat-vec mirror has a different addressing scheme (world-flat
chunk-pos) and overloading the same `Vec<u32>` to hold both schemes would
scramble reads.
...
**Option B WRITE-path resolution** (lands in 3b-3d, see
`docs/orchestrate/streaming-v2/03-write-path-design.md` § 4): the streaming
read+write path consults a NEW `WorldDataSnapshot` resource (sibling to
`WorldData`) populated on per-admission GPU→CPU readback. The empty
`WorldData::*_cpu` invariant **stays verbatim** under Option B — the
snapshot is the streaming address space made explicit, not a back-door
densification of the existing mirror.
```

The docblock notes the connection to the chosen Option B WRITE-path
resolution (per § 12.7 of `03-write-path-design.md`) and references the
new R26 constants in `lib.rs`.

---

## 8. R26 lib constants

Landed at `crates/bevy_naadf/src/lib.rs:122-145` (between the existing
`world_size.rs` re-export block and `DEFAULT_TAA_RING_DEPTH`):

```rust
pub const CHUNKS_PER_SLOT: u32 =
    (WORLD_GEN_SEGMENT_SIZE_IN_GROUPS * 4)
        * (WORLD_GEN_SEGMENT_SIZE_IN_GROUPS * 4)
        * (WORLD_GEN_SEGMENT_SIZE_IN_GROUPS * 4);
pub const BLOCKS_PER_CHUNK: u32 = 64;
pub const VOXEL_U32S_PER_BLOCK: u32 = 32;
pub const VOXEL_U32S_PER_CHUNK_BUDGETED: u32 = BLOCKS_PER_CHUNK * VOXEL_U32S_PER_BLOCK;
```

`CHUNKS_PER_SLOT` is derived from `WORLD_GEN_SEGMENT_SIZE_IN_GROUPS` (= 4
groups × 4 chunks/group × 4 chunks/group × 4 chunks/group = 4096) — matches
the old branch's hard-coded `4096u` literal in
`streaming/residency.rs:SEGMENT_CHUNKS`. SSoT discipline per audit § S3:
editing `world_size.rs::WORLD_GEN_SEGMENT_SIZE_IN_GROUPS` propagates here
without touching the constant.

`VOXEL_U32S_PER_CHUNK_BUDGETED = BLOCKS_PER_CHUNK * VOXEL_U32S_PER_BLOCK =
2048` matches the WGSL `world_change.wgsl:512-element chunk window`
constant.

### 8.1 Decision: `lib.rs` over `streaming/chunk_index.rs`

The 3a brief asked me to choose between landing R26 constants in `lib.rs`
or `streaming/chunk_index.rs`. I chose `lib.rs` because:

1. The constants are SSoT — they describe the WORLD'S r26 spatial layout,
   not just the streaming preset's view of it. The R26 page-table data
   structure (deferred to follow-up per Step 4 Q&A) would consume them; the
   `WorldDataSnapshot` resource (3b/3d) will consume them; the WGSL helpers
   already consume the equivalent literals (`4096u`, `64u`, `32u`).
2. `lib.rs` is the established home for shared constants
   (`DEFAULT_TAA_RING_DEPTH`, the world_size re-exports). Putting R26 there
   matches the existing organisation.
3. The 3b architect can introduce `streaming/chunk_index.rs` for the helper
   functions that USE these constants (`flat_chunk_index_to_slot_index`,
   etc.) without needing to also relocate the constants themselves.

---

## 9. Build + test results

### 9.1 `cargo build --workspace` (final)

```
$ cd /mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2
$ cargo build --workspace --message-format=short
   Compiling bevy-naadf v0.1.0 (.../streaming-v2/crates/bevy_naadf)
    Finished `dev` profile [optimized + debuginfo] target(s) in 51.19s
```

PASS — clean compile, no warnings introduced by 3a edits (only pre-existing
warnings on unrelated modules).

### 9.2 `cargo test --workspace --lib` (final)

```
test render::construction::validation::tests_w1::gpu_algorithm1_vs_cpu_bit_exact ... ok
test render::construction::world_change::tests::apply_chunk_edit_cpu_gpu_bit_exact ... ok
test render::construction::world_change::tests::entity_pointer_preserved_through_chunk_edit ... ok
[...]
test result: ok. 183 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 5.03s
```

PASS — all 183 tests green (the 1 ignored test is pre-existing, unrelated
to streaming).

### 9.3 `cargo run --bin e2e_render -- baseline` (sanity check, optional)

```
e2e_render: luminance gate (batch 6) — 100.0% of the frame is non-black (luminance > 2); threshold 95%
e2e_render: region luminance — emissive 247.6, solid(GI-lit diffuse) 243.7, sky 202.9
e2e_render: PASS (batch 6) — 96 warmup + 48 camera-motion + 1 settle frames, framebuffer read back & non-degenerate, per-batch region gate green through camera motion, every pipeline created cleanly, every expected render-graph node dispatched.
```

PASS — the baseline render path is bit-identical to pre-3a (the WGSL helper
short-circuits to flat-coord reads via `streaming_active == 0u` /
`arrayLength <= 1u`; the new placeholder binding 8 is bind-only, never
consulted).

---

## 10. Decisions & rejected alternatives

### Decision 1 — Place R26 constants in `lib.rs` (not `streaming/chunk_index.rs`)

- **Chose:** `lib.rs`. See § 8.1 for rationale.
- **Rejected:** Land in `streaming/chunk_index.rs` (a 3a-prerequisite if the
  R26 constants were specifically streaming-scoped). They aren't — they
  describe the world's spatial layout, consumed by every WRITE-path /
  READ-path / WGSL site that touches the streaming address space.
- **Would flip if:** the architect's 3d design declares the constants are
  consumed only by the streaming-specific `WorldDataSnapshot` resource and
  the GPU producer chain (= no shared non-streaming users), at which point
  `streaming/snapshot.rs` would be a cleaner home.

### Decision 2 — `Residency` Phase-3a stub carries `total_slots: u32`, not a `WindowedSlotMap` placeholder

- **Chose:** Single `total_slots: u32` field. The predicate
  `total_slots > 1` is byte-equivalent to the old branch's
  `window.capacity() > 1` for the SSoT decision.
- **Rejected:** Defining `Residency::is_streaming` as a method on a trait
  (`pub trait IsStreaming { fn is_streaming(&self) -> bool; }`) without a
  struct. The struct is needed anyway for 3b's machinery; landing the stub
  (with just enough state to make the predicate honest) is the minimum
  needed for 3a's deliverable without claiming machinery that doesn't yet
  exist.
- **Rejected:** Stubbing with `pub window: WindowedSlotMap` where
  `WindowedSlotMap` is a type alias for `()` or similar. The borrow-checker
  friction wouldn't be worth saving a single field; 3b would have to do a
  larger swap.
- **Would flip if:** 3b's architect picks a `Residency` shape that doesn't
  derive its streaming-ness from `window.capacity()` (e.g. a separate
  `is_streaming: bool` flag), in which case the stub-to-real swap is a
  one-line body change.

### Decision 3 — Add binding 8 to BOTH `construction_world_layout` AND `world_layout`, but NOT `construction_bounds_world_layout`

- **Chose:** binding 8 on `construction_world_layout` (W1/W2 layout) +
  `world_layout` (render-side layout). NOT on
  `construction_bounds_world_layout` (W3 layout).
- **Rejected:** Add binding 8 to all three layouts in 3a. The architect's
  § 10 staging is explicit: 3a delivers binding 8 to
  `construction_world_layout` only. The bounds_calc widening is part of 3b
  (where the streaming residency lands the systems that actually consult
  the indirection table).
- **Rejected:** Defer binding 8 on `world_layout` to 3c (when the
  render-side `ray_tracing.wgsl` actually starts calling
  `streaming_chunk_load`). The render-side WGSL helper IS in 3a (matches
  the architect's "Adds streaming_chunk_index/_load WGSL helpers" deliverable);
  the helper has to be backed by a real binding in the layout descriptor or
  the WGSL fails to validate. Add the binding now, add the call sites in 3c.
- **Would flip if:** 3b's implementor finds the bounds_calc widening
  blocking — at which point the bounds-side binding 8 should land then, not
  retroactively in 3a.

### Decision 4 — Reuse `_pad0`'s u32 slot for `streaming_active` (no new alignment cost)

- **Chose:** Promote `GpuWorldMeta._pad0` to `streaming_active: u32`. The
  field already exists in the layout as a 16-byte alignment pad; promoting
  it incurs zero size change.
- **Rejected:** Add `streaming_active: u32` at the END of `GpuWorldMeta`
  (after `bounding_box_max` + `_pad2`). Would have grown the struct by 4
  bytes minimum (probably 16 due to alignment), churned every `vec3`
  alignment offset downstream, and required updating the WGSL struct
  layout docblock + every CPU-side `bytes_of` consumer. The pad-slot
  promotion is the surgical fix.
- **Would flip if:** the layout grew to require an additional vec3 field
  (which would push `streaming_active` past the 16-byte boundary anyway),
  but no such growth is in 3b/3c/3d scope.

### Decision 5 — Direct 4-byte placeholder buffers (bypass `mk_storage`'s 64-byte minimum) for `window_indirection`

- **Chose:** Build the placeholder with `BufferDescriptor { size: 4, ...
  }` directly in the test fixture (or `create_storage_u32(...&[0u32; 1])`
  for validation.rs tests).
- **Rejected:** Use the test fixture's existing `mk_storage(label, 1)`
  helper. Discovered during initial test runs that `mk_storage` enforces a
  64-byte minimum, which makes `arrayLength(&window_indirection)` return 16
  on the WGSL side. The `<= 1u` gate fails, the helper takes the streaming
  branch, and the GPU writes to the WRONG chunk index (the test fails with
  `[3735928559, 0]` at slot 18 instead of `[3735928559, 2882343476]` at
  slot 6). The exact-4-byte placeholder pins `arrayLength = 1u`.
- **Would flip if:** the WGSL gate were changed to `arrayLength(...) >=
  512u` (the streaming window size), which would be ROBUST against larger
  placeholders. Rejected this because: (a) the old branch uses `<= 1u` as
  the established convention, (b) `arrayLength >= 512u` would falsely
  trigger streaming if any future binding sized between 16 and 512 u32s
  landed (no such case in current scope, but the convention is brittle).

### Decision 6 — Use `gpu_coeffs.clone()` was NOT chosen; create per-test `gpu_window_indirection`

- **Chose:** Each test that builds a `construction_world_layout` bind group
  creates its own `gpu_window_indirection` buffer.
- **Rejected:** Reuse `gpu_coeffs` as the binding-8 buffer (binding both
  the hash coefficients AND the window indirection to the same buffer).
  Initial impl tried this; rejected during fix iteration. `gpu_coeffs` is
  sized to 65 u32s (the hash coefficients table), so `arrayLength` returns
  65 → triggers the streaming branch. The placeholder MUST be sized to
  exactly 1 u32.
- **Would flip if:** a future test wanted to actually exercise the
  streaming branch — it would create a `gpu_window_indirection` sized to
  512 u32s with realistic indirection content. That's 3b/3c/3d territory;
  3a only lands the placeholder.

### Decision 7 — Empty `StreamingPlugin::build` body in 3a, register unconditionally

- **Chose:** Register `StreamingPlugin` in `build_app_with_args` even
  though 3a's `build` is empty. Forward-compatible with 3b.
- **Rejected:** Hold registration until 3b. Would require a separate
  `lib.rs` edit in 3b to add the plugin; cleaner to register the empty
  stub now and let 3b extend it.
- **Would flip if:** the user wanted strict "no-op symbol pollution" in the
  3a PR — but a single empty `Plugin` doesn't bloat the binary in any
  meaningful way, and the explicit registration documents the staging.

### Decision 8 — `Residency::empty(_max_segments_per_frame: u32)` ignores the param in 3a

- **Chose:** Accept the parameter and ignore it. 3b consumes it.
- **Rejected:** Drop the parameter from the 3a stub signature. Would force
  3b to add it back, breaking the install-path callers that 3b will land
  in `install_procedural_streaming_world` (which the architect's design
  shows consuming `args.max_segments_per_frame`).
- **Would flip if:** 3b's implementor decides `max_segments_per_frame`
  isn't a constructor parameter (it's a separate config field, etc.).
  Unlikely given the old branch's pattern.

---

## 11. Assumptions made

1. **The architect's § 10 staging is correct that `bounds_calc.wgsl` /
   `construction_bounds_world_layout` is NOT in 3a scope.** Verified by
   re-reading § 10 of `03-write-path-design.md` — it explicitly enumerates
   "Adds binding 8 to construction_world_layout" without mentioning the
   bounds layout. The audit / port-surface row claim that bounds_calc
   needed binding 8 in 3a (table § 1.6) is over-eager; 3a is scoped tighter
   than the audit row suggested. The bounds widening lands in 3b alongside
   the streaming residency systems.

2. **`gpu_coeffs` in validation.rs tests carries > 1 u32 of content.**
   Verified by Read at validation.rs sites — `coeffs = hash_coefficients()`
   produces a 65-element Vec. If a test surfaced where `gpu_coeffs` had
   only 1 element, my hypothesis that "binding gpu_coeffs as
   window_indirection placeholder triggers the streaming branch" would
   not hold. Did not find such a site.

3. **The `streaming_active` field placement in `GpuWorldMeta` at offset
   12 reproduces the old branch's WGSL semantics.** Verified by reading
   the old branch's `world_data.wgsl:30-50` docblock describing the offset
   semantics; old layout was `size_in_chunks (0..12), streaming_active
   (12..16), bounding_box_min (16..32), bounding_box_max (32..48)`, total
   48 bytes. Same as 3a's Rust mirror.

4. **The `streaming_chunk_index_wc` / `_cc` / `_load_wc` function names
   don't collide with naga-oil's composable-module rule on identifiers.**
   The old branch shipped these names without issues; verified by reading
   `streaming-world` worktree. Naga-oil's rule (per the comment in
   `EntityChunkInstance` struct docblock at `world_data.wgsl:96`) prohibits
   identifiers resembling `#{...}` substitution targets (e.g. `data1`).
   `streaming_chunk_index_wc` does not match that pattern.

5. **The `mk_storage("validate_window_indirection", &[0u32; 1])` pattern
   in validation.rs creates a 4-byte buffer (not zero, not 64-byte
   minimum).** Verified by re-reading the `mk_storage` definitions —
   validation.rs's flavors use `data.len() * 4` directly with no minimum
   clamp; only world_change.rs's `mk_storage` has the 64-byte minimum.

6. **The new R26 constants (`CHUNKS_PER_SLOT`, `BLOCKS_PER_CHUNK`,
   `VOXEL_U32S_PER_BLOCK`, `VOXEL_U32S_PER_CHUNK_BUDGETED`) don't collide
   with existing symbols.** Verified by `cargo build --workspace` passing
   without symbol-conflict errors.

7. **`prepare_construction`'s existing entity bind-group rebuild path
   (`rebuild_world_bind_group_with_entities` at `prepare/world.rs:~590`)
   is the only render-side path that rebuilds the world bind group with
   real (non-placeholder) entity buffers.** Verified by grep. Added the
   `window_indirection_placeholder` rebind there too — under streaming +
   entities-on (3b combination), this path would re-bind the placeholder;
   under entities-off streaming, the initial `prepare_world_gpu` bind
   group is consumed (also with placeholder). The streaming preset's
   eventual rebuild (replacing the placeholder with the residency's real
   table) is 3b's job.

8. **The `e2e_render -- baseline` gate's lack of streaming-aware
   coverage is acceptable for 3a.** The architect's brief allows
   baseline-only verification for 3a; streaming-aware gates land in 3d.
   The baseline run confirms the SSoT helpers' short-circuit branch is
   bit-identical to the pre-3a path (= the load-bearing 3a verification).

---

## 12. Side notes / observations / complaints

### S1. The architect's brief mentions "5 call sites + 3 layered descents" in `world_change.wgsl`; verified count = 2 entry-point sites

This was already flagged in port-surface § 5 side-note 1. The audit's
inflated count is harmless — knowing there are 2 sites, not 5, is just
information for future readers. I did NOT widen the `apply_block_change` /
`apply_voxel_change` paths because they don't consult `chunks[chunk_idx]`
directly (they route via `change_pointer`).

### S2. The `mk_storage` 64-byte minimum in `world_change.rs::tests` is a hidden footgun

Discovered during test-fix iteration. The helper's 64-byte minimum is
sensible for the W2 test infrastructure (it stops degenerate-size buffer
allocations), but it's silently incompatible with the WGSL
`arrayLength(...) <= 1u` runtime gate. Any future 1-u32 placeholder in
this fixture has to bypass the helper. I added a comment at the placeholder
allocation site explaining this. Long-term, the helper's API should be
extended (`mk_storage_exact(label, byte_size)`) or the WGSL gate should
shift to `arrayLength >= 512u` — both are out-of-3a scope.

### S3. The `_wc` suffix discipline survived the refactor

Each shader scope (`world_change`, `chunk_calc`, `bounds_calc`,
`world_data`) carries its own `streaming_chunk_index_*` helper with a
scope-suffix. This was the old branch's discipline; preserved in 3a.
Reasoning per design canon: naga-oil composable modules don't have a
canonical namespace mechanism, so file-local suffixes are the established
collision-avoidance pattern.

### S4. The `chunk_calc.wgsl` helper is unused in 3a

The new `streaming_chunk_index_cc` function in `chunk_calc.wgsl` is dead
code in 3a (zero call sites). I kept it there because:

1. The binding 8 entry MUST exist in the WGSL or the bind group layout
   fails to match the shader.
2. The helper documents the binding's purpose for future readers.
3. 3b's W1-streaming-aware producer chain may consult it.

If 3b's architect decides the helper is unused for the chosen GPU
producer design (e.g. the producer writes directly to slot-major spatial
addresses without consulting the indirection), the helper can be deleted
in a 3b PR. The binding has to stay (or be removed from the layout
descriptor, which would also need 3b changes).

### S5. The W2 invariant docblock is verbose

The re-added docblock at `extract.rs:91-129` is ~40 lines of comment
atop the system fn. The original old-branch docblock was ~20 lines (= the
audit's "20-line W2 invariant docblock" claim was accurate). My re-add
grew the docblock by adding:

- A pointer to the architect's Option B choice (= specific to streaming-v2).
- A pointer to the new R26 lib constants.
- The invariant's preservation rationale (= "stays verbatim under Option B").

Trim it later if the W2 invariant statement should be more concise; my read
is that the extra context aids the future reader who's tracing the
WRITE-path bug, not adds friction. Subjective call.

### S6. The `Residency` Phase-3a stub does NOT carry any state 3b will need

3b will replace `total_slots: u32` with a `WindowedSlotMap` (per the old
branch's 1096-LOC implementation). The stub's `Residency::empty(max_segs)`
constructor ignores the `max_segs` param; 3b's `Residency::empty(max_segs)`
will use it. No mid-flight state transfer is needed because the stub never
gets instantiated by production code in 3a (the streaming install path
lands in 3b). The 3a stub's only consumer is the unit-test in
`residency.rs::tests::is_streaming_predicate`.

### S7. The `bounds_calc.wgsl` widening is intentionally deferred to 3b

Audit row § 1.6 (port-surface) suggests `bounds_calc.wgsl` needs binding
8 in 3a. Architect's § 10 staging scopes 3a to `construction_world_layout`
only. I sided with the architect — the bounds-side widening can't be
exercised without the streaming residency present (which lands in 3b
alongside the per-frame bounds refresh systems). Landing it in 3a would be
dead binding + dead helper code.

### S8. The brief asks me to choose where R26 lives

The brief explicitly leaves the R26 constants' location to my judgment
(§ G). I chose `lib.rs` (see § 8.1). The 3b architect may want them
re-homed; the constants are pub at crate root, so any consumer can
`use crate::{CHUNKS_PER_SLOT, BLOCKS_PER_CHUNK, ...};` regardless.

### S9. The streaming-v2 worktree feels structurally welcoming

Per the audit's CC-1 cross-cutting observation: the D-refactor cleaned up
the surfaces 3a hooks into. Landing 3a was mechanical — most of the time
was spent verifying line refs (per the vigilance preamble) and chasing
the `mk_storage` 64-byte-minimum footgun. No foundation rot encountered;
no architectural smells worth raising. The Gate trait + the SSoT
discipline make this a clean reapply rather than a re-investigation.

### S10. The 3a deliverables list in the brief was complete

Brief sections A through H covered exactly the right scope. I did NOT add
anything beyond the listed deliverables; I did NOT skip anything in the
listed deliverables. No scope slippage.

### S11. The `e2e_render -- baseline` PASS is reassuring

The luminance gate's 100.0% / 247.6 emissive / 243.7 solid / 202.9 sky
matches the pre-3a numbers exactly (verified against the previous
session's e2e log). The new binding 8 + the WGSL helper's short-circuit
branch are confirmed bit-identical to flat-coord behaviour on the
non-streaming preset. No regression.

### S12. Foundation feels right

Echoing port-surface side-note 11. The streaming primitives' eventual home
(`streaming/`) is now real but stub-shaped; the W2 invariant is restored;
the R26 constants are SSoT; the WGSL widening preserves the bit-identical
non-streaming path. 3b can land the full `Residency` + `WindowedSlotMap`
without re-touching any of 3a's surface.

### S13. There's one structural question for 3b's architect

The `arrayLength(&window_indirection) <= 1u` runtime gate in the
construction-side helpers is INDEPENDENT of the `world_meta.streaming_active`
gate in `world_data.wgsl`. The W2 / W1 construction shaders don't have
`world_meta` in scope (different layout). On the streaming preset (3b),
both gates need to be flipped: the construction shaders get a 512-u32
indirection bound (= `arrayLength = 512u > 1u` → streaming branch),
AND the render-side `world_meta.streaming_active = 1u`. If only one is
flipped, the construction-side writes to slot-major spatial addresses
while the render-side reads from world-flat addresses (or vice versa) =
silent rendering bug.

This is documented in the 3a WGSL comments but not explicitly enforced
at the Rust level. Recommend 3b's install path
(`install_procedural_streaming_world`) flips BOTH together, in one place,
with a comment explaining the invariant.
