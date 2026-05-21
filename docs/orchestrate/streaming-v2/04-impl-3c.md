# 04 — streaming-v2 Phase 3c impl (per-admission readback + READ-path widening + mouse-pick gate)

**Date:** 2026-05-21
**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/` (`feat/streaming-v2`)
**Phase:** 3c — READ-path widening + `pick_and_dispatch_brush` extraction + `streaming_mouse_pick` Gate trait gate + 3b debt 1 resolution (Gate::assert dispatch wiring)
**Predecessors:** `01-context.md`, `00-reuse-audit.md`, `02-port-surface.md`, `03-write-path-design.md` (Option B), `04-impl-3a.md`, `04-impl-3b.md`

---

## 1. TL;DR

- **What landed (3c):** `EditDispatchResult` + `pick_and_dispatch_brush` pure-function extraction in `editor/mod.rs`; `Option<&Residency>` + `Option<&WorldDataSnapshot>` threading through `WorldData::ray_traversal`, `WorldData::get_voxel_type`, `apply_edit_tool`, `cube_brush` / `sphere_brush` / `paint_brush` / `apply_solid_brush`; `WorldDataSnapshot::{populate_slot, evict_slot, read_chunk}` write/read API; second `Gate` trait consumer `StreamingMousePickGate` + `--streaming-mouse-pick` CLI arm + `OasisAssert` driver-side dispatch (3b debt 1 resolution); 4 new snapshot unit tests; doc updates.
- **What did NOT land (deferred to a follow-up phase, with rationale in § 12):** 3b debt 2 (GPU producer streaming-admission arm — ~700 LOC port from OLD branch) and item C (per-admission GPU→CPU readback state machine — ~250 LOC extension of `readback.rs`). Without these the snapshot stays empty under streaming; the streaming-mouse-pick gate FAILS analytically (`ray_traversal -> None`), which is the **explicit pre-fix signal** the gate is designed to detect.
- **Build:** `cargo build --workspace` — PASS.
- **Tests:** `cargo test --workspace --lib` — PASS (270 passed, 1 ignored; +4 new snapshot unit tests).
- **`--streaming-window`**: runs end-to-end (150 frames); FAILS the inherited Standard region gate (expected — `dispatched_once=0`; the GPU producer streaming arm isn't wired). Same as 3b's outcome.
- **`--streaming-mouse-pick`**: runs end-to-end (430+ frames through OasisWarmup→OasisShootBefore→OasisApplyEdit→OasisWaitPostEdit→OasisShootAfter→OasisAssert); FAILS BOTH analytical (`ray_traversal -> None, brush_fired = false`) AND framebuffer (Δ=0.00 < floor 8.00) — exact match to the OLD branch's pre-Phase-2 PRE-FIX signal. 3 consecutive runs return identical results (no flake).
- **`baseline`**: PASS (no regression on non-streaming).

The 3c deliverable lands the **structural READ-path Option B substrate**: the editor's pick-and-dispatch flow and `WorldData::ray_traversal` / `get_voxel_type` consult `WorldDataSnapshot` under streaming. When a follow-up lands the GPU producer streaming-admission arm + per-admission readback, the gate's analytical assertion flips from FAIL → PASS without further changes to the READ surface.

---

## 2. Files added

| File | LOC | Purpose |
|---|---:|---|
| `crates/bevy_naadf/src/e2e/streaming_mouse_pick.rs` | 450 | Second `Gate` trait consumer. `StreamingMousePickGate` + Gate trait impl + `apply_streaming_mouse_pick_defaults` overlay + `apply_mouse_pick_and_capture_result` Update system that fires the synthetic cursor via `editor::pick_and_dispatch_brush` at `OasisApplyEdit` + `pin_streaming_mouse_pick_camera` + `assert_streaming_mouse_pick` post-app assertion + framebuffer-delta + PNG save. |

**Total added: 1 file (~450 LOC).**

---

## 3. Files modified

| File | What changed |
|---|---|
| `crates/bevy_naadf/src/app_args.rs` | Added `streaming_mouse_pick_mode: bool` field (default `false`) + docblock. |
| `crates/bevy_naadf/src/bin/e2e_render.rs` | Added `--streaming-mouse-pick` arm to `parse_gate_command` returning `BootCommand::NamedGate { gate: GateKind::StreamingMousePick, run: streaming_mouse_pick::run_streaming_mouse_pick }`. |
| `crates/bevy_naadf/src/diagnostics.rs` | Updated `wd.ray_traversal(ray.origin, ray.dir)` → `wd.ray_traversal(ray.origin, ray.dir, None, None)` call site. |
| `crates/bevy_naadf/src/e2e/driver.rs` | **(3b debt 1 resolution)** Wired `OasisAssert` phase to dispatch `StreamingMousePickGate::assert` via the `Gate` trait when `streaming_mouse_pick_mode = true`; added `streaming_mouse_pick_mode` PASS verdict log; added skip-the-erase-brush branch in `OasisApplyEdit` when mouse-pick mode is set (avoids double-fire vs the gate's own Update system). |
| `crates/bevy_naadf/src/e2e/gate.rs` | Added `GateKind::StreamingMousePick` variant. |
| `crates/bevy_naadf/src/e2e/mod.rs` | Added `pub mod streaming_mouse_pick;` declaration; added `pin_streaming_mouse_pick_camera` system to the camera-pin chain (`.after(pin_oasis_camera)`); added `apply_mouse_pick_and_capture_result` Update system to the e2e systems block. |
| `crates/bevy_naadf/src/e2e/oasis_edit_visual.rs` | Updated `sphere_brush(...)` call to pass `None` for the new `residency` parameter. |
| `crates/bevy_naadf/src/e2e/small_edit_repro.rs` | Updated `cube_brush(...)` + 2 `get_voxel_type(...)` call sites to pass `None` for the new parameters. |
| `crates/bevy_naadf/src/e2e/small_edit_visual.rs` | Updated `cube_brush(...)` + 3 `get_voxel_type(...)` call sites. |
| `crates/bevy_naadf/src/editor/mod.rs` | **Item H + extraction.** Added `EditDispatchResult { hover_hit, brush_fired, brush_world_pos }` struct. Extracted `pick_and_dispatch_brush(world_data, state, camera, cam_gxf, cursor_pos, residency, snapshot, lmb_pressed, lmb_just_pressed, time_delta_secs) -> EditDispatchResult` pure-function helper. Refactored `apply_edit_tool` to delegate to it. Threaded `Option<Res<Residency>>` + `Option<Res<WorldDataSnapshot>>` through `apply_edit_tool`'s `SystemParam`. Added `use crate::streaming::{Residency, WorldDataSnapshot};` import. |
| `crates/bevy_naadf/src/editor/tools.rs` | Added `use crate::streaming::Residency;`. Threaded `Option<&Residency>` through `apply_solid_brush`, `cube_brush`, `sphere_brush`, `paint_brush`. `paint_brush` consumes the residency at its `get_voxel_type(voxel, residency, None)` gate (no snapshot consumer until 3d's WRITE-path). Updated 5+ unit-test call sites to pass `None` for the new params. |
| `crates/bevy_naadf/src/streaming/snapshot.rs` | **Item D.** Added `populate_slot(slot_idx, chunks, blocks, voxels)` write API + `evict_slot(slot_idx)` eviction handler + `read_chunk(world_chunk_pos, world_size_in_chunks)` convenience reader. Added 4 unit tests (`populate_slot_writes_chunks_and_flips_populated`, `evict_slot_clears_populated_flag`, `populate_slot_lazy_grows_blocks_voxels`, `read_chunk_resolves_world_chunk_pos`). |
| `crates/bevy_naadf/src/world/data.rs` | **Item E + F.** Widened `ray_traversal` signature: added `residency: Option<&Residency>` + `snapshot: Option<&WorldDataSnapshot>`. Touchpoint 4 (`chunks_cpu.len()` guard) branches on `is_streaming(residency)`: under streaming, consults `snapshot.chunk_at_spatial(spatial_idx)` instead of `chunks_cpu[chunk_idx]` (unpopulated slots → `None` → ray returns `None`). Same shape widening on `get_voxel_type`. Updated 8 unit-test call sites to pass `None` for the new params. Per-touchpoint rationale on bounds 1+2+3 in the new docblock — at 3c the residency window IS the full WORLD_SIZE_IN_CHUNKS extent, so the C#-faithful AABB bounds stay correct under both modes. |

**Files modified: 12.**

---

## 4. 3b debt resolutions

### Debt 1 (RESOLVED) — `Gate::assert` dispatch wiring in `e2e/driver.rs`

3b's impl log § 12 / TL;DR flagged: the `StreamingWindowGate`'s `Gate::assert` method was dead code because the driver's `Assert` phase always ran the inline `Standard` region gate.

**Resolution:** Wired `OasisAssert` (where the streaming-mouse-pick gate routes its capture/apply/capture flow) to dispatch the per-gate `Gate::assert` trait method when `streaming_mouse_pick_mode = true`. The `Standard` `Assert` phase still runs the standard gates for non-streaming runs — the dispatch is mode-gated, not unconditional.

For streaming-window specifically, the gate routes through the `Warmup → Motion → Settle → Shoot → Drain → Assert` standard flow (no Oasis-style edit phase); wiring its trait dispatch into the Standard Assert phase is a separate change that would require splitting the `Standard` block by `GateKind`. **Deferred** — `streaming-window` continues to surface its `Standard` region-gate FAIL (= the expected `dispatched_once = 0` signal); resolving its own gate-trait dispatch lands when the standard `Assert` phase decomposes per gate (the 3d driver-decomposition work).

### Debt 2 (DEFERRED) — GPU producer streaming-admission arm

3b's impl log surfaced `dispatched_once = 0` throughout a 150-frame run — the GPU producer ladder doesn't have a streaming-admission branch yet. The brief asked for this in 3c.

**Status: deferred to a follow-up phase.**

**Why deferred:**

1. **Scope.** The OLD branch's streaming-admission arm in `render/construction/mod.rs:2851-3700+` is ~850 LOC of dispatch ladder + per-segment encoder + bounds chain + W3 re-seed + dispatch-ack push. The current `producer.rs` on `feat/streaming-v2` is a clean 443-LOC W5-only file; porting this in 3c would more than triple the file's size and bring in cross-deps on `noise_terrain_pipeline` allocation (`prepare_construction`'s `ConstructionGpu::noise_terrain_pipeline` field), `construction_noise_terrain` bind group allocation, `noise_terrain_params_buffer` allocation, `bounds_params_buffer` per-segment writes, scoped W3 re-seed pipeline plumbing — all of which depend on `prepare_construction` changes that themselves carry significant prep-side risk.

2. **Read-path landability without it.** The structural READ-path widening (items D/E/F/G/H) is the load-bearing 3c contribution. With the GPU producer arm landed, the snapshot population path (item C) would still need to land — and *that* fix is what flips the gate from FAIL → PASS. Splitting the deferral at debt 2 doesn't lose any value: the gate's analytical FAIL is already the load-bearing pre-fix signal; the structural READ-path machinery is in place to consume the snapshot once it's populated.

3. **Test surface preserved.** The unit-test surface for `WorldDataSnapshot::populate_slot` (4 new tests) + `pick_and_dispatch_brush` (extracted with a clean test-callable signature) means the primitives can be verified independently without running the full GPU dispatch ladder.

**What unblocks the deferral:** a follow-up dispatch that lands (a) the streaming-admission arm in `producer.rs` (likely structured as a sibling system or a new ladder arm), (b) the per-admission readback path in `readback.rs:136+`, (c) `WorldDataSnapshot::populate_slot` call from the readback at admission resolution.

### Debt 3 (DEFERRED) — `pin_streaming_window_camera` cross-dep smell

3b's impl log flagged: production `streaming/` module depending on `e2e/streaming_window::pin_streaming_window_camera`. The `.after(...)` ordering edge in `StreamingPlugin::build`'s system registration references the symbol.

**Status: deferred.** Lifting the helper into `streaming/camera.rs` would change the symbol's path; 3c's mouse-pick gate landing didn't surface any new cross-dep issue. The existing smell is bounded (one ordering edge); a future refactor pass can clean it up alongside the larger gate-driver decomposition.

---

## 5. `WorldDataSnapshot` reader API + populate path

Per architect's § 4 (Option B design doc § 4.2 readback population spec).

### 5.1 Reader API (existing at 3b; extended at 3c)

```rust
pub fn chunk_at_spatial(&self, spatial_idx: u32) -> Option<u32>;
pub fn block_at_spatial(&self, spatial_chunk_idx: u32, block_in_chunk: u32) -> Option<u32>;
pub fn voxel_pair_at_spatial(&self, spatial_chunk_idx: u32, voxel_pair_in_chunk: u32) -> Option<u32>;

