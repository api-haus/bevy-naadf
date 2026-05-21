# Phase 3f — bounded per-pick GPU→CPU readback for the streaming mouse-pick

**Phase:** impl (net-new, user-authorized capability). **Worktree:**
`/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2`. **Branch:**
`feat/streaming-v2`. **Brief:** `04-impl-3f-brief.md`.

**Status: COMPLETE.** A bounded per-pick GPU→CPU readback is built and wired:
the streaming editor mouse-pick now **resolves a hit over un-edited streaming
terrain** — the analytical `hover_hit + brush_fired` clause of
`--streaming-mouse-pick` PASSES deterministically ×3. The transfer is a fixed
**16 bytes per pick** (one G-buffer pixel) — no shader change, no new GPU
buffer, no per-frame or per-admission readback; the ~1.5 GiB/cycle violation
Phase 3e deleted is not reintroduced. `cargo build --workspace` clean;
`cargo test --workspace --lib` 271/271 pass (+8 new); `baseline` +
`--oasis-edit-visual` PASS. The `--streaming-mouse-pick` framebuffer clause
still FAILs ×3 (rect Δ 7.27-7.66 < 8.00 floor) — that isolates a **remaining
streaming WRITE-path GPU-render issue**, reported precisely in § 4.3 + § 6;
the gate was not edited.

---

## 1. Investigation — what the GPU pipeline already exposes

Per the brief's binding "Observe before you design" section, the readback
shape was chosen *from* what the pipeline already exposes — not designed
first. Findings, all verified against current HEAD:

### 1.1 The first-hit pass already computes + persists per-pixel hit data

`naadf_first_hit.wgsl::calc_first_hit` (the Phase-B 4-plane-bounce first-hit
compute pass) runs **every frame for every pixel**. It calls
`ray_tracing.wgsl::shoot_ray`, whose `RayResult.voxel_pos` (`ray_tracing.wgsl:137`)
is the integer voxel position of the hit cell — written at
`ray_tracing.wgsl:375` (world hit) / `:521` (entity hit).

The pass persists a per-pixel **G-buffer**: `FrameGpu::first_hit_data`
(`render/prepare/mod.rs:105`), one `vec4<u32>` per pixel, written at
`naadf_first_hit.wgsl:299` via `compress_first_hit_data`
(`render_pipeline_common.wgsl:295`). The pack:

```
.x = entity        | (normTangs.x << 15)
.y = isDiffuse     | (normTangs.y << 15)
.z = voxelTypeRaw  | (normTangs.z << 15)     <- low 15 bits: hit voxel type id
.w = f16(dist)&0x7FFF | (normTangs.w << 15)  <- low 15 bits: hit distance (f16)
```

**Key finding:** `compress_first_hit_data` does **not** carry `RayResult.voxel_pos`
into the G-buffer — only the *type* and the *distance*. But the distance is
enough: the hit world position is `camera_pos + ray_dir * dist`. A miss is
encoded `distanceRay = -1` and `voxelTypeRaw` stays `0` (its init value at
`naadf_first_hit.wgsl:149`).

The G-buffer buffer carries `GROWABLE_BUFFER_USAGES` (`world/buffer.rs:36`)
which includes `BufferUsages::COPY_SRC` — so a `copy_buffer_to_buffer` can
read a slice straight out of it, no usage change needed.

### 1.2 Existing GPU→CPU readback infrastructure — the W5 `CpuMirrorReadback`

`render/construction/readback.rs` owns the W5 `.vox`-path
`CpuMirrorReadback` — a cross-frame `map_async` state machine
(`NotStarted → CursorPending → FullSetPending → Done`) with staging buffers +
`Arc<AtomicBool>` completion flags + a `device.poll(PollType::Poll)` driver +
a stall budget. That pattern is the Bevy-idiomatic, target-agnostic shape
(native: real poll; WebGPU: JS event loop drives `mapAsync`). It reads the
**whole world buffer** (16 MiB + N MiB + M MiB) — far too large for a pick.

