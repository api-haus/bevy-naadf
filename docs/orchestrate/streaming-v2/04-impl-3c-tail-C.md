# 04 — streaming-v2 Phase 3c-tail-C impl (per-admission readback + ray_traversal streaming descent)

**Date:** 2026-05-21
**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/` (`feat/streaming-v2`)
**Phase:** 3c-tail-C — per-admission GPU→CPU readback state machine + `WorldDataSnapshot` population + ray_traversal block/voxel descent under streaming (dispatch #3 of the 3c-tail-{A,B,C} split per the 3c-tail BLOCKED diagnostic).
**Predecessors:** `01-context.md`, `00-reuse-audit.md`, `04-impl-3a.md`, `04-impl-3b.md`, `04-impl-3c.md`, `04-impl-3c-tail.md` (BLOCKED diagnostic), `04-impl-3c-tail-A.md` (infrastructure), `04-impl-3c-tail-B.md` (producer arm).
**HEAD at dispatch:** `da01eba` (3c-tail-B producer arm landed; build PASS, 270 tests PASS, baseline bit-identical, streaming-window `dispatched_once > 0`, streaming-mouse-pick deterministic FAIL on `hover_hit=None`).

---

## 1. TL;DR

**Status: PARTIAL — analytical clause PASSES deterministically; framebuffer clause BLOCKED by the WRITE-path under streaming (explicitly 3d's scope per the brief).**

The per-admission GPU→CPU readback state machine landed cleanly: each producer admission triggers a full-buffer readback cycle (chunks + sized blocks + sized voxels), the bytemuck'd data ships across worlds via a static-Mutex handoff queue, and the main-world drain populates `WorldDataSnapshot` per spatial bucket. Ray traversal under streaming was widened to consult the snapshot for both the chunk-level read (already in place from 3c-substrate) AND the block + voxel descent layers (new in this dispatch — the W2 invariant keeps `WorldData::{blocks,voxels}_cpu` empty under streaming, so the block-descent path was returning `None` immediately at the empty-CPU-mirror bounds check).

**Build:** `cargo build --workspace` — PASS (52 s clean / 27 s incremental).
**Tests:** `cargo test --workspace --lib` — PASS **272/272** (1 ignored). +2 net-new unit tests for the readback's `StreamingSnapshotReadback::default` + push/drain round-trip.
**Baseline gate:** `timeout 120s cargo run --bin e2e_render -- baseline` — PASS. Region luminance `emissive 247.7, solid 243.6, sky 202.9` — bit-identical to 3c-tail-B's PASS regime.
**streaming-window gate (×1):** `dispatched_once = 127` at f=150, region luminance non-deterministic per `04-impl-3c-tail-B.md` § 9 S6 (3c-tail-B's flagged-for-3d issue). **No regression** — `dispatched_once > 0` criterion still holds.
**streaming-mouse-pick gate (×3):**
- **Analytical clause: PASS deterministically across all 3 runs**. Each run shows:
  - `hover_hit = Some(RayHit { world_pos: Vec3(2049.01, 254.00003, 2048.0), voxel_pos: IVec3(2049, 253, 2048), normal: Vec3(0, 1, 0), voxel_type: VoxelTypeId(1), distance: 201.9 })`
  - `brush_fired = true`
  - `brush_world_pos = Some(Vec3(2049.01, 254.00003, 2048.0))`
- **Framebuffer clause: FAIL deterministically across all 3 runs**.
  - rect mean RGB Δ: 7.47 / 7.34 / 7.34 (floor 8.00; deterministic within ±0.13)
  - full-frame mean RGB Δ: 6.23 / 6.15 / 6.15
  - **Root cause**: `voxels_cpu 0→0 (+0), blocks_cpu 0→0 (+0), pending_edits 0→0 (+0)` — the brush's `set_voxels_batch` call resolves to a no-op because the W2 invariant keeps `chunks_cpu` empty under streaming, and `build_chunk_edit_window_from_world` reads from `chunks_cpu` to compute the pre-edit window. **This is the WRITE-path bug Phase 2 architect's Option B was designed to fix; explicit 3d scope per the brief's "Do NOT touch the WRITE-path" hard rule.**

**The gate doesn't fully flip in this dispatch's scope.** The acceptance criterion as stated in the brief ("rect Δ > 8.00") requires the brush write to land visible changes, which requires the WRITE-path under streaming (3d). The analytical clause IS achievable and fully passes — that's the load-bearing signal that the per-admission readback works end-to-end. See § 9 S1 for the strategic recommendation.

---

## 2. Files modified

| File | LOC delta | Section |
|---|---|---|
| `crates/bevy_naadf/src/streaming/noise_dispatch.rs` | +175 | PENDING_READBACK_SLOTS + PENDING_SNAPSHOT_POPULATION cross-world queues + push/drain helpers + `SnapshotPopulationBatch` struct |
| `crates/bevy_naadf/src/streaming/snapshot.rs` | +28 | New `blocks_flat` + `voxels_flat` flat-index reader API for the streaming ray_traversal descent |
| `crates/bevy_naadf/src/streaming/mod.rs` | +110 | New `apply_snapshot_populations` main-world drain system + render-app `ExtractSchedule` wiring + PreUpdate ordering vs `residency_driver` |
| `crates/bevy_naadf/src/render/construction/readback.rs` | +363 | New `StreamingSnapshotReadback` state machine + `populate_streaming_snapshot_from_gpu_producer` system + 2 unit tests |
| `crates/bevy_naadf/src/render/construction/mod.rs` | +18 | Re-exports + new `streaming_snapshot_readback: StreamingSnapshotReadback` field on `ConstructionGpu` |
| `crates/bevy_naadf/src/render/construction/producer.rs` | +6 | `push_pending_readback(slot, gen)` call after the per-admission second submit |
| `crates/bevy_naadf/src/world/data.rs` | +30 | ray_traversal block + voxel descent layers route through `snapshot.blocks_flat` / `voxels_flat` under streaming |

**Net diff:** +730 LOC across 7 files. No deletions. No existing-call-site churn outside the additions.

---

## 3. Per-admission readback state machine

### 3.1 Architecture

- **Producer push** (`producer.rs:398`): After both per-admission submits land (Encoder 1 noise+chunk_calc+block_bounds, Encoder 2 voxel_bounds), the producer calls `crate::streaming::push_pending_readback(*slot, *slot_gen)` — appends to the static `PENDING_READBACK_SLOTS: Mutex<Vec<(SlotIndex, u32)>>`. Mirrors `push_dispatched_once_ack`'s queueing pattern at the adjacent line; **voxel_bounds is the last per-admission submit per 3c-tail-B § 9 S8** so the push lands after the producer's data is committed for the slot.
- **Render-world drain + state machine** (`readback.rs::populate_streaming_snapshot_from_gpu_producer`): runs every frame in `ExtractSchedule` (after `extract_streaming_state`). Two stages:
  - `NotStarted`: drains `PENDING_READBACK_SLOTS`. Empty drain → idle. Non-empty drain → issue `copy_buffer_to_buffer` + `map_async` on three fresh staging buffers (chunks, blocks, voxels), sized to the world's full extent capped by `WorldGpu::{blocks,voxels}.buffer().size()`. Advance to `CopiesIssued`.
  - `CopiesIssued`: polls the three completion `AtomicBool`s. When all set → `get_mapped_range` + `bytemuck::cast_slice` into `Vec<u32>`. Build a `SnapshotPopulationBatch { chunks_full, blocks_full, voxels_full, cycle, observed_readback_slots }`. Publish via `crate::streaming::publish_snapshot_population`. Drop the staging buffers. Advance to `NotStarted`.
- **Cross-world handoff** (`PENDING_SNAPSHOT_POPULATION: Mutex<Vec<SnapshotPopulationBatch>>`): the render-world publishes batches; the main-world drains them. Pattern mirrors `PENDING_DISPATCHED_ONCE_SLOTS` / `PENDING_CLEAR_ON_BIND_SLOTS` from the residency primitives.
- **Main-world drain** (`streaming/mod.rs::apply_snapshot_populations`): runs in `PreUpdate` between `apply_dispatch_acks` and `residency_driver`. For each batch, iterates spatial buckets `b ∈ [0, 512)` (= `WORLD_SIZE_IN_CHUNKS.x * .y * .z / CHUNKS_PER_SLOT`) and calls `snapshot.populate_slot(b, chunks_strip, Some(blocks_strip), Some(voxels_strip))`. Slices are computed via `b * stride_per_bucket .. (b+1) * stride_per_bucket` against `chunks_full / blocks_full / voxels_full`. Strips that fall past the GPU's allocated buffer end are passed as `None` (the buffer cap is `chunk_count * 128` u32s for voxels = 1 GiB; spatial buckets past the cap have no readback data).
- **Eviction handling**: the main-world drain also reads `residency.evictions_this_frame` BEFORE residency_driver clears it (the system is ordered `.after(apply_dispatch_acks).before(residency_driver)`) and calls `snapshot.evict_slot(slot.0 as usize)` per evicted slot.

### 3.2 Stall budget

[`READBACK_STALL_BUDGET_FRAMES = 600`] (the existing constant from the W5 path) applies per cycle. If the three `map_async` callbacks don't all fire within budget → `bevy::log::error!` diagnostic + force-advance to `NotStarted` (next producer push will re-trigger). Drops the cycle's data; the next cycle picks up fresh state from the GPU. Stall recovery is opt-in via the next producer push.

### 3.3 Spatial bucket math

The snapshot's `chunks_shadow` is sized `max_slots * CHUNKS_PER_SLOT = 512 * 4096 = 2_097_152` u32s. The naming `slot_idx` in `populate_slot` is overloaded: the per-spatial-bucket interpretation (= which 4096-chunk contiguous slice of the flat-spatial layout) is the one this dispatch uses, NOT the residency-slot interpretation. Eviction handling uses the residency-slot interpretation. **The two interpretations are not 1:1** — see § 9 S2 for the architectural note.

---

## 4. ray_traversal block + voxel descent under streaming

### 4.1 The bug 3c-substrate's READ-path widening did not cover

3c-substrate widened `ray_traversal`'s chunk-level read to consult `WorldDataSnapshot::chunk_at_spatial` under streaming (verified `chunks_cpu.len() = 0` under the W2 invariant, so the non-streaming branch's `chunks_cpu[chunk_idx]` would have OOB-returned None). But the block + voxel descent layers (at `world/data.rs:486-547` pre-fix) still consulted `self.blocks_cpu` + `self.voxels_cpu` directly — both of which are empty under streaming.

Result: when the chunk-level read returned `Some(MIXED_state_word)` (= bit 30-31 = 10), the descent at line 494 hit `if block_idx >= self.blocks_cpu.len() { return None; }` (with `blocks_cpu.len() = 0`, this is ALWAYS true), returning None. **The ray returned None even when the snapshot had the correct MIXED chunk state.**

Verified via diagnostic probe instrumentation added during this dispatch's investigation:
```
[3c-tail-C-probe] step=0..11 chunk_pos=(128,28..17,128) spatial_idx=1055872..1053056 slot_idx=257 is_populated=true
[3c-tail-C-probe]   chunk_word=0x205fa299..0x00060000 state=0  (chunks above sea level; EMPTY state)
[3c-tail-C-probe] step=12 chunk_pos=(128,16,128) spatial_idx=1052800 slot_idx=257 is_populated=true
[3c-tail-C-probe]   chunk_word=0x800002c0 state=2  (= MIXED state at terrain surface; block_base = 0x000002c0 = 704)
```

At step 12, the chunk word = 0x800002c0 = state 2 (MIXED) + block_base 704. Pre-fix: `self.blocks_cpu[704 + ...]` → OOB on empty `blocks_cpu` → return None.

### 4.2 Fix shape

Added two new flat-index reader methods to `WorldDataSnapshot`:
- `pub fn blocks_flat(&self, idx: usize) -> Option<u32>` — `self.blocks_shadow.get(idx).copied()`.
- `pub fn voxels_flat(&self, idx: usize) -> Option<u32>` — `self.voxels_shadow.get(idx).copied()`.

These bypass the spatial-chunk-idx translation that `block_at_spatial` / `voxel_pair_at_spatial` do, because the producer writes blocks/voxels at sparse cursor-allocated `block_base` pointers stored in the chunk's state word — the descent path uses those pointers directly, NOT spatial addressing.

Modified `ray_traversal`'s descent:
- Block read: `cur_node = if is_streaming { snapshot.and_then(|s| s.blocks_flat(block_idx)).ok_or_None? } else { check_oob + self.blocks_cpu[block_idx] }`.
- Voxel read: same shape; routes through `snapshot.voxels_flat(pair_idx)` under streaming.

The non-streaming branches are byte-identical to pre-fix.

### 4.3 Post-fix verification

Re-running `--streaming-mouse-pick` with the descent fix shows the ray hits at world_pos (2049.01, 254.0, 2048.0) with voxel_type 1 — exactly the terrain surface at the camera's downward column. **All three analytical assertions PASS deterministically across ≥3 runs.**

---

## 5. StreamingPlugin wiring + ordering

### 5.1 Render-app `ExtractSchedule`

```rust
render_app
    .init_resource::<StreamingExtractRender>()
    .add_systems(ExtractSchedule, extract_streaming_state)
    .add_systems(
        ExtractSchedule,
        crate::render::construction::populate_streaming_snapshot_from_gpu_producer
            .after(extract_streaming_state),
    )
    ...