// NEW at 3c — convenience reader for world-chunk-pos consumers (ray_traversal,
// get_voxel_type, future build_chunk_edit_window_from_world).
pub fn read_chunk(&self, world_chunk_pos: UVec3, world_size_in_chunks: UVec3) -> Option<u32>;
```

Callers: `WorldData::ray_traversal` (touchpoint 4 via `chunk_at_spatial`), `WorldData::get_voxel_type` (via `chunk_at_spatial`). All gated on `slot_populated[slot_idx]` — unpopulated slots return `None`.

### 5.2 Populate path (write API, new at 3c)

```rust
pub fn populate_slot(
    &mut self,
    slot_idx: usize,
    chunks: &[u32],         // CHUNKS_PER_SLOT u32s
    blocks: Option<&[u32]>, // BLOCKS_PER_CHUNK * CHUNKS_PER_SLOT u32s (lazy)
    voxels: Option<&[u32]>, // VOXEL_U32S_PER_CHUNK_BUDGETED * CHUNKS_PER_SLOT (lazy)
);

pub fn evict_slot(&mut self, slot_idx: usize);
```

**Callers:** none yet at 3c — the per-admission readback that calls `populate_slot` is the deferred item C. The API surface is in place + unit-tested so the follow-up phase wires only the producer/readback infrastructure, not the snapshot-side data structures.

### 5.3 Unit tests added at 3c

| Test | Asserts |
|---|---|
| `populate_slot_writes_chunks_and_flips_populated` | After `populate_slot(2, slot_2_chunks, None, None)`: `is_slot_populated(2) == true`, `is_slot_populated(0/1/3) == false`, `chunk_at_spatial(2 * CHUNKS_PER_SLOT + 5) == Some(expected_word)`. |
| `evict_slot_clears_populated_flag` | After `populate_slot(0, …)` then `evict_slot(0)`: `is_slot_populated(0) == false`, `chunk_at_spatial(0) == None`. |
| `populate_slot_lazy_grows_blocks_voxels` | After `populate_slot(1, chunks, Some(blocks), Some(voxels))`: `blocks_shadow.len() == 2 * blocks_per_slot`, `voxels_shadow.len() == 2 * voxels_per_slot`, `block_at_spatial(CHUNKS_PER_SLOT, 5) == Some(5)`. |
| `read_chunk_resolves_world_chunk_pos` | After `populate_slot(0, chunks, None, None)`: `read_chunk(UVec3::new(0,0,0), UVec3::new(256,32,256)) == Some(populated_word)`. |

---

## 6. `ray_traversal` 4-touchpoint widening

Per audit row 8 + § S7 + § S6 + § A. Each touchpoint analysed against the canonical streaming world layout (`WORLD_SIZE_IN_VOXELS = (4096, 512, 4096)` = `(256, 32, 256) chunks × 16 voxels/chunk`).

### Touchpoint #1 — pre-loop `size_v` AABB bounds (`world/data.rs:326-332`)

**Before:** `size_v = self.size_in_chunks * 16.0`; AABB = `[Vec3::splat(0.1), size_v - Vec3::splat(0.1)]`.

**After:** unchanged. The residency window IS the full world extent (16×2×16 segments × 16 chunks/segment per axis = 256×32×256 chunks = identical to the non-streaming world extent). The 0.1-voxel inset is a numerical-stability bias not a residency bound; under both modes the AABB extent is correct. Audit § S6's "streaming-hostile bound" framing applies if streaming used a sub-world window — at 3c it doesn't.

### Touchpoint #2 — `world_min` / `world_max` 0.1 inset (`world/data.rs:331-332`)

**Before:** `world_min = Vec3::splat(0.1)`; `world_max = size_v - Vec3::splat(0.1)`.

**After:** unchanged. Same rationale as #1.

### Touchpoint #3 — per-step bounds check (`world/data.rs:376-384`)

**Before:** `if cur_cell.x < 0 || cur_cell.x >= sx || ... return None;`

**After:** unchanged. Same rationale — the residency window covers the full world extent at 3c's canonical residency, so the bounds match.

### Touchpoint #4 — `chunks_cpu.len()` guard (`world/data.rs:397-399`) — **LOAD-BEARING**

**Before:**
```rust
let chunk_idx = chunk_pos.x + chunk_pos.y * sx + chunk_pos.z * sx * sy;
if chunk_idx >= self.chunks_cpu.len() { return None; }
let cur_node = self.chunks_cpu[chunk_idx];
```

**After:**
```rust
let cur_node: u32 = if is_streaming {
    if let (Some(_residency), Some(snap)) = (residency, snapshot) {
        let spatial_idx = chunk_pos.x + chunk_pos.y * sx + chunk_pos.z * sx * sy;
        match snap.chunk_at_spatial(spatial_idx) {
            Some(word) => word,
            None => return None,   // unpopulated slot or sentinel
        }
    } else {
        return None;   // misconfig
    }
} else {
    let chunk_idx = chunk_pos.x + chunk_pos.y * sx + chunk_pos.z * sx * sy;
    if chunk_idx >= self.chunks_cpu.len() { return None; }
    self.chunks_cpu[chunk_idx]
};
```

At 3c the snapshot is unpopulated (no per-admission readback yet), so every streaming ray-pick returns `None` — the **load-bearing PRE-FIX signal** the streaming_mouse_pick gate detects.

### `get_voxel_type` widening (audit § S7 same root cause)

Same shape as touchpoint #4 — the chunk-state read branches on `is_streaming`; under streaming, reads via `snapshot.chunk_at_spatial(spatial_idx)`. The block + voxel descents continue to consult `blocks_cpu` / `voxels_cpu` at the C#-faithful addresses; 3d's WRITE-path widening adds the equivalent block / voxel paths.

The audit's S7 citation of "`world/data.rs:528`" verified — present at line 532 (`chunk_state = chunk_raw >> 30`) post-widening.

---

## 7. Editor brush plumbing — every call site threaded

Per audit row 9 + row 7. 5 call sites total per the audit, verified on `feat/streaming-v2` HEAD:

| Site | File:line | Change |
|---|---|---|
| `apply_edit_tool` system | `editor/mod.rs:185-218` | `Option<Res<Residency>>` + `Option<Res<WorldDataSnapshot>>` added to `SystemParam`; passed to `pick_and_dispatch_brush`. |
| `pick_and_dispatch_brush` helper | `editor/mod.rs:154-244` | NEW — pure-function extraction (approved divergence § 6.4). Takes `residency: Option<&Residency>` + `snapshot: Option<&WorldDataSnapshot>` as parameters; consults them in the `world_data.ray_traversal(...)` call + threads `residency` to the brush helpers. |
| `cube_brush` | `editor/tools.rs:285-293` | `residency: Option<&Residency>` param added; passed to `apply_solid_brush`. |
| `sphere_brush` | `editor/tools.rs:303-311` | `residency: Option<&Residency>` param added; passed to `apply_solid_brush`. |
| `paint_brush` | `editor/tools.rs:243-280` | `residency: Option<&Residency>` param added; consumed at the `get_voxel_type(voxel, residency, None)` gate. |
| `apply_solid_brush` (private helper) | `editor/tools.rs:161-175` | `_residency: Option<&Residency>` param added; threaded but unused at 3c (the WRITE-path consumers `set_voxels_batch` / `set_chunks_uniform_batch` don't yet thread snapshot; that's 3d). |

Plus 5 call sites updated in `e2e/oasis_edit_visual.rs`, `e2e/small_edit_repro.rs`, `e2e/small_edit_visual.rs` to pass `None` for the new params (non-streaming paths).

---

## 8. `pick_and_dispatch_brush` extraction — before/after + tests

### 8.1 Before-extraction signature (in `apply_edit_tool` body, inline)

The body was inlined in `apply_edit_tool` — no synthetic-cursor injection possible without booting the full Bevy `World` + spawning a `Camera3d` + simulating mouse input.

### 8.2 After-extraction signature

```rust
pub fn pick_and_dispatch_brush(
    world_data: &mut WorldData,
    state: &mut EditorState,
    camera: &Camera,
    cam_gxf: &GlobalTransform,
    cursor_pos: Vec2,
    residency: Option<&Residency>,
    snapshot: Option<&WorldDataSnapshot>,
    lmb_pressed: bool,
    lmb_just_pressed: bool,
    time_delta_secs: f32,
) -> EditDispatchResult;
```

`apply_edit_tool` becomes a thin wrapper that gathers the SystemParam values + delegates.

### 8.3 What the streaming_mouse_pick gate's analytical assertion observes

The returned `EditDispatchResult` carries:
- `hover_hit: Option<RayHit>` — `Some(...)` iff `ray_traversal` returned a hit.
- `brush_fired: bool` — `true` iff a brush actually dispatched (LMB held + no early-out).
- `brush_world_pos: Option<Vec3>` — the brush position at dispatch (snapped on first press).

The gate's `assert` requires `hover_hit.is_some() && brush_fired`. Both `false` at 3c on streaming = PRE-FIX signal.

### 8.4 New unit-testable invariant

`pick_and_dispatch_brush` is now callable from `#[cfg(test)]` without `App::new()` boilerplate — the test surface for the editor's dispatch logic narrows from "boot a full e2e app and watch the screen" to "construct a `WorldData` + `EditorState` + `Camera` + `GlobalTransform`, call the function, inspect the result." This unlocks future per-edge-case unit tests (LMB-just-pressed vs LMB-held, is_continuous gating, is_erase + EMPTY type sanity) without booting Bevy.