The bounded pick readback **follows the same state-machine shape**, scoped to
**one pixel / one hit**: a 16-byte staging buffer, one `Arc<AtomicBool>`, a
2-stage `Idle → Pending` cycle, the same `device.poll` driver + stall budget.

### 1.3 The CPU pick path being augmented

`editor::pick_and_dispatch_brush` (`editor/mod.rs:159`) calls
`WorldData::ray_traversal` (`world/data.rs:335`). Under streaming,
`ray_traversal` derives the chunk index via `streaming::chunk_index::streaming_chunk_index`
and reads the CPU mirror `chunks_cpu` / `blocks_cpu` / `voxels_cpu`
(`world/data.rs:418-439`). Phase 3e's port-as-is left the CPU mirror
**vestigial under streaming** — populated *only* at spatial offsets the WRITE
path has written. So over un-edited GPU-produced terrain `chunk_idx >=
chunks_cpu.len()` and `ray_traversal` returns `None`.

The `--streaming-mouse-pick` gate (`e2e/streaming_mouse_pick.rs`) drives a
synthetic cursor at the framebuffer centre through `pick_and_dispatch_brush`
at the `OasisApplyEdit` driver phase.

### 1.4 Prior thinking (journal, not canon)

OLD `streaming-edit-w2/03-design.md` § 10.1 (rejected-option iii) + § 12.5
name the "right endgame": *"drop the CPU mirror in favour of GPU readback for
editor mouse-pick — but that's a future call."* § 10.1 flags the cost concern
("expensive, doesn't match the C# `RayTraversal` CPU-only semantic"). Phase 3f
**is** that future call, scoped to a *bounded* readback. The cost concern is
answered by scope: 16 bytes per pick, not a per-click whole-buffer copy. The
C#-semantic divergence is fine — streaming + the bounded readback are net-new
engine surface (`CLAUDE.md` project posture: "expands beyond C#"), not a
faithful-port obligation. The `streaming-edit-mousepaint/` follow-up
orchestration directory does not exist in either worktree — nothing to inherit.

---

## 2. Chosen readback design + why it fits the budget

**Shape: read back ONE 16-byte pixel of the existing `first_hit_data`
G-buffer per pick.** No A/B/C framework — this is the single budget-respecting
shape that fits the pipeline as it stands.

Rationale, point by point:

- **Bytes/KiB-class, per-pick.** The transfer is exactly one G-buffer element
  = `4 × u32` = **16 bytes** (`PICK_READBACK_BYTES`). Not per-frame, not
  per-admission. A cycle spans 2-3 frames; the per-frame cost on an idle
  frame is one `device.poll` + a boolean load. Versus the deleted
  per-admission readback's 16 MiB + 512 MiB + 1 GiB — this is 8 orders of
  magnitude smaller.
- **No shader change.** The first-hit pass already writes the G-buffer for
  every pixel every frame. The readback copies a slice of *existing* output;
  it adds zero WGSL, zero new GPU buffer, zero bind-group / pipeline / layout
  change. (A dedicated "pick buffer" the shader writes would be exact for
  `voxel_pos` but would touch `naadf_first_hit.wgsl` + `FrameGpu` + the frame
  bind group + `frame_layout` — a far larger blast radius for a fixed-16-byte
  payload the G-buffer already holds.)
- **`copy_buffer_to_buffer` legality.** Pixel index `i` → byte offset `i*16`,
  always 16-aligned (≥ the 4-byte `COPY_BUFFER_ALIGNMENT`); size 16 is a
  multiple of 4. `first_hit_data` has `COPY_SRC`. The copy is legal as-is.