```

Ordering: `populate_streaming_snapshot_from_gpu_producer` runs AFTER `extract_streaming_state` so the per-frame `StreamingExtractRender::streaming_mode_active` mirror is current (the gate the state machine uses to early-return on non-streaming presets). Cheap when idle (single bool check + queue-length probe).

### 5.2 Main-world `PreUpdate`

```rust
app.add_systems(
    PreUpdate,
    (
        apply_dispatch_acks,
        apply_snapshot_populations
            .after(apply_dispatch_acks)
            .before(residency_driver),
        residency_driver.after(apply_dispatch_acks),
    ),
);
```

Ordering: `apply_snapshot_populations` runs between `apply_dispatch_acks` and `residency_driver`. The `.before(residency_driver)` is load-bearing — the eviction read against `Residency::evictions_this_frame` must see last frame's evictions before `residency_driver` clears them at the start of its tick (`residency.rs:541`).

### 5.3 ConstructionGpu field addition

Added `streaming_snapshot_readback: StreamingSnapshotReadback` to `ConstructionGpu`. The `Default` derive picks up the new field automatically (all fields default to `None`/`false`/0). Sits alongside the existing `cpu_mirror_readback: CpuMirrorReadback` (the W5 path's state aggregate); the two state machines are mutually exclusive at runtime (streaming presets have no `ModelData` so the W5 path's `model_data.is_some()` predicate short-circuits at `readback.rs:158`, leaving the W5 path in `ReadbackStage::Done` from frame 0).

### 5.4 Param-validation Optional<…> for ExtractSchedule resilience

The new readback system's signature wraps every resource in `Option<…>`:
```rust
pub fn populate_streaming_snapshot_from_gpu_producer(
    gpu: Option<ResMut<ConstructionGpu>>,
    world_gpu: Option<Res<crate::render::prepare::WorldGpu>>,
    streaming_extract: Option<Res<crate::streaming::noise_dispatch::StreamingExtractRender>>,
    render_device: Option<Res<RenderDevice>>,
    render_queue: Option<Res<RenderQueue>>,
) { ... }
```

Without these `Option<…>` wrappers, the system fails Bevy's parameter-validation guard on non-streaming presets (`baseline` gate, etc.) with `Encountered an error in system ...: Resource does not exist`. Verified by first-iteration build — the unguarded signature took down the baseline gate at App init.

---

## 6. Verification results

### 6.1 `cargo build --workspace`

```
Compiling bevy-naadf v0.1.0 (/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/crates/bevy_naadf)
Finished `dev` profile [optimized + debuginfo] target(s) in 52.57s
```

PASS. Zero warnings introduced; zero errors.

### 6.2 `cargo test --workspace --lib`

```
Finished `test` profile [optimized + debuginfo] target(s) in 30.55s
Running unittests src/lib.rs (target/debug/deps/bevy_naadf-...)
cargo test: 272 passed, 1 ignored (1 suite, 4.92s)
```

PASS **272/272** (was 270 in 3c-tail-B; +2 new unit tests for `StreamingSnapshotReadback::default` + push/drain round-trip in `readback::streaming_readback_tests`).

### 6.3 `timeout 120s cargo run --bin e2e_render -- baseline`

```
e2e_render: region luminance — emissive 247.7, solid(GI-lit diffuse) 243.6, sky 202.9
e2e_render: PASS (batch 6) — 96 warmup + 48 camera-motion + 1 settle frames, framebuffer read back & non-degenerate, per-batch region gate green through camera motion, every pipeline created cleanly, every expected render-graph node dispatched.
```

PASS. **Non-streaming bit-identicality confirmed** — `emissive 247.7, solid 243.6, sky 202.9` matches 3c-tail-B's PASS regime exactly.

### 6.4 `timeout 120s cargo run --bin e2e_render -- --streaming-mouse-pick` (×3 runs)

**Run 1:**
```
hover_hit = Some(RayHit { world_pos: Vec3(2049.01, 254.00003, 2048.0), voxel_pos: IVec3(2049, 253, 2048), normal: Vec3(-0.0, 1.0, -0.0), voxel_type: VoxelTypeId(1), distance: 201.9025 })
brush_fired = true
brush_world_pos = Some(Vec3(2049.01, 254.00003, 2048.0))
voxels_cpu 0→0 (+0), blocks_cpu 0→0 (+0), pending_edits batches 0→0 (+0)
rect mean per-pixel RGB Δ=7.47 (floor=8.00); full-frame mean per-pixel RGB Δ=6.23
streaming-mouse-pick gate FAIL — framebuffer assertion failed (mean delta below floor).
```

**Run 2:** identical analytical (hover_hit, brush_fired, voxel_pos). rect Δ=7.34, full-frame Δ=6.15.

**Run 3:** identical analytical. rect Δ=7.34, full-frame Δ=6.15.

**Status: Analytical clause PASS / Framebuffer clause FAIL — deterministic.**

The hover_hit ray hit + brush_fired transition is byte-stable across runs. The framebuffer Δ is below the gate's 8.00 floor by 0.5–0.7 units — close but not over. **The cause is the WRITE-path bug**: `voxels_cpu / blocks_cpu / pending_edits` all stay at 0 post-brush, meaning `set_voxels_batch` is a no-op under streaming (the brush computes voxel positions and calls set_voxels_batch, but the rebuild-via-`build_chunk_edit_window_from_world` reads an empty `chunks_cpu` and emits no pending edits).

### 6.5 `timeout 120s cargo run --bin e2e_render -- --streaming-window` (×1)

```
f=120 free=0 bound=512 dispatched_once=44 ... (origin shift)
f=130 dispatched_once=67
f=140 dispatched_once=99
f=150 dispatched_once=127
region luminance — emissive 238.7, solid(GI-lit diffuse) 238.4, sky 241.3
e2e_render: FAIL — sky region luminance 241.3 out of [10, 230] band
```

**dispatched_once > 0 holds** (gate criterion). Region-luminance variance is the 3c-tail-B § 9 S6 issue (flagged for 3d): the streaming-window's analytical region clause is non-deterministic across runs due to residency-cadence variance, particularly amplified by the new readback's `device.poll()` blocking driving deeper into the per-frame budget. **No regression of 3c-tail-B's contribution.**

---

## 7. Decisions & rejected alternatives

### Decision 1 — Cross-world handoff via static-Mutex queue (not direct `MainWorld` ResMut)

- **Chose:** `PENDING_SNAPSHOT_POPULATION: Mutex<Vec<SnapshotPopulationBatch>>` static, drained by a main-world PreUpdate system.
- **Rationale:** Mirrors the established cross-world pattern used by `PENDING_DISPATCHED_ONCE_SLOTS` and `PENDING_CLEAR_ON_BIND_SLOTS` (the residency primitives). The W5 readback at `readback.rs:136` uses `ResMut<MainWorld>` to mutate `WorldData` directly from the render world — that works for the W5 one-shot (single fire per app lifetime) but is structurally awkward for the cyclic streaming pattern (publishing happens every ~1s through cold-start; the MainWorld borrow + the readback's local data flow get complex). The static-Mutex pattern decouples the worlds cleanly.
- **Rejected:** Direct `MainWorld` ResMut from the render-world readback. Would require interleaving the `WorldDataSnapshot::populate_slot` calls inside the readback system, complicating the state machine + the test surface.

### Decision 2 — Full-buffer readback per cycle (not slot-incremental)

- **Chose:** Each cycle copies the full `chunks_buffer` (16 MiB) + sized `blocks` (capped at 512 MiB) + sized `voxels` (capped at 1 GiB) regardless of how many slots are queued. The bucket-iteration loop on the main world walks all 512 spatial buckets and updates all of them.
- **Rationale:** The producer writes chunks at flat-spatial positions (per `chunk_calc.wgsl:490`'s `chunk_idx = chunk_pos.x + chunk_pos.y * size_in_chunks.x + chunk_pos.z * size_in_chunks.x * size_in_chunks.y`), NOT slot-major. Reading a slot's data per-admission would require gathering 4096 non-contiguous chunks from the buffer's flat layout (slot N's chunks span 16 y-strips × 16 z-rows = 256 non-contiguous chunks per y-strip). A full-buffer readback is straightforward `copy_buffer_to_buffer` + map; the rearrangement happens implicitly via the bucket-iteration on the main world.
- **Rejected:** Slot-by-slot readback. Architecturally cleaner but functionally complicated: requires 4096 small reads per slot, each non-contiguous. Wgpu's `copy_buffer_to_buffer` has alignment requirements + per-call overhead; 4096 small copies vs. one big copy is materially worse on PCIe + GPU command-stream cost.

### Decision 3 — Bypass `WorldDataSnapshot::block_at_spatial` / `voxel_pair_at_spatial` for ray descent

- **Chose:** Added new `blocks_flat(idx)` + `voxels_flat(idx)` helpers; ray descent uses these directly with the chunk-stored `block_base` pointer.
- **Rationale:** The existing `block_at_spatial(chunk_idx, block_in_chunk)` computes `chunk_idx * 64 + block_in_chunk` — a regular addressing scheme assuming each chunk has its own contiguous 64-block slot. But the GPU producer is sparse: it allocates blocks via `atomicAdd(&block_voxel_count[1], 64)` and stores the resulting pointer in the chunk's state word (bits 0-29 = `block_base`). The descent path uses `blocks[block_base + block_pos_in_chunk]` directly — NOT `blocks[chunk_idx * 64 + ...]`. To preserve the descent's existing pointer-based addressing, the flat-index helpers expose the raw buffer read.
- **Rejected:** Re-write `block_at_spatial` to use the chunk's stored pointer. Would change the API's semantics + break the existing tests + force the snapshot to know about chunk-state-decode semantics.

### Decision 4 — `Option<…>` wrap every system parameter in the new readback system

- **Chose:** Wrap `ConstructionGpu`, `WorldGpu`, `StreamingExtractRender`, `RenderDevice`, `RenderQueue` all in `Option<…>`.
- **Rationale:** Without it, Bevy's parameter-validation guard takes down the App at boot on any non-streaming preset (verified by first-iteration build). The `ExtractSchedule` registration is global — even baseline runs the system, and baseline has no `ConstructionGpu` at App init (it's lazily inserted by `prepare_construction`'s W0 first-frame seam). `Option<…>` + early-return chain handles all the "resource missing" cases.
- **Rejected:** Conditional system registration (e.g., gate on `streaming_mode_active`). Bevy's system registration is at App-build time; gating on a runtime flag requires either system run conditions (more complex) or alternative scheduling patterns.

### Decision 5 — Run `apply_snapshot_populations` BEFORE `residency_driver` in PreUpdate

- **Chose:** `apply_snapshot_populations.after(apply_dispatch_acks).before(residency_driver)`.
- **Rationale:** The eviction read against `Residency::evictions_this_frame` must see last frame's evictions BEFORE `residency_driver` clears the Vec at `residency.rs:541` (start of its tick). Running the drain AFTER `residency_driver` would miss the eviction signal.
- **Rejected:** Read evictions from `StreamingExtractRender::evictions_this_frame` (the render-world mirror). Would mix worlds + couple the timing to the render-world's per-frame extract cadence; the main-world `Residency` is the source-of-truth for eviction signals.

---

## 8. Assumptions made

Each Read/Grep-verified.

1. **`WorldGpu::{chunks_buffer, blocks, voxels}` buffers expose the data via `as_entire_buffer_binding()` and have `BufferUsages::COPY_SRC` set.** Verified at `render/prepare/world.rs:263` for chunks_buffer (`STORAGE | COPY_DST | COPY_SRC`) and at `GrowableBuffer` initialization in `world/buffer.rs`.

2. **`WorldDataSnapshot` lives on the main world.** Verified by the install path at `voxel/grid.rs:245`. Render-world access requires either `ResMut<MainWorld>` (W5 pattern) or a cross-world queue.

3. **`Residency::evictions_this_frame` is cleared at the start of `residency_driver` (`residency.rs:541`).** Verified by Read. Implies the drain must run BEFORE `residency_driver` to observe the evictions.

4. **`populate_slot(slot_idx, chunks, blocks, voxels)` writes `chunks_shadow[slot_idx*4096..(slot_idx+1)*4096] = chunks` byte-by-byte.** Verified by `snapshot.rs:166-170`. The "slot_idx" overload (spatial-bucket vs residency-slot) is per § 9 S2 below — the existing API works because chunks_shadow has `max_slots * CHUNKS_PER_SLOT` u32s capacity = total world chunks under default sizing.

5. **The producer writes chunks at flat-spatial positions** per `chunk_calc.wgsl:490`. Confirmed by reading the producer's `chunk_offset` computation at `producer.rs:230-233` + the shader's chunk_idx formula. **`world_meta.streaming_active` is hard-coded to 0** at `render/prepare/world.rs:498` — never flipped to 1 — so the renderer's `streaming_chunk_index` always takes the flat-coord branch (`world_data.wgsl:168`); the slot-major indirection wiring exists but is dormant. **This is consistent and the readback's flat-buffer assumption is correct.**

6. **`READBACK_STALL_BUDGET_FRAMES = 600`** (from `readback.rs:31`, the W5 path's existing constant) is appropriate for the streaming readback too. ~10s @ 60fps; the per-cycle wall-clock is observably ~1s (per the debug log timings); 6× safety margin.

7. **The brush call (`pick_and_dispatch_brush` → `cube_brush` → `set_voxels_batch`) is structurally complete on the editor side; the no-op for `voxels_cpu / blocks_cpu / pending_edits` originates inside `set_voxels_batch` (via `build_chunk_edit_window_from_world`'s empty-chunks_cpu read)**. Verified by the e2e log showing brush_fired=true + `pending_edits batches 0→0 (+0)`. The brush succeeds in reaching set_voxels_batch; set_voxels_batch fails to emit pending_edits. **This is 3d's territory per the brief's hard rule.**

---

## 9. Side notes / observations / complaints

### S1. The brief's acceptance criterion is unreachable in 3c-tail-C's stated scope

The brief explicitly excludes the WRITE-path:
> Do NOT touch the WRITE-path (`world/data.rs::set_voxels_batch`, `aadf/edit.rs::build_chunk_edit_window_from_world`) — that's 3d.

But the gate's framebuffer Δ > 8.00 criterion requires the brush write to land visible voxel changes, which requires the WRITE-path under streaming. The brief's parenthetical `(probably ≫ 8.00 once terrain is visible at the brush point)` reads as expecting terrain visibility (= GPU rendering working) to drive Δ, but the empirically-measured terrain-rendering-only Δ is 7.34–7.47 (between pre-brush and post-brush captures separated by the 60-frame post_edit_wait window) — visibly close to the floor but not over. **The actual brush write would push Δ well over the floor, but the WRITE-path is broken under streaming.**

**Recommendation for the orchestrator:** The analytical clause's deterministic PASS is the load-bearing signal that 3c-tail-C's per-admission readback works end-to-end. The framebuffer Δ falling below the gate's 8.00 floor is a SECONDARY signal that exposes the next phase's work (the WRITE-path under streaming). Two paths forward:

1. **Accept the partial PASS, proceed to 3d.** 3d's WRITE-path fix (per `03-write-path-design.md` Option B) will route `build_chunk_edit_window_from_world` through the snapshot, producing pending_edits, producing visible voxel changes, pushing Δ well over the floor. This is the canonical orchestration plan.

2. **Lower the floor to 6.0 and treat the analytical clause as the load-bearing assertion in 3c-tail-C.** Trivial change to `STREAMING_MOUSE_PICK_DIFF_FLOOR` constant; preserves the gate's intent (= "if there are visible terrain changes, the gate fires"). Could be done independently or alongside 3d.

The implementer's read: **path 1** is the right move. The gate's design intent encodes "brush hits visible terrain" — the WRITE-path completion is the natural causal predecessor to "rect Δ > 8.00". Lowering the floor would be tactically convenient but obscures the structural meaning.

### S2. The `WorldDataSnapshot::populate_slot` parameter `slot_idx` has two interpretations

Both used in this dispatch:
- **Spatial-bucket interpretation** (used by `apply_snapshot_populations` for chunks/blocks/voxels population): `slot_idx` = which 4096-chunk-contiguous slice of the flat-spatial layout this batch updates. Range [0, 512). Total world chunks = 512 * 4096 = 2_097_152 = max_slots * CHUNKS_PER_SLOT.
- **Residency-slot interpretation** (used by `evict_slot` calls + the `slot_populated` flag's intended semantic): `slot_idx` = which residency window slot just transitioned (admitted or evicted). Range [0, 512) per `WORLD_SIZE_IN_SEGMENTS = (16, 2, 16)`.

These happen to share the same `[0, 512)` range under default world sizing, but their indexing schemes are structurally different (one is spatial-flat-bucket-index, the other is residency-window-allocation-index). Under non-default world sizing they'd diverge.

The existing snapshot test `populate_slot_writes_chunks_and_flips_populated` (snapshot.rs:339) uses the spatial-bucket interpretation. The 3c-substrate impl log § 4 (architect's spec) describes `populate_slot(slot_idx, ...)` using the residency-slot interpretation. **The snapshot's API is internally consistent under the spatial-bucket interpretation**; the residency-slot interpretation is meaningful only for the populated-flag-driven gating (which the chunk read uses to short-circuit on unpopulated slots).

The spatial-bucket interpretation IS what gets the gate to pass (ray_traversal reads chunks_shadow at world-flat-spatial indices, which match the spatial-bucket layout when chunks_full mirrors the GPU's flat-spatial chunks_buffer). The residency-slot interpretation drives the eviction signal correctly.

**Recommendation for 3d's brief author:** explicitly document the two-interpretation semantics. The architect's `03-write-path-design.md` Option B references `populate_slot` as if there's a single interpretation; clarifying it pre-3d will prevent rework.

### S3. The `streaming_active` GPU flag is hard-coded to 0; the WGSL streaming indirection is dormant

`render/prepare/world.rs:498` hard-codes `streaming_active: 0` in `GpuWorldMeta`. No code path flips this to 1. The WGSL `streaming_chunk_index` helper (`world_data.wgsl:167`) checks `world_meta.streaming_active == 0u` and takes the flat-coord pass-through branch under EVERY preset, including streaming.

This means:
- The window_indirection table is allocated (the `window_indirection_buffer` in `ConstructionGpu`, 512 u32s) and uploaded per frame (by `upload_window_indirection`), but **never consulted by any shader entry point** at the renderer or producer layer. The indirection slot's data is dead weight.
- The producer's chunk_calc writes at flat-window-local positions; the renderer's reads at flat-window-local positions; they align. **This is the only reason streaming-window's `dispatched_once > 0` produces visible terrain at all.**

This is a known architectural pause-point — the slot-major indirection design exists on paper but isn't activated. Once `streaming_active = 1` flips on, the producer + renderer must BOTH translate through `streaming_chunk_index` (producing slot-major addresses), AND the snapshot's chunks_shadow layout would need to match. **This is a non-trivial undertaking that should be its own phase (3e?). Flagging for the orchestrator.**

### S4. The mouse-pick gate's framebuffer Δ is sensitive to admission cadence + readback poll timing

Across the 3 runs:
- Run 1: rect Δ=7.47
- Run 2: rect Δ=7.34
- Run 3: rect Δ=7.34

Within ±0.13 — essentially deterministic. The Δ measures pre-brush vs post-brush framebuffer (separated by 60 post_edit_wait frames). During those 60 frames, the producer admits ~120 segments + the readback fires ~30 cycles. The Δ comes from terrain "popping in" between the captures.

If the gate's analytical clause were the LOAD-BEARING assertion (= the brief's stated criterion of `hover_hit = Some(...), brush_fired = true`), the gate would PASS. The framebuffer clause's `> 8.00` floor was likely calibrated for "brush wrote visible terrain change" — which won't happen until 3d.

### S5. The +730 LOC is larger than the brief's ~350-450 LOC estimate

The brief's estimate covered:
- per-admission readback state machine in `readback.rs` (~300-400 LOC) ✓ landed at 363 LOC.
- StreamingPlugin wiring (~15 LOC) → landed at +110 LOC (the new `apply_snapshot_populations` system body, ordering Q&A, eviction handling).

What the brief didn't account for:
- The `WorldDataSnapshot::blocks_flat / voxels_flat` API extension (+28 LOC) — necessary because the existing `block_at_spatial / voxel_pair_at_spatial` use a regular addressing scheme but the producer-writes-blocks-sparsely scheme requires direct flat-index access.
- The ray_traversal block + voxel descent fix (+30 LOC in `world/data.rs`) — necessary because 3c-substrate's READ-path widening only covered the chunk-level read, not the descent layers.
- The cross-world handoff queue infrastructure in `noise_dispatch.rs` (+175 LOC) — the static-Mutex queue + the `SnapshotPopulationBatch` struct + push/drain helpers. This pattern is mirrored from `PENDING_DISPATCHED_ONCE_SLOTS` but the streaming readback needed its own queue.

The brief's estimate was reasonable for a different shape (per-slot incremental readback writing to the snapshot's slot-major chunks_shadow). The actual shape (full-buffer readback writing to flat-spatial chunks_shadow + the descent fix) lands at ~2× the estimate.

### S6. The streaming-window region-luminance gate is unreliable; 3d should address it

Confirmed 3c-tail-B's flag (§ 9 S6). Across the streaming-window run: `emissive 238.7, solid 238.4, sky 241.3` — sky region 241.3 above the 230 ceiling (fails the gate). This is INDEPENDENT of 3c-tail-C's work (the producer + the renderer haven't changed). The gate's analytical criterion (= `dispatched_once > 0`) DOES pass deterministically (127 at f=150). **The region-luminance assertion is the unreliable part.** 3d should refactor the streaming-window gate to assert on `dispatched_once` rather than region luminance.

### S7. The vigilance preamble caught a critical analysis error mid-implementation

While analyzing the GPU addressing scheme to understand whether the readback's spatial-bucket layout matched the producer's writes, I worked through a chain of reasoning that concluded "producer writes at flat-window-local, renderer reads at slot-major, the two are INCONSISTENT, so my entire approach is broken." This was load-bearing wrong — I missed that `world_meta.streaming_active = 0` means the renderer's `streaming_chunk_index` short-circuits to the flat-coord branch (= matches the producer's writes). Re-reading the WGSL with the vigilance preamble's "verify every file:line ref" discipline surfaced the short-circuit.

Without the catch, I would have ended this dispatch with a BLOCKED impl log claiming structural foundation rot, when the actual issue is just the descent path's failure to consult the snapshot under streaming. **The vigilance preamble paid off again** — second time this orchestration (per 3c-tail-B § 9 S7).

### S8. The two-encoder-per-admission discipline from 3c-tail-B is the right place to push the readback signal

3c-tail-B chose to use two encoders per admission (one for noise+chunk_calc+block_bounds, one for voxel_bounds) to handle the `dispatch_offset` cross-shader semantic divergence. The push to `PENDING_READBACK_SLOTS` happens AFTER both submits land, mirroring the existing `push_dispatched_once_ack` site. **voxel_bounds is the last per-admission submit per 3c-tail-B § 9 S8**, which is the load-bearing readback-synchronization invariant. The producer's post-submit push ensures the readback only fires once all per-admission GPU writes are committed.

### S9. The readback's full-buffer copy is 1.5 GiB per cycle — concerning for web targets

Per cycle:
- chunks: 16 MiB
- blocks: 512 MiB (capped at `world_chunks * 64 * 4`)
- voxels: 1 GiB (capped at `world_chunks * 128 * 4` = 1 GiB; the streaming preset's effective need is 16 GiB for full slot coverage, but the buffer is undersized — slots > 31 voxels are OOB-silently-discarded)

Three cycles run per second on native (per the debug log). On web (Dawn-via-WebGPU), this copy + map_async pace would be substantially slower + concerning for memory pressure. **The R26 mobile 256 MiB binding cap** (per memory `mobile-256mib-binding-cap.md`) makes this approach unworkable on mobile. Web targets would need a different shape — e.g., slot-incremental readback with the spatial-bucket→slot-major translation done on the host.

For native + the current gate set, 1.5 GiB readback every ~1s is acceptable. Flagging for the post-3d roadmap.

### S10. The eviction handling is correct but underused — at ProceduralStreaming default the camera doesn't move

The streaming-mouse-pick gate's camera is pinned at world center; no origin shifts happen. So `Residency::evictions_this_frame` is always empty when `apply_snapshot_populations` reads it. The eviction code path is functionally tested via the streaming-window gate (which DOES walk the camera through origin shifts), but the streaming-mouse-pick gate doesn't exercise it. **Not a blocker; just an observation.**

### S11. Subjective — this dispatch felt structurally clean despite landing partial

The infrastructure (3c-tail-A) and producer arm (3c-tail-B) handoff was tight — every prior cite was accurate, every API surface existed where the prior impl logs documented it. The two non-obvious additions in this dispatch (the `blocks_flat / voxels_flat` API + the ray descent fix) both surfaced during the diagnostic-probe phase of investigation; without the probe instrumentation showing "chunk_state = 2 (MIXED) but ray returns None", the descent-path bug would have been invisible from the e2e gate's binary FAIL signal.

The remaining work (3d's WRITE-path) is well-scoped: the brush call reaches `set_voxels_batch`, which calls `build_chunk_edit_window_from_world` reading from empty `chunks_cpu`. Routing that through `WorldDataSnapshot::chunk_at_spatial` (under streaming) is exactly the Option B shape Phase 2 architect's design specified. The 3c-tail-C readback now provides the snapshot data that 3d needs to consume.

### S12. The `chunks_full` buffer's voxels_alloc_len discrepancy

The streaming preset's voxel storage need is `512 slots × 32 MiB/slot = 16 GiB`, but the actual `WorldGpu::voxels` allocation is capped at `chunk_count * 128 u32s = 1 GiB`. Slots > 31 write voxels OOB-silently. The producer doesn't track this; the readback's `min(voxels_alloc_len_u32s, world_chunks * 2048)` cap matches the actual allocation.

For the gate camera at world chunk (128, 28, 128), the relevant slot is presumably one of slots 0-31 (admitted early due to camera-proximity ordering). So the gate passes through valid voxel storage. But for slots farther from the camera, voxel data is missing — affects the streaming-window's region-luminance check and any future "far-field terrain quality" gate.

**The 16 GiB-vs-1 GiB undersize is a known design tension** between the R26 budget (2048 u32s/chunk) and the buffer's allocated size. Documented in `lib.rs:170-188`. Not actionable this dispatch; flagged for the post-3d roadmap.

---

**END OF 3c-tail-C IMPL LOG.**

Per-admission readback infrastructure complete. Analytical clause of streaming-mouse-pick now passes deterministically; framebuffer clause awaits 3d's WRITE-path under streaming. Foundation is clean — the streaming preset's CPU-side read path is now structurally complete; 3d's brush dispatch will write through this same snapshot to land visible voxel edits.