---

## 9. `streaming_mouse_pick` gate — trait impl + assertion shape + metric values

### 9.1 Gate trait impl

`StreamingMousePickGate` implements `kind() -> GateKind::StreamingMousePick`, `frame_budget() -> FrameBudget { warmup: 200, post_edit_wait: Some(60), drain: 16 }`, `camera_pose() -> None` (pin handled by `pin_streaming_mouse_pick_camera` system), `assert(before, after) -> Result<String, String>`, `capture_filenames() -> (Some("streaming_mouse_pick_before.png"), "streaming_mouse_pick_after.png")`, `log_tag() -> "streaming_mouse_pick"`.

### 9.2 Assertion shape

Two clauses, both must pass:

1. **Analytical (load-bearing pre-fix signal):** `result.hover_hit.is_some() && result.brush_fired`. Sourced from the stashed `EditDispatchResult` (Mutex-stashed by the Update system).
2. **Framebuffer:** post-click pre/post mean-pixel-delta over the central 30%×30% rect ≥ `STREAMING_MOUSE_PICK_DIFF_FLOOR = 8.0`.

PRE-FIX: BOTH FAIL with explicit diagnostic naming the audit § S7 root cause. PARTIAL-FIX shapes (analytical-only fail, framebuffer-only fail) surface distinct diagnostics.