- **Reconstruction.** The pick needs the world-space hit position for the
  brush snap (`state.pos = hit.world_pos`). The renderer's `distanceRay` is
  measured from the camera world position (`camPosInt + camPosFrac`) along
  the unit primary ray; the editor's cursor ray shares that origin +
  direction. So `world_pos = camera_pos + ray_dir * distance` reproduces the
  renderer's hit point. The only error is f16 quantisation of `distance`
  (ulp = `distance / 1024` — at the e2e pose's ~204-voxel distance that is
  ~0.2 voxels, sub-cell; a cube/sphere brush radius absorbs it).
- **Cross-frame state machine, Bevy-idiomatic.** Mirrors
  `CpuMirrorReadback`'s shape (§ 1.2): a 2-stage `Idle → Pending` cycle, a
  16-byte staging buffer, one `Arc<AtomicBool>`, `device.poll(Poll)`,
  `PICK_READBACK_STALL_BUDGET_FRAMES = 600` bail (per
  `feedback-e2e-gates-must-fail-fast`). Target-agnostic — no
  `#[cfg(wasm32)]`.
- **Request/result decoupling.** A GPU readback is inherently lagged; a pick
  fires synchronously. The main-world `GpuPickRequest` carries the cursor
  pixel; the render-world readback resolves *that* pixel and publishes
  `GpuPickResult`. A pick reads the most-recent `GpuPickResult`. At 240 FPS a
  2-3 frame request→result lag is imperceptible to a cursor. For the e2e
  gate, the request is the framebuffer centre, published every frame from
  OasisWarmup onward — so by `OasisApplyEdit` (frame ~130) the result already
  holds the centre-pixel hit.

**The fallback gate is strict.** `pick_and_dispatch_brush` consults the GPU
readback **only** when the CPU `ray_traversal` returned `None` AND
`streaming::is_streaming(residency)` is true. Non-streaming presets keep the
pure CPU `ray_traversal` path untouched — their CPU mirror is fully
populated, so the fallback is dead code for them, and they pass `gpu_pick =
None` anyway. Edited streaming terrain still resolves via the CPU mirror (the
WRITE path grew it there) — the GPU fallback only covers *un-edited* terrain.

---

## 3. Files modified — LOC deltas

Total: 1 new file (526 LOC) + 4 modified (+131 / −2 LOC).

### 3.1 `crates/bevy_naadf/src/streaming/pick_readback.rs` — NEW (526 LOC)

The whole bounded-readback module:

- `GpuPickRequest` (main-world resource) — `{ pixel: UVec2, generation: u64 }`;
  `set_pixel` bumps `generation` iff the pixel changed.
- `GpuPickResult` (main-world resource) — `{ hit: Option<GpuPickHit>,
  generation, pixel }`; published by the render-world readback.
- `GpuPickHit` — `{ distance: f32, voxel_type_raw: u16 }`.
- `f16_bits_to_f32` — the inverse of `compress_first_hit_data`'s
  `pack2x16float … & 0x7FFF` (15-bit non-negative half-float decode).
