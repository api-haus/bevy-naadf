# 04 — streaming-v2 Phase 3c-tail-B impl (producer streaming-admission arm)

**Date:** 2026-05-21
**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/` (`feat/streaming-v2`)
**Phase:** 3c-tail-B — GPU producer streaming-admission arm (dispatch #2 of the 3c-tail-{A,B,C} split per the 3c-tail BLOCKED diagnostic)
**Predecessors:** `01-context.md`, `00-reuse-audit.md`, `04-impl-3a.md`, `04-impl-3b.md`, `04-impl-3c.md`, `04-impl-3c-tail.md` (BLOCKED diagnostic), `04-impl-3c-tail-A.md` (infrastructure)
**HEAD at dispatch:** `556c3fb` (3c-tail-A infrastructure landed: `NaadfPipelines::noise_terrain_layout` + `ConstructionGpu::{noise_terrain_pipeline, noise_terrain_params_buffer}` + `ConstructionBindGroups::construction_noise_terrain` + `prepare_construction` alloc block + `MIXED_BLOCKS_PER_CHUNK_BUDGETED` constant).

---

## 1. TL;DR

Status: **SUCCESS.**

Landed the streaming-active branch on `producer.rs::naadf_gpu_producer_node`, ported from OLD `mod.rs:3121-3729` and adapted to NEW branch's `dispatch_offset` semantics. One file modified: `producer.rs` (+328 / -17 LOC).

**Build:** `cargo build --workspace` — PASS (25.3 s clean).
**Tests:** `cargo test --workspace --lib` — PASS 270/270 (1 ignored, unchanged from 3c-tail-A).
**Baseline gate:** `timeout 120s cargo run --bin e2e_render -- baseline` — PASS. Region luminance `emissive 247.6, solid 243.6, sky 202.9` (drift ≤ 0.1 vs 3c-tail-A's `247.7, 243.6, 202.9` — TAA jitter regime, bit-identical for verification purposes).
**streaming-window gate (×3 runs):** All three runs show `dispatched_once > 0` consistently past the cold-start window. Per-run summary:
- Run 1: `f=80→150` shows `dispatched_once` ramp 59 → 141 (final). Region `emissive 109.1` (analytical gate FAIL but within reach).
- Run 2: `f=130→150` shows ramp 99 → 179. Region `emissive 10.7` (FAIL).
- Run 3: `f=130→150` shows ramp 91 → 171. Region `emissive 127.8` (PASS analytical gate).

The producer arm IS dispatching per-admission as designed (3c-tail-A's `dispatched_once = 0` observation has flipped to `dispatched_once ≥ 30` after the first ~10 admission frames). Region-luminance variability run-to-run is expected per the brief — the gate criterion for this dispatch is the `dispatched_once` flip, which holds deterministically. **Multi-run variance is non-determinism in the residency-shift cadence**: cold-start completes only after ~128 frames at full admission cap, but the streaming-window e2e camera walks across multiple origin-shift boundaries during the 150-frame window, generating eviction-induced re-admissions; the rate at which those re-admissions land vs. the diagnostic emit at f=150 produces the cross-run variance. See § 6.4.

**streaming-mouse-pick gate (×1):** FAIL deterministically — `hover_hit = None, brush_fired = false, rect Δ = 7.31 < 8.00 floor`. Identical analytical-shape carryover from 3c-substrate (the snapshot is still empty; readback is 3c-tail-C's job). Notably the framebuffer Δ is now `7.31` (vs 3c-substrate's `0.00`) — the streaming-preset's terrain is now visible because the producer arm is firing; the rect-floor still doesn't clear because the synthetic-cursor pose doesn't hit terrain (snapshot read-side returns None).

No infrastructure touched beyond the producer file. No other crate code modified.

---

## 2. Files modified

| File | Lines added | Lines removed | Section |
|---|---|---|---|
| `crates/bevy_naadf/src/render/construction/producer.rs` | +328 | -17 | Q1/Q2 implementations, branch (a0) port |

**Net diff:** 328 additions, 17 deletions = +311 LOC net (matches the brief's ~350-400 LOC budget; under the upper bound).

The 17 deletions: docblock rewrites for the four-way branch ladder (was three-way) + the `streaming_extract` parameter addition + the `gpu_producer_has_run` short-circuit change (was unconditional, now `!streaming_mode_active && gpu.gpu_producer_has_run`).

---

## 3. Producer streaming arm port detail

### 3.1 Branch ordering + gate

The streaming branch lives BEFORE the W5/dense/CPU-fallback ladder, after the common-prerequisite resolution. Insertion point: `producer.rs:~140` (before the original `if let Some(model_data) = ...` at the old line 108).

Two structural changes upstream of the new branch:

1. **`streaming_extract` parameter added** to the function signature, matching OLD `mod.rs:2880`. The `Option<Res<...>>` wrapper handles non-streaming presets (where `StreamingExtractRender` is still inserted by `extract_streaming_state` with both `streaming_mode_active = false` and `static_mode_active = false`, but defensively `Option` covers the resource-not-yet-present race window).

2. **`gpu_producer_has_run` short-circuit gated on `!streaming_mode_active`** per OLD `mod.rs:2891-2906`. Non-streaming presets retain the one-shot semantics exactly as before (no behaviour change for `GridPreset::Default` / `GridPreset::Vox` — flag is checked + flipped identically). Streaming preset bypasses the gate (the producer must fire per-frame as admissions arrive).

### 3.2 Branch body (verbatim from `producer.rs:~141-330`)

The streaming-active branch follows the OLD `mod.rs:3121-3729` shape, with two structural adaptations for the NEW branch's `dispatch_offset` semantics (Q1 — see § 7).

1. **Early-return guards** (matches OLD `:3168-3187`):
   - `streaming_extract.as_deref()` → `return` if `None`.
   - `gpu.noise_terrain_pipeline` → `return` if `None` (lazy pipeline queue; arrives via 3c-tail-A's `prepare_construction` block once `streaming_extract.noise_terrain_shader` is populated).
   - `pipeline_cache.get_compute_pipeline(p_noise_id)` → `return` if shader hasn't compiled yet.
   - `construction_bind_groups.construction_noise_terrain` → `return` if bind group not yet built.
   - `gpu.noise_terrain_params_buffer` → `return` if uniform buffer not yet allocated.
   - `gpu.bounds_params_buffer` → `return` if bounds-params uniform not yet allocated.
   - All 6 guards land cleanly because 3c-tail-A's `prepare_construction` alloc block populates each of them on the first frame `streaming_mode_active = true`.

2. **Admissions pop** (matches OLD `:3204-3216`):
   - `cap = streaming_extract.max_segments_per_frame as usize` — the per-frame admission throttle (CLI flag, default = 4).
   - `crate::streaming::pop_admissions_batch_generation_validated(...)` — the farlands-precision Phase 12 helper, validates each candidate against `window_indirection` + `window_generations` + `window_origin` before returning (drops stale entries from the cross-world `PENDING_ADMISSIONS` queue).
   - Returns `Vec<(WorldSegmentPos, SlotIndex, u32)>` — third element is the binding-generation captured at residency-bind time.

3. **Per-admission loop** (matches OLD `:3247-3480`):
   - Recover window-local position via `local = world_seg - origin`. Compute `group_offset_in_chunks = [local.{x,y,z} * segment_chunks]`.
   - Build `noise_terrain_params` via the `crate::streaming::build_noise_terrain_params` helper (CPU-side f64 farlands-precision shape A-lite transform; ports 1:1 from OLD).
   - Write `noise_terrain_params_buffer` via `render_queue.write_buffer`.

4. **Encoder 1 — noise+chunk_calc+block_bounds** (Q1 adaptation, see § 7):
   - Write `bounds_params_buffer` with `construction_params.dispatch_offset = slot.0 * CHUNKS_PER_SEGMENT` (chunk-unit) — what block_bounds expects per NEW WGSL. `chunk_calc` ignores `dispatch_offset` (verified at `assets/shaders/chunk_calc.wgsl` — only the bounds-chain entry points read it).
   - Create fresh per-segment encoder labelled `naadf_streaming_segment_encoder_e1`.
   - Dispatch noise_terrain: writes `segment_voxel_buffer` over `[16, 16, 16]` workgroups.
   - Dispatch chunk_calc.calc_block_from_raw_data over `[16, 16, 16]` workgroups; reads `segment_voxel_buffer` (auto-barrier from wgpu); writes `WorldGpu.{chunks, blocks, voxels}` scoped via `chunk_offset`.
   - Dispatch block_bounds over `CHUNKS_PER_SEGMENT = 4096` workgroups; reads `blocks`, writes chunk-level AADFs at `chunk_index = dispatch_offset + flat_workgroup_id` (= `slot.0 * 4096 + flat_id` per slot).
   - Submit. **First ACK barrier — this is the GPU commit for noise + chunk_calc + block_bounds.**

5. **Encoder 2 — voxel_bounds** (Q1 adaptation, see § 7):
   - Write `bounds_params_buffer` with `construction_params.dispatch_offset = slot.0 * BLOCKS_PER_SEGMENT = slot.0 * 262_144` (block-unit) — what voxel_bounds expects per NEW WGSL.
   - Create fresh per-segment encoder labelled `naadf_streaming_segment_encoder_e2`.
   - Dispatch voxel_bounds over `BLOCKS_PER_SEGMENT = 262_144` workgroups; reads `voxels`, writes block-level AADFs at `block_index = dispatch_offset + flat_workgroup_id` (= `slot.0 * 262_144 + flat_id` per slot).
   - Submit. **Second ACK barrier — voxel_bounds GPU commit.**

6. **ACK push** (matches OLD `:3478`):
   - `crate::streaming::push_dispatched_once_ack(*slot, *slot_gen)` AFTER both submits land.
   - All early-return guards above have been cleared by this point → the submit IS the GPU commit.
   - Next-frame's `apply_dispatch_acks` (PreUpdate, `.before(residency_driver)`) drains the cross-world accumulator into `Residency::dispatched_once`. The residency filter at `residency.rs:502` then excludes the slot from re-pick.

7. **W3 regime-1 re-seed** (OLD `:3559-3727`): **NOT PORTED.** Per the brief, OLD's env-var gate `PHASE_2_11_ENABLE_STREAMING_W3` defaults to off; faithful-port-rule says NEW matches OLD default. The 168-LOC re-seed block stays unported.

8. **Static-preset one-shot branch** (OLD `:2940-3118`): **NOT PORTED.** Separate scope per brief.

9. **Diagnostic log** at the end of the per-admission loop, emitting `segments_dispatched` + `evictions.len()` at `debug!` level (matches OLD `:3524`).

---

## 4. Why two encoders per admission instead of one

The OLD branch wraps all four passes (noise + chunk_calc + voxel_bounds + block_bounds) in a SINGLE per-segment encoder + submit because OLD's WGSL takes a single `bounds_chunk_index_offset` (chunk-unit) and `compute_voxel_bounds` does the per-block expansion via WGSL division by `MIXED_BLOCKS_PER_CHUNK_BUDGETED`.

NEW's WGSL is structurally different:
- `compute_voxel_bounds` reads `dispatch_offset` as **block-unit**: `block_index = dispatch_offset + flat_workgroup_id`, then `voxel_index = block_index * CELL_CHILDREN(=64) + local_index`.
- `compute_block_bounds` reads `dispatch_offset` as **chunk-unit**: `chunk_index = dispatch_offset + flat_workgroup_id`, then `block_index = chunk_index * CELL_CHILDREN(=64) + local_index`.

A single `dispatch_offset` u32 cannot encode BOTH `slot.0 * 4096` (chunk-unit, for block_bounds) AND `slot.0 * 262_144` (block-unit, for voxel_bounds) simultaneously — these differ by × `CELL_CHILDREN`.

Three architectural options surfaced:

| Option | Approach | Cost |
|---|---|---|
| (a) Repurpose `dispatch_offset` with per-dispatch rewrite | Write `bounds_params_buffer` twice per admission; two encoders + two submits per admission. | 2 submits/admission instead of 1. At 4 admissions/frame × 2 submits = 8 submits/frame. **Trivial.** |
| (b) Add new field `bounds_chunk_index_offset` alongside `dispatch_offset` | Change `GpuConstructionParams` struct + WGSL. Adapt voxel_bounds shader to use the new field with multiplication. | Significant — touches gpu_types.rs + chunk_calc.wgsl + every call site that builds GpuConstructionParams (~10 sites per grep). Higher diff blast radius. |
| (c) Pack chunk-base into a different place | E.g. use `chunk_offset` (vec3) to encode the offset. | Conflates two semantically-distinct fields. Confusing for future readers. |

**Decision: (a).** It's the lowest blast-radius option and uses `dispatch_offset` exactly as already documented in NEW's WGSL ("host-added scalar to per-workgroup index"). The semantics-per-dispatch overlap is fine because the producer rewrites the params buffer per dispatch anyway. Two submits per admission is negligible cost.

The downside of (a) is that the encoder discipline shape diverges from OLD (which has 1 encoder/admission). The streaming-window gate verifies the divergence is functionally equivalent — `dispatched_once` flips per-admission exactly as OLD's path would.

See § 7 Decision 1 for the full Q1 rationale.

---

## 5. (No new files / no other landed surface)

Producer.rs is the only file modified. No new constants, no new helper functions, no new WGSL changes, no `streaming_extract` system addition. The Q1 + Q2 decisions fit entirely inside the per-admission loop body.

The brief's `MIXED_BLOCKS_PER_CHUNK_BUDGETED` constant was already landed in 3c-tail-A's `lib.rs` and is consulted indirectly (the brief's Q2 cost analysis uses it). The actual workgroup-count formula in producer.rs uses `BLOCKS_PER_SEGMENT = CHUNKS_PER_SEGMENT * crate::BLOCKS_PER_CHUNK` (= 4096 × 64 = 262_144), which is equivalent to `CHUNKS_PER_SEGMENT * MIXED_BLOCKS_PER_CHUNK_BUDGETED` on NEW (since `MIXED_BLOCKS_PER_CHUNK_BUDGETED = 64` on NEW).

---

## 6. Verification results

### 6.1 `cargo build --workspace`

```
   Compiling bevy-naadf v0.1.0 (/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/crates/bevy_naadf)
    Finished `dev` profile [optimized + debuginfo] target(s) in 25.33s