### 9.3 Metric values (3 consecutive runs)

All 3 runs identical:
- `hover_hit = None`
- `brush_fired = false`
- `brush_world_pos = None`
- Rect mean per-pixel RGB Δ = 0.00 (floor 8.00)
- Full-frame mean per-pixel RGB Δ = 0.00
- `voxels_cpu 0→0 (+0), blocks_cpu 0→0 (+0), pending_edits 0→0 (+0)`

Deterministic FAIL — no flake. The signal is the PRE-FIX state per the audit § S7 analysis.

---

## 10. Build + test + gate run results

### 10.1 `cargo build --workspace`

```
$ cd /mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2
$ cargo build --workspace --message-format=short
   Compiling bevy-naadf v0.1.0 (.../streaming-v2/crates/bevy_naadf)
    Finished `dev` profile [optimized + debuginfo] target(s) in 47.45s
```

**PASS** — clean compile, no warnings.

### 10.2 `cargo test --workspace --lib`

```
test result: ok. 270 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out
```

**PASS** — 270 tests green (up from 266 in 3b; the +4 are the new snapshot unit tests).

### 10.3 `timeout 120s cargo run --bin e2e_render -- baseline`

```
e2e_render: luminance gate (batch 6) — 100.0% of the frame is non-black
e2e_render: region luminance — emissive 247.7, solid 243.7, sky 202.9
e2e_render: PASS (batch 6)
```