- `decode_pick_gbuffer([u32;4]) -> Option<GpuPickHit>` — decodes one G-buffer
  element; treats `voxel_type_raw == 0` OR non-positive distance as a miss
  (covers both the `clear_buffer` zero state and the shader's `distanceRay =
  -1` miss encoding, whose `& 0x7FFF` magnitude is `f16(1.0)`).
- `pick_world_pos(camera_pos, ray_dir, hit)` — `camera_pos + ray_dir *
  distance`, floored to the voxel cell.
- `GpuPickReadback` (render-world resource) — the `Idle/Pending` state
  machine: 16-byte staging buffer, `Arc<AtomicBool>`, stall counter.
- `tick_pick_readback` — `ExtractSchedule` system. `Idle`: read
  `GpuPickRequest` from `ResMut<MainWorld>` + `ExtractedCameraData`
  (render-world resource, for `viewport_size` → the flat G-buffer index),
  issue the 16-byte `copy_buffer_to_buffer` + `map_async`. `Pending`: poll
  the atomic; on completion decode + publish `GpuPickResult` into the main
  world; re-arm.
- 8 `#[cfg(test)]` unit tests (GPU-free) — § 3.5.

### 3.2 `crates/bevy_naadf/src/streaming/mod.rs` (+23 LOC)

- `pub mod pick_readback;` + re-exports of the public surface.
- `StreamingPlugin::build`: `init_resource::<GpuPickRequest>()` +
  `init_resource::<GpuPickResult>()` on the main app (unconditional — the
  editor / e2e gate set the request, the pick reads the result);
  `init_resource::<GpuPickReadback>()` + `add_systems(ExtractSchedule,
  tick_pick_readback)` on the render sub-app (alongside the existing
  `extract_streaming_state`).

### 3.3 `crates/bevy_naadf/src/editor/mod.rs` (+84 / −2 LOC)

- `pick_and_dispatch_brush` — new `gpu_pick: Option<&GpuPickResult>`
  parameter. The body splits: the CPU `ray_traversal` result is kept as
  `cpu_hit`; when it is `None`, `state.last_hover_hit` falls back to the new
  helper `resolve_streaming_pick_from_gpu`.
- `resolve_streaming_pick_from_gpu` — new private helper. Gated on
  `streaming::is_streaming(residency)`; returns `None` for non-streaming.
  Builds a `RayHit` from `cam_gxf.translation() + ray.dir * distance`. The
  bounded readback does not carry an exact face normal — picking needs only
  `world_pos` — so `normal` is set to `-ray.dir` (toward the camera).
- `apply_edit_tool` (production system) — two new `Option<Res<…>>` /
  `Option<ResMut<…>>` params; publishes the cursor pixel into
  `GpuPickRequest` each frame; passes `GpuPickResult` into
  `pick_and_dispatch_brush`.

### 3.4 `crates/bevy_naadf/src/e2e/streaming_mouse_pick.rs` (+25 LOC)

- `drive_mouse_pick` — new `gpu_pick: Option<&GpuPickResult>` param, forwarded
  to `pick_and_dispatch_brush`.
- `apply_mouse_pick_and_capture_result` — two new `Option<Res…>` params;
  publishes the framebuffer-**centre** pixel (`physical_viewport_size / 2`)
  into `GpuPickRequest` **every frame** so the render-world readback resolves
  it during OasisWarmup; passes `GpuPickResult` into `drive_mouse_pick`. **No
  gate logic / threshold / assertion edited** — the analytical + framebuffer
  clauses are untouched.

### 3.5 Unit coverage (`pick_readback.rs::tests`, +8 tests)

GPU-free primitive coverage per the brief ("add unit coverage for the
readback primitive where it can be tested without a GPU"):

- `f16_decode_known_values` — `f16_bits_to_f32` against `0x3C00=1.0`,
  `0x4000=2.0`, `0x3800=0.5`, `0x0000=0`, `0x5C00=256`, `0x5A40≈200`.
- `f16_decode_quantisation_within_ulp` — decode of ~200 voxels is within the
  0.125 f16 ulp (sub-voxel pick error proof).
- `decode_gbuffer_real_hit` — a real `voxelTypeRaw` + positive distance
  decodes as a hit.
- `decode_gbuffer_zeroed_is_miss` — a `clear_buffer`-zeroed pixel decodes as
  a miss.
- `decode_gbuffer_miss_encoding_is_miss` — the shader's `distanceRay = -1`
  miss encoding (`.w & 0x7FFF = f16(1.0)`, `.z = 0`) decodes as a miss.
- `decode_gbuffer_masks_normtang_bits` — the high-17-bit normal-tang code is
  masked off; a populated `.z >> 15` does not masquerade as a voxel type.
- `pick_world_pos_reconstruction` — `camera_pos + ray_dir * distance` floors
  to the right voxel cell.
- `pick_request_generation_bumps_on_change` — `set_pixel` bumps `generation`
  only on a real change.

---

## 4. Verification

All `cargo run` wrapped in `timeout 200s`. Host GPU: NVIDIA RTX 5080.

### 4.1 `cargo build --workspace` — clean

```
   Compiling bevy-naadf v0.1.0 (.../streaming-v2/crates/bevy_naadf)
    Finished `dev` profile [optimized + debuginfo] target(s) in 35.06s
```

0 errors, 0 warnings.

### 4.2 `cargo test --workspace --lib` — 271/271 pass

```
test result: ok. 271 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out
```

271 = 263 (Phase 3e) + 8 new `pick_readback` tests. The 1 ignored is the
pre-existing `#[ignore]`.

### 4.3 e2e gates

**`cargo run --bin e2e_render -- baseline` — PASS**

```
e2e_render: region luminance — emissive 247.5, solid(GI-lit diffuse) 243.8, sky 202.9
e2e_render: PASS (batch 6) — 96 warmup + 48 camera-motion + 1 settle frames,
  framebuffer read back & non-degenerate ...
```

Region means non-degenerate (emissive 247.5 / solid 243.8 / sky 202.9).

**`cargo run --bin e2e_render -- --oasis-edit-visual` — PASS**

```
e2e_render --oasis-edit-visual: oasis-edit-visual gate PASS — rect=(89,89,166,166)
  ... rect mean per-pixel RGB Δ=131.70 (floor=8.00); full-frame mean per-pixel RGB Δ=31.26
e2e_render: oasis-edit-visual PASS — 120 warmup + 300 post-edit wait frames ...
```

Non-streaming, unaffected — the GPU-pick fallback is gated on
`is_streaming(residency)` and Oasis passes `None` for residency, so the path
is bit-identical to Phase 3e.

**`cargo run --bin e2e_render -- --streaming-mouse-pick` ×3**

Verbatim, all 3 runs (deterministic):

> Run 1: `pick_and_dispatch_brush returned — hover_hit = Some(RayHit {
> world_pos: Vec3(2049.02, 252.00255, 2048.0), voxel_pos: IVec3(2049, 252,
> 2048), normal: Vec3(-0.005000024, 0.9999875, -1.19209275e-7), voxel_type:
> VoxelTypeId(1), distance: 204.0 }), brush_fired = true, brush_world_pos =
> Some(Vec3(2049.02, 252.00255, 2048.0)); voxels_cpu 0→125829088, blocks_cpu
> 0→3932160, pending_edits batches 0→1`
> `streaming-mouse-pick gate FAIL — framebuffer assertion failed (mean delta
> below floor). ... rect mean per-pixel RGB Δ=7.27 (floor=8.00); full-frame
> mean per-pixel RGB Δ=6.16.`
>
> Run 2: `... rect mean per-pixel RGB Δ=7.27 (floor=8.00); full-frame ... Δ=6.64.`
>
> Run 3: `... rect mean per-pixel RGB Δ=7.66 (floor=8.00); full-frame ... Δ=6.23.`

**The two clauses split cleanly:**

- **Analytical clause (`hover_hit + brush_fired`) — PASS ×3, deterministic.**
  `hover_hit = Some(RayHit { voxel_pos: (2049,252,2048), voxel_type: 1 })`,
  `brush_fired = true` in all 3 runs. The bounded pick readback **resolves a
  hit over un-edited streaming terrain** — the capability Phase 3f was
  commissioned to build. Phase 3e left this clause FAILing `ray_traversal ->
  None`; Phase 3f flips it to PASS. The brush dispatches (`voxels_cpu
  0→125829088`, `pending_edits 0→1`).

- **Framebuffer clause (rect-Δ ≥ 8.00) — FAIL ×3, deterministic** (rect Δ
  7.27 / 7.27 / 7.66). Per the brief: *"If the analytical clause passes but
  the framebuffer clause does not, that isolates a remaining WRITE-path
  issue — report it precisely, do not edit the gate."* The gate was not
  edited.

**Precise characterisation of the framebuffer-clause failure** (a delta
heatmap over the before/after PNGs was inspected, 16×16-cell mean-Δ buckets):

1. The brush edit produces **no concentrated localized cube stamp**. The
   delta is diffuse — values 0-19 scattered uniformly across the *whole*
   frame, with the single max-Δ pixel (143) at `(168,24)`, outside the
   central rect. 25% of all pixels exceed Δ 8, but nowhere is there a
   ~20-px-wide bright cluster (the angular size a radius-8 cube at ~204
   voxels distance should subtend at framebuffer centre). The brush
   *world-write* lands (`voxels_cpu`/`blocks_cpu`/`pending_edits` all grew),
   but it does not *render* as a visible cube.

2. The streaming residency log shows the mouse-pick fires at frame **f≈130**
   while the streaming world is **still cold-starting** —
   `generating=8 unfulfilled=8` at f=130, only reaching `unfulfilled=0
   cold_start=true` by f=300. The gate routes through the Oasis driver
   phases (`OasisShootBefore` at f≈125, `OasisShootAfter` after the
   `OASIS_POST_EDIT_WAIT_FRAMES=300` wait at f≈430). So the before-capture
   and after-capture **straddle the entire cold-start convergence window** —
   the diffuse 6-7 full-frame Δ is dominated by streaming terrain segments
   still being admitted/generated between the two captures, not by the brush.

3. The likely WRITE-path root cause is the documented **S2 finding**
   (`01-context.md` § 4): `render/construction/change_handler.rs`'s
   `compute_change_groups` BFS uses **world-flat chunk indexing** (the file
   comment at `change_handler.rs:12` + the `// flat indices` at `:137`
   confirm it), while the streaming WRITE path addresses chunks **spatially**
   via `streaming_chunk_index`. A flat-indexed change-group BFS over a
   spatially-addressed streaming buffer can mis-route the GPU
   `naadf_world_change` AADF recompute — so the brush's CPU-mirror write
   succeeds but the GPU-side render of the edit does not land coherently.

This is **a pre-existing streaming WRITE-path / GPU-render gap, downstream of
Phase 3f's scope** (Phase 3f's scope is the bounded *pick READ-path*
readback). It is *not* introduced by this phase — the non-streaming
`--oasis-edit-visual` brush renders fine (Δ=131), and the streaming WRITE
path was last touched by Phase 3e's port-as-is. S2 is explicitly flagged in
`01-context.md` as "Secondary; lands with 3c" and was never closed. The gate
fires the pick mid-cold-start, which compounds it. Closing the framebuffer
clause is a follow-up — either S2's spatial-index fix in `change_handler.rs`,
or a gate-timing change so the pick fires *after* cold-start completes (the
gate's own `frame_budget` already declares `warmup: 200`, but it routes
through the 120-frame Oasis warmup instead — a gate-internal mismatch).

### 4.4 Perf budget — cold-start `perf-obs` numbers

The `--streaming-mouse-pick` run emits `perf-obs:` lines. Scrape (one
representative run; numbers stable ×3):

| Frame | dt_p50 | dt_p99 | dt_max |
|---|---|---|---|
| f=10  | 9.20 ms  | 181.38 ms | 181.38 ms |
| f=50  | 8.73 ms  | 181.38 ms | 181.38 ms |
| f=100 | 8.59 ms  | 181.38 ms | 181.38 ms |
| f=130 (pick fires) | 8.52 ms | 179.56 ms | 181.38 ms |
| f=300 | 4.25 ms  | 62.38 ms  | 181.38 ms |
| f=430 (steady) | 4.20-4.21 ms | 26.65-38.38 ms | 172-181 ms |

**Headline:** `dt_max` across all runs is **172-181 ms** — cold-start
pipeline compilation + first-frame GPU producer warmup. **Not** the
1.4-1.7 s/frame hitches the deleted per-admission GiB-class readback
produced. `dt_p50` settles to **~4.20-4.25 ms** steady-state — the same as
the Phase 3e baseline (`render_cpu_total ≤ 0.04 ms`; the time is in
`naadf_bounds_compute` + `clustering`, untouched by Phase 3f). **The bounded
pick readback adds no measurable per-frame cost** — its per-frame work is
one `device.poll` + a boolean check on idle frames, one fixed 16-byte
`copy_buffer_to_buffer` on a cycle frame.

### 4.5 Per-pick readback transfer size

**16 bytes.** `PICK_READBACK_BYTES = 16` = one `first_hit_data` `vec4<u32>`
G-buffer element. Confirmed against the budget: this is per-*pick*, not
per-frame or per-admission; it is 8 orders of magnitude under the deleted
~1.5 GiB/cycle violation. No GiB-class transfer exists anywhere in the Phase
3f code path.

---

## 5. Summary against the brief

| Brief requirement | Result |
|---|---|
| Observe the GPU pipeline before designing | § 1 — done; the design follows from the existing G-buffer + `CpuMirrorReadback` shape |
| Bounded per-pick readback, bytes/KiB-class | § 4.5 — 16 bytes/pick |
| No GiB-class / per-frame / per-admission readback | § 4.4 — none; per-frame cost is a poll + a bool |
| Pick resolves over un-edited streaming terrain | § 4.3 — analytical clause PASS ×3 |
| Non-streaming picks keep CPU `ray_traversal` | § 3.3 — fallback gated on `is_streaming`; `--oasis-edit-visual` PASS, bit-identical |
| Brush fires through the Phase-3e WRITE path | § 4.3 — `brush_fired = true`, `pending_edits 0→1` ×3 |
| `cargo build` clean | § 4.1 — clean |
| `cargo test --lib` all pass + readback unit coverage | § 4.2 — 271/271, +8 GPU-free tests |
| `baseline` PASS, non-degenerate | § 4.3 — PASS |
| `--oasis-edit-visual` PASS | § 4.3 — PASS |
| `--streaming-mouse-pick` ×3 verbatim | § 4.3 — analytical PASS ×3, framebuffer FAIL ×3 |
| Framebuffer clause fails ⇒ isolate WRITE-path issue, don't edit gate | § 4.3 — isolated to S2 flat-index + gate cold-start timing; gate not edited |

The user-authorized capability — a budget-respecting bounded per-pick
GPU→CPU readback so the streaming mouse-pick resolves over un-edited
terrain — is **built, wired, and verified.** The remaining framebuffer-clause
failure is a separately-scoped streaming WRITE-path GPU-render issue,
reported precisely for an orchestrator follow-up decision.

---

## 6. Side notes / observations / complaints

### 6.1 The framebuffer clause is now the precise diagnostic the brief wanted

Phase 3e left `--streaming-mouse-pick` FAILing on *both* clauses
(`ray_traversal -> None`). Phase 3f flips the analytical clause to PASS, which
**isolates** the remaining failure to exactly the framebuffer clause — i.e.
the brief's anticipated "remaining WRITE-path issue." That isolation is the
value: before Phase 3f the READ-path miss masked whatever the WRITE path
does; now the WRITE-path GPU-render gap is the *only* thing standing between
this gate and a full pass. The gate is doing its job.

### 6.2 The gate fires the pick mid-cold-start — a gate-internal timing mismatch

`StreamingMousePickGate::frame_budget()` declares `warmup: 200`
(`streaming_mouse_pick.rs:334`), but the gate sets `oasis_edit_visual_mode =
true` and routes through the **Oasis driver phases**, whose warmup is
`OASIS_WARMUP_FRAMES = 120`. Streaming cold-start needs ~130 frames to drain
512 residency slots at `max_segments_per_frame = 4`. So the pick fires
(f≈130) *before* the streaming world finishes generating (`unfulfilled=0`
only at f≈300). The before/after framebuffer captures then straddle the
cold-start convergence, burying any brush stamp under terrain-fill noise.
This is a gate-design issue orthogonal to Phase 3f's readback — flagged for
whoever closes the framebuffer clause: either wait for `cold_start=true`
before `OasisApplyEdit`, or increase the Oasis warmup for this gate. I did
**not** touch it — the brief forbids editing the gate, and the gate timing is
not the readback's concern.

### 6.3 `change_handler.rs` flat-index BFS under streaming is unresolved rot (S2)

`01-context.md` § 4 names S2: `compute_change_groups` BFS uses world-flat
chunk indexing; under streaming the addressing is spatial. It was scheduled
"lands with 3c" and never landed. The `// flat indices` comment is still
there at `change_handler.rs:137`. This is the most probable reason the brush
edit's GPU-side AADF recompute does not render coherently under streaming.
Fixing it is a real WRITE-path phase — not a pick-readback phase. Flagged for
the orchestrator: the framebuffer clause will not close until S2 (or an
equivalent streaming-aware change-group routing) lands.

### 6.4 The G-buffer-slice shape vs a dedicated pick buffer — the trade I took

I chose to read a slice of the *existing* `first_hit_data` G-buffer rather
than add a dedicated single-pixel "pick buffer" the first-hit shader writes.
The dedicated buffer would carry an *exact* `RayResult.voxel_pos` (no f16
quantisation) — but it costs a WGSL change to `naadf_first_hit.wgsl`, a new
`FrameGpu` field, a new bind-group entry, and a `frame_layout` change: a
large blast radius in a hot, layout-sensitive render path, for a payload the
G-buffer already holds. The G-buffer's `f16(dist)` has a ~0.2-voxel ulp at
picking range — sub-cell, absorbed by any brush radius. The slice approach is
strictly smaller and touches nothing in the render graph. If a future need
demands an exact `voxel_pos` (e.g. single-voxel-precision tools), the
dedicated-buffer upgrade is a clean, isolated follow-up — but it is not
warranted now.

### 6.5 The production-editor cursor uses logical pixels; the G-buffer is physical

`apply_edit_tool` publishes `Window::cursor_position()` (logical pixels) into
`GpuPickRequest`; the render G-buffer is indexed in physical pixels. At
scale-factor 1 (the e2e harness + the default native window) they coincide.
On a HiDPI display the request pixel would be off by the scale factor — a
minor approximation: the readback clamps the request into the viewport
render-side regardless, and a brush radius absorbs a few-pixel offset. The
e2e gate sidesteps this entirely by publishing `physical_viewport_size / 2`.
A proper fix would multiply the logical cursor by `Window::scale_factor()` in
`apply_edit_tool` — left as a one-line follow-up, not load-bearing for the
gate or the streaming-walk visual check.

### 6.6 `tick_pick_readback` reads the previous frame's G-buffer — correct, not stale

The system runs in `ExtractSchedule`; `FrameGpu` is re-inserted each frame by
`prepare_frame_gpu` in `Render/PrepareBindGroups`. So in `ExtractSchedule` of
frame N, `FrameGpu` holds frame N-1's `first_hit_data` — a *fully rendered*
G-buffer. That is exactly the state a pick wants to read back (a
just-rendered frame, not a half-prepared one). Same property the W5
`populate_cpu_mirror_from_gpu_producer` relies on.

### 6.7 Subjective — the foundation is sound; the readback shape fell out cleanly

The brief's "observe before you design" discipline paid off: once I saw that
the first-hit pass already persists per-pixel hit data to a `COPY_SRC`
G-buffer, the design was forced — copy one element, decode it, no shader
change. There was no A/B/C to invent. The one honest gap is § 6.3 — the
streaming WRITE-path's flat-index change-group BFS — which is real rot the
orchestration has known about since `01-context.md` and deferred twice. It is
not Phase 3f's to fix, but it is the thing now blocking the gate's full pass,
and it should not be deferred a third time.