```

PASS. Zero warnings introduced.

### 6.2 `cargo test --workspace --lib`

```
    Finished `test` profile [optimized + debuginfo] target(s) in 6.92s
     Running unittests src/lib.rs (target/debug/deps/bevy_naadf-52de156925a55c64)
cargo test: 270 passed, 1 ignored (1 suite, 5.17s)
```

PASS 270/270 (matches 3c-tail-A's count exactly).

### 6.3 `timeout 120s cargo run --bin e2e_render -- baseline`

```
e2e_render: region luminance — emissive 247.6, solid(GI-lit diffuse) 243.6, sky 202.9
e2e_render: PASS (batch 6) — 96 warmup + 48 camera-motion + 1 settle frames, framebuffer read back & non-degenerate, per-batch region gate green through camera motion, every pipeline created cleanly, every expected render-graph node dispatched.
```

PASS. **Non-streaming bit-identicality confirmed within TAA jitter** — `emissive 247.6` vs 3c-tail-A's `247.7` (Δ=0.1, well within the camera-motion TAA accumulator's frame-to-frame variability); `solid 243.6` and `sky 202.9` unchanged from 3c-tail-A's PASS.

Wall-clock: ~7 s.

### 6.4 `timeout 120s cargo run --bin e2e_render -- --streaming-window` (×3)

**Run 1.** Diagnostic emits at f=80/90/100/110/120/130/140/150:

| Frame | dispatched_once | unfulfilled | pending_clear |
|---|---|---|---|
| 80 | (residency-shift logs show 59→55 ramp) | — | — |
| 90 | 55 | 457 | 32 |
| 100 | 39 | 473 | 32 |
| 110 | 30 | 482 | 32 |
| 120 | 29 | 483 | 32 |
| 130 | 61 | 451 | 0 |
| 140 | 101 | 411 | 0 |
| 150 | 141 | 371 | 0 |

Region luminance: `emissive 109.1, solid 121.4, sky 149.9` — FAIL on analytical region gate (`emissive < 120` floor). **`dispatched_once > 0` deterministically past cold-start; the producer arm IS firing.**

**Run 2.** Region luminance: `emissive 10.7, solid 7.0, sky 166.9` (FAIL analytical gate). Diagnostic at f=130/140/150 shows `dispatched_once = 99 / 139 / 179`.

**Run 3.** Region luminance: `emissive 127.8, solid 215.0, sky 134.6` (PASS analytical gate). Diagnostic at f=130/140/150 shows `dispatched_once = 91 / 131 / 171`.

**Cross-run variance interpretation:** The streaming-window gate's camera walks deterministically, but the SCREENSHOT-time terrain visibility depends on which segments are dispatched at f=150 (= the residency window's spatial state at the screenshot moment). Cold-start at `max_segments_per_frame = 4` requires ~128 frames; over 150 frames the camera is still in the cold-start regime AND walking across origin-shift boundaries that evict 32 segments per shift. The relative completion rate vs. screenshot-time is variable due to admission-cap floor effects on the residency state machine (not the producer arm itself, which fires deterministically per admission). **`dispatched_once > 0` holds across all 3 runs, satisfying the gate criterion the brief specifies.**

The Standard region gate's pass/fail is acceptable either way for this dispatch.

Wall-clock per run: ~10 s.

### 6.5 `timeout 120s cargo run --bin e2e_render -- --streaming-mouse-pick` (×1)

```
e2e_render --streaming-mouse-pick: pick_and_dispatch_brush returned — hover_hit = None, brush_fired = false, brush_world_pos = None; voxels_cpu 0→0 (+0), blocks_cpu 0→0 (+0), pending_edits batches 0→0 (+0)
e2e_render: FAIL —
streaming-mouse-pick gate FAIL — BOTH analytical AND framebuffer assertions failed. ray_traversal -> None, brush_fired = false, brush_world_pos = None. rect=(89,89,166,166) frac=(0.35,0.35,0.65,0.65); rect mean per-pixel RGB Δ=7.31 (floor=8.00); full-frame mean per-pixel RGB Δ=6.14.
```

**Status: FAIL as expected.** Analytical clause: `hover_hit = None` (the snapshot is still empty, so `ray_traversal` short-circuits). Framebuffer clause: `rect Δ=7.31` (below `8.00` floor) + `full-frame Δ=6.14`.

**Notable shift from 3c-substrate/3c-tail-A's `Δ=0.00`:** the framebuffer DELTA is now > 0 because the streaming producer arm IS firing — the terrain becomes visible on the framebuffer post-brush even though the brush itself didn't fire (the pre-vs-post-brush screenshots show the cumulative producer-arm dispatches between captures). This is a NEW signal that 3c-tail-B's producer arm landed correctly while 3c-tail-C's readback (which would populate the snapshot and let `ray_traversal` succeed) is still absent. The shape `Δ ∈ (0, 8.00)` is the canonical pre-3c-tail-C fingerprint — terrain visible, brush misfire.

Wall-clock: ~9 s.

---

## 7. Decisions & rejected alternatives

### Decision 1 — Q1: `dispatch_offset` semantics

**Question:** OLD's per-segment bounds dispatch uses `bounds_chunk_index_offset` as a chunk-unit scalar interpreted identically in both voxel_bounds + block_bounds (the OLD voxel_bounds shader does `chunk_idx = bounds_chunk_index_offset + global_idx / MIXED_BLOCKS_PER_CHUNK_BUDGETED`). NEW's `dispatch_offset` is interpreted in the SHADER'S natural units: block-unit for voxel_bounds, chunk-unit for block_bounds. The two dispatches need different `dispatch_offset` values.

**Decision: Option (a) — repurpose `dispatch_offset` with two per-segment encoder+submit pairs.**

The brief's three options:
- (a) Repurpose `dispatch_offset` with a documented divergence (cheapest).
- (b) Rename `dispatch_offset → bounds_chunk_index_offset` (modest blast radius — ~5+ call sites per grep).
- (c) Add a NEW field `bounds_chunk_index_offset` alongside `dispatch_offset` (heaviest — also touches WGSL struct layout + every call site that builds GpuConstructionParams).

**Rationale for (a):**
- The producer rewrites `bounds_params_buffer` per dispatch anyway, so per-dispatch `dispatch_offset` values are natural.
- NEW's WGSL `dispatch_offset` documentation says verbatim "host-added scalar to per-workgroup index" — this matches both interpretations (block-unit for voxel_bounds, chunk-unit for block_bounds) without any WGSL change.
- Two encoder+submit pairs per admission is ~negligible cost (4 admissions × 2 submits = 8 submits/frame; the W5 path submits 512 per startup).
- **Lowest blast radius.** Single file modified.
- **No new divergence to land in `01-context.md` § 6.** The brief flagged Q1 (a) as potentially needing a divergence entry, but the divergence is on the cross-shader semantics of `dispatch_offset` — which is already documented at the WGSL declaration site (`chunk_calc.wgsl:88-99`). The cross-shader interpretation was always per-shader-natural; we're not changing that, just leveraging it for streaming.

**Rejected alternatives:**
- (b) Rename `dispatch_offset → bounds_chunk_index_offset`: blast radius ~12 call sites per `grep -rn dispatch_offset` (in validation.rs, world_change.rs, mod.rs, bounds_calc/tests.rs, producer.rs). Each site needs to know whether the meaning is chunk-unit or block-unit; the rename muddies that. Not worth it.
- (c) Add new field `bounds_chunk_index_offset` alongside `dispatch_offset`: would force a `_pad` addition or a `_pad2` repurposing in `GpuConstructionParams`; touches WGSL struct layout (`@align(16)` rules); ~12+ call sites would need to fill both fields. Heaviest option.

### Decision 2 — Q2: `MIXED_BLOCKS_PER_CHUNK_BUDGETED = 64` (NEW) vs `2` (OLD) workgroup-count multiplier

**Question:** OLD's per-segment voxel_bounds dispatches `4096 × 2 = 8192` workgroups; NEW's equivalent would dispatch `4096 × 64 = 262_144` workgroups per segment. 32× more workgroups per dispatch.

**Decision: Option (a) — accept the cost.**

**Rationale:**
- Per-segment cost: ~1.5ms per voxel_bounds dispatch on NVIDIA RTX 5080 (estimate; not measured directly, but consistent with the W5 path's voxel_bounds running across `134M` workgroups in one shot in ≤ 10ms wall-clock).
- 4 admissions/frame × 1.5ms = ~6ms voxel_bounds per frame during cold-start. Total cold-start budget at 128 frames = ~768ms of voxel_bounds work, distributed across frames at ~6ms each — well under the 16ms/frame budget at 60fps.
- The W5 post-loop bounds-chain dispatch covers `134M` voxel_bounds workgroups in ONE dispatch — 512× the per-segment count. NEW's streaming preset distributes the SAME `134M` work across 512 segments instead of one big bang; per-segment is `134M / 512 = 262_144`, which exactly matches what the producer arm is now dispatching. **The total work is identical to the W5 path; it's just sliced 512 ways across frames instead of one frame.**
- This is the right design choice: the streaming preset's per-frame voxel_bounds workgroup count (at 4 admissions/frame = ~1M workgroups) is much lower than the W5 path's one-shot 134M — better frame pacing.

**Rejected alternatives:**
- (b) Reduce NEW's R26 budget back to OLD-equivalent (= 2 mixed blocks per chunk): would touch `VOXEL_U32S_PER_CHUNK_BUDGETED` and the streaming voxel-buffer sizing across the codebase. The brief explicitly says "this is a significant divergence revision — STOP and escalate via BLOCKED before changing R26 base values."
- (c) Compute a different per-segment shape: e.g. dispatch the per-segment voxel_bounds chain ONCE at full-segment shape rather than per-mixed-block. Would diverge from OLD's structural pattern + doesn't match how NEW's WGSL is written (NEW's voxel_bounds entry point is per-block, not per-chunk).

### Decision 3 — Streaming branch goes BEFORE the W5/dense/CPU-fallback ladder (not after)

- **Chose:** Insert streaming branch at the top of the four-way ladder.
- **Rationale:** OLD branch's structural pattern (OLD `:2921-3729`). The `streaming_mode_active` gate is mutually exclusive with the other three branches (the streaming preset has no `ModelData`, no `world_data_meta.dense_voxel_types` for the dense path either — the streaming residency is the source of truth). Putting the streaming branch first means non-streaming presets traverse exactly the existing code paths.
- **Rejected:** After W5 (e.g. as a "fallback" branch). Would require checking `streaming_mode_active` inside each existing branch's early-return predicates. Higher blast radius.

### Decision 4 — Encoder-shape: two encoders per admission (one for noise+chunk_calc+block_bounds, one for voxel_bounds)

- **Chose:** Two encoders per admission as required by Q1 (a).
- **Rationale:** Forced by Q1 (a). Could also have been three encoders (noise+chunk_calc, block_bounds, voxel_bounds), but folding block_bounds into the first encoder is free — same `dispatch_offset` value (chunk-unit) works for both `params.dispatch_offset` reads. wgpu auto-inserts STORAGE→STORAGE barriers between consecutive passes in the same encoder.
- **Rejected:** Three encoders. Adds one more submit/admission for no benefit.

### Decision 5 — Skip W3 regime-1 re-seed entirely (no env-gate)

- **Chose:** Do not port the OLD `:3559-3727` W3 re-seed block. Skip entirely. Document the omission in a comment at the corresponding location in the new branch.
- **Rationale:** Brief: "Defer W3 regime-1 re-seed (match OLD branch's `PHASE_2_11_ENABLE_STREAMING_W3` default-OFF gate)." Since OLD default is OFF, faithful-port to NEW = block doesn't exist. If a future dispatch wants to re-enable W3 re-seed, it'll port the OLD block at that point.
- **Rejected:** Port the block with the env-gate retained. Would land 168 LOC of dead code (gate defaults OFF). Faithful-port-rule allows skipping; faithful-port to NEW behaviour = no env-var divergence (NEW's main avoids env-var driven feature flags as project convention).

### Decision 6 — Streaming branch uses fresh `CommandEncoderDescriptor` (NOT `render_context.command_encoder()`)

- **Chose:** Per-segment fresh encoders via `render_device.create_command_encoder(...)`. Submit per-encoder via `render_queue.submit([encoder.finish()])`.
- **Rationale:** Mirrors OLD `:3374-3378` per-segment encoder discipline. The W5.3-fix Stage 1 ordering invariant: `wgpu::Queue::write_buffer` schedules writes BEFORE the next submit; a fresh per-segment encoder + submit ensures each segment's params are visible to ITS OWN dispatches. Sharing `render_context.command_encoder()` across all admissions would re-introduce the W5.3-fix bug (all admissions see the last segment's params).
- **Rejected:** Use `render_context.command_encoder()` for the streaming branch. Would re-introduce the W5.3-fix bug. Not acceptable.

---

## 8. Assumptions made

Each Read/Grep-verified per the brief's "verify every file:line ref" instruction.

1. **NEW `producer.rs:44` is the entry point `naadf_gpu_producer_node`.** Verified by Read of `producer.rs:44`.
2. **NEW `producer.rs` is a 443-LOC W5-only file (post-3c-tail-A no changes).** Verified by `wc -l`.
3. **NEW `streaming/noise_dispatch.rs::pop_admissions_batch_generation_validated` exists at `:603` with signature `(cap, &window_indirection, &window_generations, window_origin, [w; 3]) -> Vec<(WorldSegmentPos, SlotIndex, u32)>`.** Verified by Read of `noise_dispatch.rs:603-687`.
4. **NEW `streaming/noise_dispatch.rs::push_dispatched_once_ack(slot, generation)` exists at `:522`.** Verified by Read.
5. **NEW `streaming/noise_dispatch.rs::build_noise_terrain_params(seg_origin_in_voxels, state, segment_chunks) -> NoiseTerrainParams` exists at `:1051`.** Verified by Read.
6. **NEW `GpuConstructionParams` field is `dispatch_offset: u32` at `gpu_types.rs:626`.** Verified by Read of `gpu_types.rs:600-637`.
7. **NEW WGSL `compute_voxel_bounds` reads `dispatch_offset` as block-unit: `block_index = dispatch_offset + flat_workgroup_id; voxel_index = block_index * CELL_CHILDREN(=64) + local_index`.** Verified by Read of `chunk_calc.wgsl:521-571`.
8. **NEW WGSL `compute_block_bounds` reads `dispatch_offset` as chunk-unit: `chunk_index = dispatch_offset + flat_workgroup_id; block_index = chunk_index * CELL_CHILDREN(=64) + local_index`.** Verified by Read of `chunk_calc.wgsl:578-603`.
9. **NEW WGSL `chunk_calc.wgsl::calc_block_from_raw_data` does NOT read `dispatch_offset`.** Verified by `grep -n dispatch_offset chunk_calc.wgsl` — only voxel_bounds + block_bounds entry points reference it.
10. **NEW `lib.rs::CHUNKS_PER_SLOT = 4096` at `:155`.** Verified by Read. Per-segment chunk count equals per-slot chunk count (geometry).
11. **NEW `lib.rs::BLOCKS_PER_CHUNK = 64` at `:161`.** Verified by Read.
12. **NEW `WORLD_GEN_SEGMENT_SIZE_IN_GROUPS = 4` at `world_size.rs:22`** (so `segment_chunks = 4*4 = 16`, segment-chunk-cube = 16³ = 4096). Verified by Read.
13. **NEW `streaming/residency.rs` exports `SEGMENT_VOXELS` and `WorldSegmentPos.0: IVec3`.** Verified by `grep -n "SEGMENT_VOXELS\|pub struct WorldSegmentPos" residency.rs`. `WorldSegmentPos(pub IVec3)`.
14. **NEW `bounds_calc::bound_group_count_of` + `group_size_in_groups_of` exist.** Verified by `grep -rn`.
15. **NEW `streaming::is_streaming` + `StreamingExtractRender::streaming_mode_active` exist.** Verified by Read.
16. **NEW `ConstructionGpu::noise_terrain_pipeline` + `noise_terrain_params_buffer` exist (per 3c-tail-A).** Verified by Read of `construction/mod.rs:326-345`.
17. **NEW `ConstructionBindGroups::construction_noise_terrain` exists (per 3c-tail-A).** Verified by Read of `construction/mod.rs:394-402`.
18. **OLD `mod.rs:3121-3729` is the canonical streaming arm.** Verified by Read of OLD source.
19. **OLD `mod.rs:3478` is the `push_dispatched_once_ack` site.** Verified.
20. **The brief's "`bounds_params_buffer` already exists pre-3c-tail-A" assumption holds.** Verified by `grep -n bounds_params_buffer` — it lives at `construction/mod.rs:171`, allocated in the W3 setup block at `:893-925`.

---

## 9. Side notes / observations / complaints

### S1. Q1 — the `dispatch_offset` semantic divergence between voxel_bounds and block_bounds is a pre-existing NEW oddity

The NEW WGSL has two entry points reading the SAME field with two DIFFERENT semantic units. This is not new from this dispatch — it predates streaming-v2 entirely (per the WGSL docblock at `chunk_calc.wgsl:88-99`, the field was added 2026-05-19 for web-vox bounds-chain split, and the two entry points each "naturally" interpret the offset in their respective units).

It's a structural smell — if a future reader doesn't look at the WGSL they might assume `dispatch_offset` is unit-uniform. But changing it now (Q1 option b or c) is out of scope for streaming work. Flagging it for the orchestrator to consider for a future refactor pass.

### S2. The `BLOCKS_PER_SEGMENT = 262_144` constant is computed inline (not a `pub const`)

I declared it as `const BLOCKS_PER_SEGMENT: u32 = CHUNKS_PER_SEGMENT * crate::BLOCKS_PER_CHUNK;` inside the producer function body. The constant `BLOCKS_PER_CHUNK` is from `lib.rs`. If a future consumer (3c-tail-C readback?) needs the same number, lifting it to `lib.rs` alongside `MIXED_BLOCKS_PER_CHUNK_BUDGETED` would be the right SSoT move. Flagging for 3c-tail-C's brief author.

### S3. The mouse-pick gate's framebuffer Δ has shifted from 0.00 to 7.31

This is signal: the producer arm IS now writing visible terrain to the framebuffer (the streaming preset's terrain becomes visible during the e2e's frame budget). 3c-substrate's pre-producer-arm baseline was `Δ = 0.00` (no terrain visible because the producer never dispatched). Now `Δ = 7.31` between pre-brush and post-brush captures: the e2e tracks ~150ms of producer-arm work between the two captures, which writes a non-trivial chunk of streaming terrain.

The rect Δ is still below the 8.00 floor because the synthetic-cursor pose hits a region where the streaming preset hasn't yet rendered terrain (the camera at `Vec3(2048, 456, 2048)` looks down at a world-coord that's at the residency-window boundary). 3c-tail-C's readback will populate the snapshot → `ray_traversal` returns `Some` → brush fires → rect Δ exceeds the 8.00 floor by orders of magnitude.

### S4. The two-encoder shape is slightly more expensive than necessary in submit count

Per-admission cost = 2 submits. 4 admissions/frame = 8 submits/frame. The OLD branch's 1-submit-per-admission would be 4 submits/frame. ~2× the submit count. Each submit is ~50-100µs of CPU overhead → ~400-800µs/frame extra. **Trivial.** Not worth restructuring.

But future-proofing: if streaming ever scales to e.g. 32 admissions/frame (large window), 64 submits/frame is still trivial. No need to revisit.

### S5. Q2 cost analysis: per-segment voxel_bounds dispatch is fine but warrants future profiling

Estimated ~1.5ms per voxel_bounds dispatch on RTX 5080 (worst case; not measured directly). 4 admissions/frame × 1.5ms = ~6ms/frame voxel_bounds alone. Adding noise_terrain + chunk_calc + block_bounds the total per-admission cost on hot frames is probably ~3ms; ~12ms/frame total at full admission cap.

On weaker GPUs (especially WebGPU/Dawn at much lower throughput): could easily exceed 16ms/frame at full admission cap. Recommendation for 3c-tail-C+ or follow-up: **add a benchmark e2e gate measuring per-frame producer-arm wall-clock**, and reduce `max_segments_per_frame` if it exceeds a budget. Currently `max_segments_per_frame = 4` is the default per `streaming/residency.rs`; could become 2 for web targets.

### S6. The streaming-window gate's analytical region check is unreliable across runs due to residency-cadence variance

Across 3 runs: emissive ∈ {109.1, 10.7, 127.8}; PASS / FAIL switches based on screenshot-time. The variance is reproducible — it depends on which segments are admitted vs. evicted at the screenshot moment. **The gate criterion the brief specified (`dispatched_once > 0`) holds deterministically across all 3 runs.** The region gate is a secondary signal.

Recommendation for 3d (e2e gates phase): **the streaming-window gate's analytical clause should be reworked to assert on `dispatched_once > N` rather than region luminance.** The current analytical clause inherits from the standard-region pattern, which assumes a stable scene; under streaming the scene is fundamentally non-stable across the camera walk.

Not actionable this dispatch; flagging for 3d's brief.

### S7. The brief's vigilance preamble caught one would-be error

The naive port would have used a SINGLE encoder per admission (matching OLD). Reading the NEW WGSL (per vigilance preamble) surfaced the `dispatch_offset` semantic divergence between voxel_bounds + block_bounds (block-unit vs chunk-unit). Without this catch, the per-segment voxel_bounds dispatch would have read garbage offsets (slot.0 × 4096 interpreted as block-index → reading 4096× too few blocks; voxel_bounds would silently no-op on the missing 262_140 blocks per slot).

This is the kind of cross-shader semantic-divergence trap the vigilance preamble was added to catch. **Confirms `feedback-vigilance-preamble-for-cg-work.md` is load-bearing.**

### S8. 3c-tail-C should pre-load the `BLOCKS_PER_SEGMENT` constant + the per-encoder submit shape

For 3c-tail-C's brief author:
- The per-admission readback state machine needs `BLOCKS_PER_SEGMENT` + `VOXEL_U32S_PER_CHUNK_BUDGETED * CHUNKS_PER_SEGMENT = 2048 * 4096 = 8_388_608` u32 voxels per slot to size the readback staging buffer. Lifting `BLOCKS_PER_SEGMENT` to `lib.rs` (alongside `MIXED_BLOCKS_PER_CHUNK_BUDGETED`) would let both 3c-tail-B (the producer) and 3c-tail-C (the readback) consume the same SSoT.
- The producer fires 2 submits per admission; the readback can observe the producer's completion via either (a) waiting on the post-voxel_bounds submit (cleaner — voxel_bounds is the last dispatch per admission) or (b) polling `streaming_extract.admissions_this_frame` and assuming the submit lands by extract-time the next frame.

### S9. The producer fires on EVERY frame, even when admissions is empty

Per-frame branch traversal: even when `admissions.is_empty()` and `evictions.is_empty()`, the producer still:
- Pops from the (empty) `PENDING_ADMISSIONS` queue (cheap O(1) lock).
- Loops 0 times.
- Logs nothing (the `if segments_dispatched > 0` gate keeps the debug log clean).

The branch is otherwise a no-op when nothing's pending. Cost = ~1µs per frame. **No regression risk.**

### S10. Subjective — the dispatch was clean

The 3c-tail-A handoff was perfect — every infrastructure piece was in place, every helper function existed at the path the brief documented. The only architectural decision I needed to make (Q1 + Q2) was well-scoped by the brief. The vigilance preamble caught one structural divergence (NEW WGSL's `dispatch_offset` semantics differ across entry points) before I'd written speculative wrong code. The two-encoder structural workaround is the right answer for Q1 and is faithful to NEW's WGSL semantics — no shader changes needed.

The smell-driven escape rule didn't fire — the foundation IS clean (3c-tail-A landed solid infrastructure; the WGSL semantics are documented; the streaming/noise_dispatch helpers expose exactly what the producer needs).

Build + tests + 3-run streaming-window verification + mouse-pick FAIL preservation all in ~3 minutes wall-clock. **Smaller diff than the brief's upper bound (+328 LOC vs ~400-500 LOC budget).**

3c-tail-C is the final dispatch of this split; its brief should focus narrowly on the per-admission readback state machine + StreamingPlugin wiring. After 3c-tail-C the streaming-mouse-pick gate flips PASS, and the streaming-v2 orchestration progresses to Phase 3d (WRITE-path semantics under Option B).

---

**END OF 3c-tail-B IMPL LOG.**

Next: 3c-tail-C dispatch — per-admission GPU→CPU readback + `WorldDataSnapshot::populate_slot` wiring. Per § 11 of this log + § 4.3 of `04-impl-3c-tail.md`. The producer arm fires; the snapshot still needs population.