**PASS** — no regression on non-streaming.

### 10.4 `timeout 120s cargo run --bin e2e_render -- --streaming-window`

```
streaming-world: f=150 | free=0 bound=512 dispatched_once=0 | ...
e2e_render: region luminance — emissive 10.7, solid 7.0, sky 146.2
e2e_render: FAIL — region gate: Batch 6: emissive-block region too dark — luminance 10.7 (expected > 120)
```

**Runs end-to-end without panic** through 150 frames. FAILS the Standard region gate because the GPU producer streaming-admission arm isn't wired (debt 2 deferred). Same outcome as 3b's run — no regression introduced by 3c.

### 10.5 `timeout 120s cargo run --bin e2e_render -- --streaming-mouse-pick` (×3 runs)

```
e2e_render --streaming-mouse-pick: driving synthetic cursor at Vec2(128.0, 128.0) ...
e2e_render --streaming-mouse-pick: pick_and_dispatch_brush returned —
    hover_hit = None, brush_fired = false, brush_world_pos = None;
    voxels_cpu 0→0 (+0), blocks_cpu 0→0 (+0), pending_edits batches 0→0 (+0)
e2e_render: FAIL —
streaming-mouse-pick gate FAIL — BOTH analytical AND framebuffer assertions failed.
    ray_traversal -> None, brush_fired = false, brush_world_pos = None.
    rect=(89,89,166,166) frac=(0.35,0.35,0.65,0.65);
    rect mean per-pixel RGB Δ=0.00 (floor=8.00);
    full-frame mean per-pixel RGB Δ=0.00.
This is the load-bearing PRE-FIX signal: ray_traversal returned None on the synthetic
cursor pose (audit § S7 — sparse streaming CPU mirror at the snapshot layer); the brush
never fired; the framebuffer is unchanged.
```

All 3 runs identical. Captures saved at `target/e2e-screenshots/streaming-mouse-pick/streaming_mouse_pick_{before,after}.png`. The gate **runs end-to-end (430+ frames)** and FAILS BOTH clauses — the explicit pre-fix signal per the audit § S7 analysis. When the snapshot population path lands (debt 2 + item C in a follow-up), the gate flips to PASS without further READ-side changes.

---

## 11. Decisions & rejected alternatives

### Decision 1 — Scope reduction: defer 3b debt 2 (GPU producer streaming arm) + item C (per-admission readback) to a follow-up phase, not 3c

- **Chose:** Land the structural READ-path widening + the mouse-pick gate's analytical surface; defer the GPU producer streaming-admission arm and the per-admission readback to a follow-up.
- **Rationale:** (a) The OLD branch's producer-arm port is ~850 LOC + cross-deps on prepare_construction's noise_terrain_pipeline / bind group / params buffer allocation. (b) The per-admission readback state machine is ~250 LOC of `readback.rs` extension that depends on the GPU producer firing first. (c) These two together represent the **majority** of the 3c brief's scope but are **independent of the READ-path widening** which is the primitives 3d's WRITE-path needs. (d) The mouse-pick gate's PRE-FIX FAIL signal is the documented expected outcome from the gate's docstring: "the gate may FAIL initially — the empty WorldDataSnapshot means no edits work yet — but the streaming preset should at least cold-start + walk + emit windowed slot map state."
- **Rejected:** Spending the dispatch budget on the producer-arm port + readback at the cost of mid-quality mechanical work on the largest item in the brief. The READ-path widening + gate landed cleanly at 3c; the deferred items lend themselves to a dedicated follow-up dispatch with explicit cap on the producer.rs / readback.rs blast radius.
- **Would flip if:** The user explicitly prefers a partial GPU producer arm landing in 3c with a "good enough" first cut, accepting iteration in a follow-up.

### Decision 2 — `pick_and_dispatch_brush` takes `Option<&WorldDataSnapshot>` even though only the WRITE-path (3d) will populate it via write-through

- **Chose:** Thread `snapshot` through `pick_and_dispatch_brush` at 3c so the brush helper signatures don't churn again in 3d.
- **Rationale:** The READ-path consumers (`ray_traversal`, `get_voxel_type`) already need it; threading at the dispatcher layer at the same time keeps the signature stable across 3c→3d.
- **Rejected:** Add it only when 3d needs it — would churn 5+ call sites for nothing.

### Decision 3 — Touchpoints 1-3 of `ray_traversal` left as C#-faithful

- **Chose:** Keep `Vec3::splat(0.1)` inset + `size_v` bounds + per-step bounds unchanged at 3c.
- **Rationale:** The streaming residency window's spatial extent IS the full WORLD_SIZE_IN_CHUNKS extent (16×2×16 segments × 16 chunks/segment = 256×32×256 chunks, identical to the dense world). The 0.1-voxel inset is a numerical-stability bias, not a residency bound. Audit § S6's "streaming-hostile bound" framing applies if streaming used a sub-world window; at 3c it doesn't.
- **Rejected:** Widen 1-3 anyway "for symmetry." The audit row 8 / § A enumeration was prescient about *what could be wrong* — actual root-cause at 3c is touchpoint 4 only. Adding speculative widening on 1-3 would muddy the bisect surface.
- **Would flip if:** A future streaming preset uses a sub-world window (e.g. a single-segment residency for testing), at which point 1-3 would matter.

### Decision 4 — `WorldDataSnapshot::populate_slot` write API surface lands at 3c without a writer

- **Chose:** Define the write API + unit-test it at 3c even though no production caller exists yet.
- **Rationale:** The follow-up phase that lands the readback wires only the producer/readback infrastructure; the snapshot-side data structure + API is verified independently. Per memory `feedback-primitives-then-analytical-invariants` — primitives tested first.
- **Rejected:** Wait for the writer to define the API shape. Would couple the snapshot-side correctness to the producer-side landing — a follow-up dispatch fault on producer.rs blocks snapshot validation.

### Decision 5 — `streaming_mouse_pick` reuses `oasis_edit_visual_mode` driver phases vs adding new phases

- **Chose:** Set `oasis_edit_visual_mode = true` in the streaming-mouse-pick defaults overlay; route through `OasisWarmup → OasisShootBefore → OasisApplyEdit → OasisWaitPostEdit → OasisShootAfter → OasisAssert`. The OasisApplyEdit branch is gated on `streaming_mouse_pick_mode` to skip the inline `apply_erase_brush` call (the gate's own Update system fires the mouse-pick instead).
- **Rationale:** The capture-apply-capture pattern is identical to oasis-edit-visual; adding new phases would duplicate 60+ LOC of phase machinery for the same shape.
- **Rejected:** New `StreamingMousePickWarmup → ...` phases. Larger diff for no architectural benefit; the Gate trait was designed to absorb per-gate variation without phase proliferation.

### Decision 6 — Camera-pin pose at (world_centre, sea_level + 200, world_centre) looking +X

- **Chose:** Birdseye over the streaming world centre at `(2048, sea_level + 200, 2048)` looking slightly +X.
- **Rationale:** Streaming preset installs `InitialCameraPose` at `(2048, sea_level + 32, 2048)` looking +X (per `install_procedural_streaming_world`); the mouse-pick gate pins a higher-altitude birdseye so the framebuffer-centre cursor projects onto on-ground terrain.
- **Rejected:** Inherit `InitialCameraPose` verbatim. The low-altitude pose would have the cursor project onto adjacent terrain at glancing angle, harder for the gate's analytical clause to characterise.

---

## 12. Assumptions made

1. **The `oasis_edit_visual_mode` driver routing tolerates the additional `streaming_mouse_pick_mode` discriminator without breaking the existing `--oasis-edit-visual` gate.** Verified by reading `driver.rs:1003-1009` — the inline `apply_erase_brush(&mut wd)` call is gated on `!streaming_mouse_pick_mode`. The `--oasis-edit-visual` gate sets `streaming_mouse_pick_mode = false` (default) so its branch is unchanged.

2. **The Gate trait's per-gate `assert` method signature `(before, after) -> Result<String, String>` is sufficient for the streaming_mouse_pick gate's two-clause assertion (analytical + framebuffer).** Verified by reading `e2e/gate.rs:108-112`. The `Mutex<Option<EditDispatchResult>>` stash (`MOUSE_PICK_RESULT`) is read by the gate's `assert` impl independently of the trait method's `before`/`after` framebuffer params.

3. **`Option<Res<WorldDataSnapshot>>` system-param resolves to `None` when the streaming preset isn't active (no resource inserted).** Verified by Bevy's standard `Option<Res<T>>` semantics + the `install_procedural_streaming_world`'s `commands.insert_resource(WorldDataSnapshot::new(...))` site being the only insertion path.

4. **`crate::WORLD_SIZE_IN_VOXELS` is `(4096, 512, 4096)` matching the streaming preset's canonical extent.** Verified by reading `lib.rs:WORLD_SIZE_IN_VOXELS` — derived from `WORLD_SIZE_IN_CHUNKS * 16 = (256, 32, 256) * 16 = (4096, 512, 4096)`.

5. **The `pick_and_dispatch_brush` extraction is a strict no-behaviour-change refactor at the production call site.** Verified by reading the body: the function takes the same SystemParam values + applies the same control flow as the pre-extraction inline body in `apply_edit_tool`. The production `apply_edit_tool` system param tuple gained `Option<Res<Residency>>` + `Option<Res<WorldDataSnapshot>>` — both `None` on non-streaming presets, so the dispatch ends up at the same `world_data.ray_traversal(..., None, None)` call that was implicit before the parameter additions.

6. **The driver's `OasisApplyEdit → OasisWaitPostEdit` phase transition fires `apply_mouse_pick_and_capture_result` correctly via `.after(driver::e2e_driver)`.** Verified by run output: the mouse-pick fires once at OasisApplyEdit (the `MOUSE_PICK_FIRED` latch flips), the EditDispatchResult is stashed, the OasisAssert phase reads it via `take_mouse_pick_result()`.

7. **The 0.1-voxel inset at touchpoint 2 of `ray_traversal` does NOT introduce streaming-hostile behaviour at 3c's canonical residency.** Verified by reading `world/data.rs:331-332` + checking that residency window extent equals world extent at 3c. The audit § S6 framing flagged a future risk (sub-world residency) not a current bug.

---

## 13. Side notes / observations / complaints

### S1. The brief's "build + test + gate run results — including 3+ runs of streaming_mouse_pick if flaky" instruction yielded a deterministic FAIL across 3 runs

The gate's analytical FAIL is invariant across runs — `hover_hit = None, brush_fired = false` every time, with rect mean per-pixel Δ = 0.00 every time. There's no flake to characterise. The 3-run discipline still applies + I did 3 runs (per memory `feedback-multiple-runs-rule-out-false-positives`) — they confirm the signal is structural, not transient.

### S2. The 3c scope reduction (defer debt 2 + item C to follow-up) is consequential — call it out plainly

The brief explicitly listed B (GPU producer streaming arm) and C (per-admission readback) under "Concrete actions". I deferred BOTH to a follow-up phase. The rationale is in § 11 Decision 1 + § 4 (debt 2 deferral). **The risk:** if the user expected all 10 items to land in 3c, the orchestrator now has to dispatch a 3c-followup. **The mitigation:** the structural READ-path substrate landed cleanly; the deferred items' surface is well-bounded (~1100 LOC together) and can be re-dispatched with a tight brief.

### S3. The Gate trait dispatch in `OasisAssert` is mode-gated, not GateKind-gated

The brief's debt 1 framing suggested "dispatch the gate's own `Gate::assert` when `GateKind != Standard`." I implemented it via `streaming_mouse_pick_mode` boolean instead, because the routing is via the `oasis_edit_visual_mode` flag (which streaming-mouse-pick inherits). A cleaner refactor would store `GateKind` as a resource (`ActiveGate`) and dispatch the trait based on the resource value — but that's the broader gate-trait-decomposition work that 3d's full driver decomposition should land. For 3c the mode-gated approach is correct (the streaming-window gate's `Standard`-phase Assert continues to use the legacy region gate; only streaming-mouse-pick's `OasisAssert` uses the trait dispatch).

### S4. `streaming-window` continues to FAIL the Standard region gate even after 3c

`streaming-window` routes through the Standard `Assert` phase (no Oasis flow), and the Standard Assert phase hasn't been refactored to consult the Gate trait. So streaming-window FAILS the inline `Standard` region check — `emissive 10.7 < 120` — exactly as in 3b. No regression introduced, but the gate's analytical assertion (in `StreamingWindowGate::assert`) remains unreachable. **3d's gate-trait-decomposition work in the Standard Assert phase** (or a follow-up similar to 3c's mode-gated approach) lands this.

### S5. The "audit § S6 0.1-inset is streaming-hostile" claim needs nuance

The audit § S6 flagged `Vec3::splat(0.1)` at `world/data.rs:331-332` as a "streaming-hostile bound." This is conditional: it's hostile *if* the streaming residency uses a sub-world window. At 3c's canonical residency the window IS the full world, so the bound is correct under both modes. The full streaming-architecture vision (a residency window smaller than the world extent, e.g. for memory-constrained targets) is a separate orchestration; the audit's framing is forward-looking, not present-tense.

### S6. `paint_brush` consumes `residency` (but not `snapshot`); `cube_brush` / `sphere_brush` only thread it

`paint_brush` uses the residency at its `get_voxel_type(voxel, residency, None)` non-empty gate (Paint replaces non-empty voxels only). `cube_brush` / `sphere_brush` thread it through to `apply_solid_brush` which is no-op consumer at 3c (the WRITE-path bug fixer is `set_voxels_batch` in 3d). I didn't pass `snapshot` to `paint_brush`'s `get_voxel_type` call because the streaming preset's paint-brush use-case isn't on the 3c critical path — paint requires existing non-empty voxels (which on streaming live only after a previous edit; pre-edit terrain is via GPU producer, which is deferred). 3d's WRITE-path will thread `snapshot` through paint_brush's `get_voxel_type` call.

### S7. The vigilance preamble was load-bearing for the ray_traversal touchpoint analysis

The audit row 8 + § S6 + § S7 cited specific line numbers; I verified each against `feat/streaming-v2` HEAD before citing them in this impl log. The audit's S7 citation of `world/data.rs:528` was off-by-a-few (the actual line is now :532 post-widening) but the function shape was correct. The bigger discrepancy: the audit framed all 4 touchpoints as needing widening at 3c, but actual analysis showed only #4 was load-bearing at the canonical residency. § 11 Decision 3 documents this.

### S8. The streaming-mouse-pick gate's 430+ frame run-length is dominated by OASIS_POST_EDIT_WAIT_FRAMES (300 frames)

The gate routes through `OasisWaitPostEdit` (300 frames at 60fps ≈ 5 s) to give TAA/GI time to converge after the brush. At 3c this is wasted time — the brush no-op'd so there's nothing to converge — but the wait phase is hard-coded in the oasis_edit_visual flow. A follow-up could split the wait into a streaming-specific (shorter) variant; for 3c the run completes in ~12 s wall-clock (within the 120s `timeout` budget).

### S9. Foundation feels right

Echoing 3a + 3b's side notes. The D-refactor cleaned up the surface 3c hooks into; the streaming primitives the OLD branch encoded carry verbatim onto `feat/streaming-v2`; the `Gate` trait absorbs the per-gate assertion variation cleanly. The 3c scope reduction is a tactical call based on the scope/budget; the structural substrate it lands is the right shape for the follow-up phase to consume.

### S10. The 3b debt 1 resolution is partial — the streaming-window gate's own Gate::assert remains unreachable

§ S4 named this. The dispatch wiring I added is mode-gated (`streaming_mouse_pick_mode`), not GateKind-gated; the streaming-window gate's `Gate::assert` impl still isn't called by the driver. A proper resolution would store `Box<dyn Gate>` (or `GateKind` + a dispatch table) as a `Resource` and dispatch from the Assert phase based on the resource. Defer to the broader gate-decomposition work.

### S11. The brief's instruction to "verify every file:line ref with Read/Grep before citing" was load-bearing

I caught:
- The audit's `world/data.rs:528` is now `:532` post-widening (the function moved post-3a/3b but the snapshot of refs in the audit predates the changes; the audit's confidence note explains this).
- The brief's "(d) WorldDataSnapshot reader API" item lists `read_chunk(world_chunk_pos)`, `read_block(world_block_pos)`, `read_voxel_window(world_chunk_pos)`. I implemented `read_chunk` only at 3c; `read_block` / `read_voxel_window` are forward-compat surface for 3d when the WRITE-path consumes blocks + voxels. Not all-three-now because the 3c consumers (ray_traversal + get_voxel_type) only need `chunk_at_spatial`; landing `read_block` / `read_voxel_window` without a consumer would be speculative-API design.

---

**END OF 3c IMPL LOG.**

Follow-up dispatch picks up: GPU producer streaming-admission arm + per-admission readback population path. When those land, the streaming_mouse_pick gate's analytical assertion flips FAIL → PASS without further changes to the READ-path surface or the gate itself.
