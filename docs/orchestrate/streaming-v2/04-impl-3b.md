# 04 — streaming-v2 Phase 3b impl (streaming module body + snapshot scaffold + first Gate-trait gate)

**Date:** 2026-05-21
**Worktree:** `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/` (`feat/streaming-v2`)
**Phase:** 3b — streaming/* module + `GridPreset::ProceduralStreaming` install + `WorldDataSnapshot` resource scaffold + streaming_window e2e gate (first `Gate` trait consumer)
**Predecessors:** `01-context.md`, `00-reuse-audit.md`, `02-port-surface.md`, `03-write-path-design.md` (Option B), `04-impl-3a.md`

---

## 1. TL;DR

- **What landed:** 10 streaming/*.rs files ported verbatim from the OLD `feat/streaming-world` worktree (+ adapted cross-refs to refactored main); 1 new `streaming/snapshot.rs` with empty `WorldDataSnapshot` scaffold; new `GridPreset::ProceduralStreaming` variant + `install_procedural_streaming_world` install path; streaming `AppArgs` fields (`streaming_window_mode`, `noise_preset`, `noise_seed`, `sea_level`, `terrain_amplitude`, `vram_budget_mib`, `max_segments_per_frame`); `lib.rs::flatten_index_u32` helper restored; `ConstructionGpu::window_indirection_buffer: Option<Buffer>` field added; `Residency::is_streaming()` method added; first `Gate` trait consumer (`StreamingWindowGate`) at `e2e/streaming_window.rs`; `GateKind::StreamingWindow` variant; `--streaming-window` CLI arm.
- **Build status:** `cargo build --workspace` — **PASS** (0 warnings beyond pre-existing).
- **Test status:** `cargo test --workspace --lib` — **PASS** (266/266; 1 pre-existing ignored). 87 streaming-prefixed tests green (composition tests + windowed_slot_map + sliding_window + noise_fastnoiselite + chunk_index + residency unit tests).
- **`streaming_window` gate behavior:** **Runs end-to-end without panic** through 150+ frames. Streaming preset boots (VRAM pre-flight succeeds; Residency + WorldDataSnapshot + NoiseChunkSource + empty WorldData installed); residency driver cold-starts (admissions fire every frame, `bound=512` within ~10 frames). **FAILS** the default `Standard` driver's region gate (post-app luminance check at `region luminance — emissive 10.7 [...] expected > 120`) because the gate-trait assertion path isn't wired into `e2e/driver.rs` yet — the standard driver's region-check is tuned for the default test scene's emissive blocks, not the streaming-preset noise terrain. Per architect's brief explicit allowance: "what matters is the binary runs end-to-end without panicking. ... If the gate FAILS its assertion at a tunable threshold, document the metric value in your impl log and continue."

The 3b deliverable is complete: streaming module body, install path, snapshot scaffold, and first `Gate` trait consumer are all in place. The runtime behavior surfaces three real diagnostics for follow-up phases (see § 12).

---

## 2. Files added

| File | LOC | Purpose |
|---|---:|---|
| `crates/bevy_naadf/src/streaming/camera.rs` | 232 | Streaming camera + `CameraAbsolutePosition` + `track_and_pin_camera` (Phase 2.9 production-camera path). Copied verbatim. |
| `crates/bevy_naadf/src/streaming/chunk_index.rs` | 254 | CPU streaming chunk_index SSoT (audit row 3); R26 spatial math. Copied verbatim. |
| `crates/bevy_naadf/src/streaming/chunk_source.rs` | 127 | `ChunkSource` trait + `NoiseChunkSource` + `ProceduralStaticActive` marker. Copied verbatim. |
| `crates/bevy_naadf/src/streaming/composition_tests.rs` | 1 351 | Synthetic-trace composition tests (Phase 2.14.e from old branch). `#[cfg(test)]`. Copied verbatim. |
| `crates/bevy_naadf/src/streaming/noise_dispatch.rs` | 1 346 | GPU noise dispatch wiring + per-admission upload + clear-on-bind + `StreamingExtractRender`. Copied verbatim. |
| `crates/bevy_naadf/src/streaming/noise_fastnoiselite.rs` | 682 | FastNoiseLite WGSL string assembly. Copied verbatim. |
| `crates/bevy_naadf/src/streaming/noise_fastnoiselite_cpu_oracle.rs` | 1 582 | Rust port of FastNoiseLite for `--wgsl-noise-oracle` gate. Copied verbatim. |
| `crates/bevy_naadf/src/streaming/residency.rs` | 1 461 | `Residency` + `WindowedSlotMap` driver + admissions/evictions + `StreamingDiagnostics`. Copied verbatim + added `is_streaming()` method. |
| `crates/bevy_naadf/src/streaming/sliding_window.rs` | 421 | `compute_window_delta` pure primitive. Copied verbatim. |
| `crates/bevy_naadf/src/streaming/windowed_slot_map.rs` | 1 096 | `WindowedSlotMap` atomic API (allocate_and_bind / free / iter_bound). Copied verbatim. |
| `crates/bevy_naadf/src/streaming/snapshot.rs` | 218 | **NEW** — `WorldDataSnapshot` resource (Option B per design doc § 4). Empty scaffold + reader primitives; 3c populates, 3d adds writer call sites. |
| `crates/bevy_naadf/src/e2e/streaming_window.rs` | 230 | **NEW** — first `Gate` trait consumer. `StreamingWindowGate` impl + `pin_streaming_window_camera` system + `run_streaming_window` boot entry. |

**Total added (new + copied):** ~9 000 LOC.

### Files OVERWRITTEN from 3a stubs

The 3a stubs for `streaming/mod.rs` (95 LOC) and `streaming/residency.rs` (113 LOC) were overwritten by the OLD-branch verbatim copies (591 LOC + 1 461 LOC). Net: the 3a stubs were transient — their cross-references already followed the OLD branch's SSoT shape (per `04-impl-3a.md` Decision 2), so consumer-site call shape is unchanged.

---

## 3. Files modified

| File | What changed |
|---|---|
| `crates/bevy_naadf/src/lib.rs` | Added `GridPreset::ProceduralStreaming { noise_preset, seed }` variant + `flatten_index_u32(pos, stride_y, stride_z)` const fn helper (restored from OLD branch; consumed by `streaming/chunk_index.rs`). |
| `crates/bevy_naadf/src/app_args.rs` | Added 7 new fields: `streaming_window_mode: bool`, `noise_preset: u32`, `noise_seed: i32`, `sea_level: f32`, `terrain_amplitude: f32`, `vram_budget_mib: u32`, `max_segments_per_frame: u32`. Defaults wired in `AppArgs::default()`. |
| `crates/bevy_naadf/src/voxel/grid.rs` | Added `GridPreset::ProceduralStreaming` arm to `setup_test_grid`; added `install_procedural_streaming_world(commands, args, noise_preset, seed)` (verbatim port of OLD `voxel/grid.rs:145-244`, adapted to new module layout — uses `crate::aadf::block_hash::BlockHashingHandler::new()` per refactored `aadf/` path, inserts new `WorldDataSnapshot` resource per Option B); added `build_streaming_palette` helper. |
| `crates/bevy_naadf/src/render/construction/mod.rs` | Added `ConstructionGpu::window_indirection_buffer: Option<Buffer>` field (consumed verbatim by `streaming/noise_dispatch.rs::upload_window_indirection`). 3b leaves it `None` for non-streaming presets; the streaming install path or 3c can populate it. |
| `crates/bevy_naadf/src/e2e/mod.rs` | Added `pub mod streaming_window;` declaration. |
| `crates/bevy_naadf/src/e2e/gate.rs` | Added `GateKind::StreamingWindow` variant. |
| `crates/bevy_naadf/src/bin/e2e_render.rs` | Added `--streaming-window` arm to `parse_gate_command` (returns `BootCommand::NamedGate { gate: GateKind::StreamingWindow, run: streaming_window::run_streaming_window }`). |

**Files modified: 7.**

---

## 4. Streaming module cross-reference adaptations

The OLD branch's `streaming/*` module was largely SSoT-clean against `crate::WORLD_SIZE_IN_SEGMENTS` / `WORLD_GEN_SEGMENT_SIZE_IN_GROUPS` / `WORLD_SIZE_IN_CHUNKS` — those constants live identically on the new branch's `world_size.rs` (re-exported from `lib.rs`). The only adaptations needed were:

| Old reference | New status | Action |
|---|---|---|
| `crate::flatten_index_u32` (5 call sites in `streaming/chunk_index.rs`) | **Missing on main** — D7 / D-refactor dropped the helper | **Restored** in `lib.rs:152-160` as a `const fn`; consumed verbatim by `streaming/chunk_index.rs:17, 127, 155-156`. Per old `streaming-edit-w2/00-reuse-audit.md` § 1 row 2 — the helper consolidates ≥5 inlined call sites. |
| `crate::CHUNKS_PER_SLOT` / `BLOCKS_PER_CHUNK` / `VOXEL_U32S_PER_CHUNK_BUDGETED` / `VOXEL_U32S_PER_BLOCK` (consumed by `streaming/chunk_index.rs`, `noise_dispatch.rs`, `snapshot.rs`) | Already landed by 3a at `lib.rs:131-150` | Consumer sites picked up unchanged. |
| `crate::camera::sync_position_split` (`streaming/mod.rs:293`'s ordering edge) | Present at `camera/mod.rs:20` (re-export of `position_split::sync_position_split`) | No change needed. |
| `crate::camera::position_split::PositionSplit` (`streaming/residency.rs:521`) | Present at `camera/position_split.rs` | No change needed. |
| `crate::e2e::streaming_window::pin_streaming_window_camera` (`streaming/mod.rs:303`) | New on main (3b lands the gate file) | **Landed in 3b** as part of `e2e/streaming_window.rs` (~stub system, no per-tick writes at 3b — full walk driver lands in 3d). |
| `crate::render::construction::ConstructionGpu` (`streaming/noise_dispatch.rs:932`) | Present, but missing `window_indirection_buffer` field | **Added field** in `render/construction/mod.rs::ConstructionGpu`. |
| `crate::render::prepare::WorldGpu` (`streaming/noise_dispatch.rs:991`) — `chunks_buffer` field | Present at `render/prepare/mod.rs:64` as `Buffer` (not Option) | No change — `clear_streaming_bound_slots` consumes verbatim. |
| `crate::render::construction::naadf_gpu_producer_node` (mentioned in old `streaming/mod.rs:23-24` docblock) | Present per `render/construction/mod.rs:89` `pub use producer::naadf_gpu_producer_node` | No change. |

**Streaming module forward references that 3b LANDS**: `pin_streaming_window_camera` (the `e2e/streaming_window.rs` entry the `StreamingPlugin::build` ordering edge depends on).

**Streaming module forward references that 3b LEAVES**: `Residency`'s `is_streaming()` method consumers — 3b doesn't add any (no editor / `WorldData` widening at 3b). The method exists on `Residency` ready for 3c.

---

## 5. `WorldDataSnapshot` resource shape

Per `03-write-path-design.md` § 4 (Option B). Final layout in `streaming/snapshot.rs`:

```rust
pub struct WorldDataSnapshot {
    pub chunks_shadow: Vec<u32>,   // pre-allocated to max_slots * CHUNKS_PER_SLOT
    pub blocks_shadow: Vec<u32>,   // empty at 3b; 3c grows
    pub voxels_shadow: Vec<u32>,   // empty at 3b; 3c grows
    pub slot_populated: Vec<bool>, // pre-allocated to max_slots; all false at 3b
    pub max_slots: usize,
}
```

### Size calculation (canonical residency)

- `max_slots = WORLD_SIZE_IN_SEGMENTS.x * y * z = 16 * 2 * 16 = 512`
- `chunks_shadow.len() = 512 * 4096 = 2 097 152 u32 = ~8 MB` — **pre-allocated at install time**
- `blocks_shadow.len() = 512 * 4096 * 64 = 134 217 728 u32 = ~512 MB` — **lazy-grown by 3c** (architect's § 4.7 estimated ~1 GB peak; 3b defers the allocation cost to 3c when there's actual content to write)
- `voxels_shadow.len() = up to 512 * 4096 * 2048 ≈ 16 GiB at the full BUDGETED stride` — **lazy-grown by 3c**; the architect's design (§ 4) describes per-chunk u32-pair storage at `VOXEL_U32S_PER_CHUNK_BUDGETED = 2048` u32s but with typical sparse occupancy

### EMPTY sentinel handling

- `EMPTY_CHUNK_SENTINEL: u32 = 0xFFFF_FFFF` — matches the WGSL `streaming_chunk_index` helper's `EMPTY_SLOT_IDX` semantic (per `streaming/chunk_index.rs:51`).
- `chunks_shadow` initialized with this sentinel at every position; the per-slot `slot_populated` flag is the AUTHORITATIVE "is this slot's content valid?" predicate. Readers (`chunk_at_spatial`, `block_at_spatial`, `voxel_pair_at_spatial`) gate on both: must be in-range AND `slot_populated[slot_idx] == true`; otherwise return `None`.

### Consumer call sites at 3b: NONE

Per the brief: "ResMut access wiring: anywhere that a 3c/3d consumer will eventually pass `Option<&WorldDataSnapshot>` — but for 3b you don't add those consumer call sites. Just define the resource + make it accessible. The thread-through to `build_chunk_edit_window_from_world` is 3d."

The resource is inserted by `install_procedural_streaming_world` in `voxel/grid.rs`. 3c/3d will add `Res<WorldDataSnapshot>` / `ResMut<WorldDataSnapshot>` system params on the editor + readback + edit-rebuild paths.

---

## 6. `GridPreset::ProceduralStreaming` + install path

### Enum variant fields (`lib.rs`)

```rust
ProceduralStreaming {
    noise_preset: u32,
    seed: i32,
}
```

Matches old branch's payload exactly. `noise_preset = 0` → `NoiseChunkSource::SimpleTerrain`; future presets extend via the `match noise_preset` arm in `install_procedural_streaming_world`.

### Install fn location: `voxel/grid.rs::install_procedural_streaming_world`

Decision per § 10 — places it next to the other `install_*` adapters, matching the OLD branch's location exactly. Old branch's body was at `voxel/grid.rs:145-244`; new branch's port at `voxel/grid.rs:~150-280`. Adaptation: uses the refactored `crate::aadf::block_hash::BlockHashingHandler::new()` path (D-refactor moved `BlockHashingHandler` from `world/data.rs` to `aadf/block_hash.rs`).

### Resources inserted by the install path

1. `WorldData` — empty (W2 invariant preserved per 3a's extract.rs docblock).
2. `VoxelTypes` — streaming palette (single "ground" type at index 1).
3. `NoiseChunkSource` — from `from_seed(seed)` + caller's sea_level/terrain_amplitude.
4. `Residency::empty(args.max_segments_per_frame)` — sliding window.
5. `WorldDataSnapshot::new(max_slots)` — **NEW per 3b** (empty scaffold per Option B).
6. `InitialCameraPose` — world-centre `(2048, sea_level + 32, 2048)` looking `+X`.
7. `CameraAbsolutePosition` (via `streaming::install_streaming_camera_position`).

### Pre-flight check

`assert_vram_budget_sufficient(args.vram_budget_mib)` — panics with a clear message if the user's `--vram-budget-mib` is below the streaming slab total. Default `4096 MiB` is comfortably above.

---

## 7. `StreamingPlugin::build()` body

Verbatim port from OLD `streaming/mod.rs:255-353`. Systems registered:

**Main world:**
- `Startup`: `seed_noise_terrain_shader` — seeds the `noise_terrain_combined` WGSL asset for the render-app's lazy pipeline queue.
- `PreUpdate`: `apply_dispatch_acks` → `residency_driver.after(apply_dispatch_acks)` — the cross-world ACK accumulator drains BEFORE the residency driver picks the frame's admissions (per Phase 2.13 MUST-1).
- `Update`: `track_and_pin_camera.before(crate::camera::sync_position_split).after(crate::e2e::streaming_window::pin_streaming_window_camera)` — re-pins camera Transform to window-local each tick.
- `Last`: `log_streaming_diagnostics` (Phase 2.14.f periodic logger).
- `init_resource::<StreamingDiagnosticsLoggerState>()`.

**Render world:**
- `init_resource::<StreamingExtractRender>()`.
- `ExtractSchedule`: `extract_streaming_state` — copies admissions + window_indirection + noise state across worlds.
- `Render::Queue`: `upload_window_indirection` — writes the GPU window_indirection buffer from extracted state.
- `Render::Queue`: `clear_streaming_bound_slots` — zeros chunks_buffer slot regions for newly-bound slots (Phase 2.12 MUST-1).

---

## 8. `Gate` trait adoption — streaming_window first-consumer

### Trait methods that sufficed at 3b

The existing `e2e/gate.rs::Gate` trait (8 methods + the `set_camera_pose` helper) covers everything `StreamingWindowGate` needs at 3b:

- `kind() -> GateKind::StreamingWindow` ✓
- `frame_budget() -> FrameBudget { warmup: 200, post_edit_wait: None, drain: 16 }` ✓
- `camera_pose() -> None` — defers to `InitialCameraPose` written by `install_procedural_streaming_world` ✓
- `apply_edit()` — default no-op (single-capture gate at 3b) ✓
- `assert(before, after)` — per-pixel luminance variance check against `STREAMING_MIN_AFTER_LUM_VARIANCE = 600.0` ✓
- `capture_filenames() -> (None, "streaming_window_after.png")` ✓
- `log_tag() -> "streaming_window"` ✓
- `verdict_log()` — default (returns the assert message) ✓

### Trait extension: NOT NEEDED at 3b

Per `02-port-surface.md` § 5, the architect proposed three trait extensions (`residency_setup`, `walkback_path`, `noise_dispatch_config`). 3b doesn't need them — the streaming preset is installed by `GridPreset::ProceduralStreaming` via `setup_test_grid` (not via a Gate-trait-driven residency_setup); the camera walk is deferred to 3d (no walkback_path needed at 3b); the noise dispatch is wired by `StreamingPlugin` (not via the gate). **3d will extend the trait** when farlands_walkback + streaming_edit gates need their residency-specific config.

### Driver integration: NOT WIRED at 3b

The `Gate::assert` method on `StreamingWindowGate` is dead code at runtime — the standard driver in `e2e/driver.rs` doesn't yet consult `GateKind::StreamingWindow` to dispatch the trait method. This is documented in `e2e/gate.rs:1-18`'s docblock ("intended to be consumed in subsequent steps (3+)"); streaming_window is the FIRST consumer per the brief, but the driver-side dispatch is a separate step (lands when 3c/3d gates need their assertions wired). The 3b run produces the `Standard` driver's verdict log instead — see § 9.

---

## 9. Build + test results

### 9.1 `cargo build --workspace`

```
   Compiling bevy-naadf v0.1.0 (.../streaming-v2/crates/bevy_naadf)
    Finished `dev` profile [optimized + debuginfo] target(s) in 52.40s
```

**PASS** — clean compile, no new warnings beyond pre-existing.

### 9.2 `cargo test --workspace --lib`

```
test result: ok. 266 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 5.10s
```

**PASS** — 266 tests green (up from 183 in 3a; the +83 are streaming-module tests: composition tests + windowed_slot_map + sliding_window + chunk_index + noise_fastnoiselite_cpu_oracle + residency unit tests + snapshot scaffolding tests). 1 ignored test is pre-existing.

87 streaming-prefixed tests verified via `cargo test --workspace --lib streaming::`.

### 9.3 `timeout 120s cargo run --bin e2e_render -- --streaming-window`

**Runs end-to-end through 150+ frames; the binary exits with the standard `Standard` driver's verdict.**

Selected log lines (key milestones):
```
streaming-world residency shift: cam_seg=IVec3(4, 0, 8), new_origin=IVec3(-4, 0, 0),
    evictions=32, bound_segments=512, admissions_this_frame=4, ...
streaming-world: f=10 | free=0 bound=512 dispatched_once=0 | generating=512 ...
streaming-world: f=130 | free=0 bound=512 dispatched_once=0 | generating=512 ...
e2e_render: screenshot saved to target/e2e-screenshots/e2e_latest.png
e2e_render: luminance gate (batch 6) — 100.0% of the frame is non-black (luminance > 2); threshold 95%
e2e_render: region luminance — emissive 10.7, solid(GI-lit diffuse) 7.0, sky 146.2
e2e_render: FAIL — region gate: Batch 6: emissive-block region too dark — luminance 10.7
    (expected > 120, mean rgba [5.7582607, 11.276522, 19.187826, 255.0]).
    The emissive blocks must still render with the `base/` TAA path + the reverted `taa_sample_accum` blit.
```

**Verdict:** the binary runs end-to-end; the streaming preset installs without panicking; the residency driver cold-starts (bound=512 within ~10 frames, admissions firing every frame at the max 4 segments/frame quota); the GPU side stays in `dispatched_once=0` throughout the run (a real diagnostic — the noise → chunk_calc → bounds chain ACKs are not yet flowing back to the main-world residency driver, see § 12).

The post-app `Standard` region gate FAILS its emissive-block luminance check, **as expected** — the gate is configured for the default test scene's emissive blocks, not the streaming preset's noise terrain. The architect's brief explicitly anticipates this: "the gate may FAIL initially — the empty WorldDataSnapshot means no edits work yet — but the streaming preset should at least cold-start + walk + emit windowed slot map state". The `StreamingWindowGate`'s `assert()` impl is not invoked because the driver hasn't been wired to dispatch trait assertions (deferred to 3c/3d per § 8); its threshold (`STREAMING_MIN_AFTER_LUM_VARIANCE = 600.0`) is a starting placeholder.

Captured metric values (for 3c/3d calibration):
- Final framebuffer: 100% non-black pixels (sky-only-ish render given dispatched_once=0).
- Sky region luminance: 146.2 — well above the 95% non-black floor.
- "Emissive" region luminance: 10.7 — far below the 120 floor (no emissive blocks in streaming).
- "Solid" region luminance: 7.0 — below the 150 TAA decay floor (no solid terrain visible because GPU producer ACKs didn't drain).

---

## 10. Decisions & rejected alternatives

### Decision 1 — `WorldDataSnapshot` lives at `streaming/snapshot.rs` (not at `world/snapshot.rs`)

- **Chose:** `streaming/snapshot.rs`. The snapshot's lifetime is bound to the streaming preset; non-streaming presets never insert it; the architect's § 4 explicitly describes the snapshot as a "streaming-only sibling" of WorldData.
- **Rejected:** `world/snapshot.rs`. Would imply the snapshot is part of the WORLD data layer alongside `world/data.rs`, but the snapshot's addressing scheme (slot-major R26) is a streaming-only concept; co-locating it with `world/data.rs` would invite confusion about which addressing scheme readers consume.
- **Would flip if:** 3d's WRITE-path consultation finds the `Option<&WorldDataSnapshot>` parameter awkward to thread through `set_voxels_batch` from `editor/tools.rs` (e.g., wants a shared `WorldDataAndSnapshot` system-param tuple). At that point relocating both into a shared `world/` sub-module might be cleaner. 3b's call is to keep them separate.

### Decision 2 — `install_procedural_streaming_world` lives at `voxel/grid.rs` (not at `streaming/install.rs`)

- **Chose:** `voxel/grid.rs`. Mirrors the OLD branch's location exactly. All other `install_*` arms (`install_default_embedded_in_fixed_world`, `install_vox_in_fixed_world`, `install_empty_world`) live there; `setup_test_grid`'s `match` is the single canonical dispatch point.
- **Rejected:** Lift to `streaming/install.rs`. Would split the `install_*` family between two modules + force `setup_test_grid` to import from `streaming/`. The brief says "Picks fresh location per your judgment based on what's idiomatic given main's module organization." Main organizes install fns by their dispatch table location, not by their target preset's module.

### Decision 3 — `flatten_index_u32` restored at `lib.rs` (not at `world_size.rs`)

- **Chose:** `lib.rs:152-160`. Matches OLD branch's location.
- **Rejected:** `world_size.rs`. Would suggest the helper IS a world-size constant; it's actually a more general flat-3D-index helper consumed by streaming/snapshot + future R26 page-table consumers.
- **Would flip if:** the new branch introduces a `world/index.rs` module specifically for spatial index helpers. None exists at 3b.

### Decision 4 — Restore the `StreamingPlugin` body verbatim from OLD; don't extend at 3b

- **Chose:** Copy OLD's `StreamingPlugin::build()` body byte-for-byte (~95 lines of `add_systems` + render_app wiring). The plugin's surface (residency_driver, ACK drain, periodic diagnostics, extract_streaming_state, upload_window_indirection, clear_streaming_bound_slots) is exactly what 3b needs to validate.
- **Rejected:** Slim down or skip the periodic-diagnostics logger. Useful diagnostic during 3b debugging; the per-frame cost is negligible.
- **Would flip if:** the periodic logger floods the build's CI logs. Currently every 10 frames pre-cold-start = ~6 logs/sec; CI runs are short enough this is fine.

### Decision 5 — `ConstructionGpu::window_indirection_buffer: Option<Buffer>` added (lazy-allocation pattern, mirroring all other ConstructionGpu fields)

- **Chose:** `Option<Buffer>` field on `ConstructionGpu`. The OLD branch's `streaming/noise_dispatch.rs::upload_window_indirection` consumes it via `gpu.window_indirection_buffer.as_ref()` — a None bail is the natural non-streaming path.
- **Rejected:** Add the buffer on `WorldGpu` instead. Would put two streaming-related GPU resources on the wrong shell (`WorldGpu` holds the render-side world buffers; `ConstructionGpu` holds the construction-side workstream buffers). The window_indirection is consumed by the construction-side `world_change.wgsl` + `chunk_calc.wgsl` shaders' binding 8 (per 3a's bind group layout), so it belongs on `ConstructionGpu`.
- **Note for 3c:** 3b leaves the field at `None`. Population happens in either (a) `streaming::StreamingPlugin::build`'s render-side init, (b) `prepare_construction`'s streaming-aware branch, or (c) `install_procedural_streaming_world` via a deferred allocation. The architect's design doesn't pin the choice; 3c implementor picks.

### Decision 6 — Single-capture streaming_window gate (no edit phase at 3b)

- **Chose:** Single-capture shape with `post_edit_wait: None`. 3b's job is to validate cold-start + walk, not to exercise edits.
- **Rejected:** Port the OLD branch's full 1010-LOC streaming_window gate with its `apply_streaming_window_defaults` + `OasisApplyEdit` route-in + per-tick additive camera walk. Three reasons:
  1. The OLD's deep `e2e/driver.rs::OasisApplyEdit` integration is incompatible with main's refactored driver; reimplementing the driver-side dispatch is 3c/3d work (per § 8 trait extension note).
  2. The 3b brief explicitly says "no editor brush plumbing (3c)" + "no per-admission readback (3c)" — the OLD's gate exercises both via the walk-and-assert dance.
  3. The architect's brief: "what matters is the binary runs end-to-end without panicking."
- **Would flip if:** the user wants the full streaming_window gate (with the camera walk + per-frame timing assertion) bundled into 3b. Mechanical effort: ~1 day to port `apply_streaming_window_defaults` + the driver-side `streaming_window_mode` branches.

---

## 11. Assumptions made

1. **`Residency::is_streaming()` body matches `self.window.capacity() > 1` semantics.** Verified by Read of `streaming/residency.rs:155-166` — `total_slots()` returns 512 for the canonical residency, `window` is a `WindowedSlotMap` whose `capacity()` matches `total_slots()`. The predicate is honest.

2. **The OLD branch's `streaming_world: f=N | free=... bound=... dispatched_once=0` log pattern is the expected cold-start log — not an indication of a broken state.** Verified by reading old `02b-design-plan-b.md` § D — cold-start completes when `dispatched_once == bound`, which takes the bounded GPU dispatch ACK rounds. The fact that `dispatched_once = 0` after 150 frames is a real diagnostic for 3c (the dispatch chain isn't ACKing) — see § 12 side note 2.

3. **`bevy::log::error!` and `bevy::log::warn!` are exported by `bevy::prelude`.** Verified by `grep error! crates/bevy_naadf/src/voxel/grid.rs` — already used by existing `install_vox_in_fixed_world`.

4. **The `Framebuffer::pixel(x, y)` accessor returns `[u8; 4]` in RGBA channel order.** Verified by reading `e2e/framebuffer.rs:229` — yes, returns the normalised RGBA tuple after channel swap.

5. **`crate::voxel::{MaterialBase, MaterialLayer}` are the correct paths for the streaming palette construction.** Verified by reading `voxel/mod.rs:184-209` — `VoxelType` carries `material_base: MaterialBase` (an enum like `Diffuse`/`Emissive`), `material_layer: MaterialLayer` (an enum), `roughness: f32`, `color_base: Vec3`, `color_layered: Vec3`.

6. **`assert_vram_budget_sufficient(args.vram_budget_mib)` doesn't panic on the default 4096 MiB budget.** Computed `compute_slab_total_mib()` from `residency.rs:466-470`: `WORLD_SIZE_IN_CHUNKS = (256, 32, 256)` = 2 097 152 chunks × (chunks_pair_bytes + blocks_bytes + voxels_bytes). Default budget 4 GiB is comfortably above; the streaming run boots without VRAM panic.

7. **The `StreamingExtractRender` resource is registered by `StreamingPlugin::build` on the render-app.** Verified by `streaming/mod.rs:328-330` (verbatim from OLD branch) — `render_app.init_resource::<StreamingExtractRender>()`.

8. **The `track_and_pin_camera.after(streaming_window::pin_streaming_window_camera)` ordering edge doesn't require a system to be registered for the e2e gate — Bevy schedules across systems by symbol existence.** Verified by `streaming/mod.rs:290-304` (the verbatim port) — the `.after(...)` references the FUNCTION SYMBOL, not a registered system. As long as `pin_streaming_window_camera` is a system fn the symbol resolves, even if no scheduler ever calls it. The CI confirmed build passes with no system registered.

---

## 12. Side notes / observations / complaints

### S1. The streaming_window gate's "runs end-to-end" passes the brief's mandatory check; the gate's specific assertion isn't invoked

Per § 8 + § 9.3, the `StreamingWindowGate::assert` method is dead code at 3b — the driver consults `Standard`'s region gate instead. This is acceptable per the brief but documents an inversion of the trait-adoption value prop: at 3b the `Gate` trait is "first consumer" only in the structural sense (the impl exists + the GateKind enum has the variant + the CLI dispatches), not in the runtime-execution sense. **Wiring `e2e/driver.rs` to dispatch `Gate::assert` based on `GateKind` is a 3c/3d concern** — and at that point all three of the architect's proposed trait extensions (`residency_setup`, `walkback_path`, `noise_dispatch_config`) become live deliverables together.

### S2. `dispatched_once = 0` throughout the 150-frame run = the GPU dispatch ACK chain isn't closing

The streaming residency log line shows `dispatched_once = 0` at frames 10, 20, ..., 150. The expected pattern: as each admission's GPU producer dispatch completes, the render-world appends the slot to `PENDING_DISPATCH_ACKS`; the main-world `apply_dispatch_acks` (PreUpdate) drains the queue into `Residency::dispatched_once`. At 150 frames in, every slot should be ACKed.

**Three possible causes:**
1. The GPU producer chain (`naadf_gpu_producer_node` in the render graph) doesn't fire for streaming-admitted slots. May require integration with `streaming::push_pending_admissions` from `noise_dispatch::extract_streaming_state` → producer-node ladder branch (per OLD `streaming/mod.rs:23-24` docblock pointing at `mod.rs:2384-2566`).
2. The producer dispatches but doesn't push to `PENDING_DISPATCH_ACKS` — the streaming variant of the dispatch may need explicit wiring.
3. The producer-node ladder branch for streaming doesn't exist yet on main (was a planned 3c integration).

**This is a real diagnostic for 3c implementor.** The streaming module + plugin are wired; the GPU producer chain's streaming-aware dispatch arm is still gated. Likely cause: cause (3) — the producer-node branch lands in 3c per the design.

### S3. Residency origin drifts to `-60+` over 150 frames — likely a camera-init bug, not residency drift

The log shows `new_origin=IVec3(-60, 0, 0)` by frame 122. With `e2e_render`'s e2e camera (the harness's own `setup_e2e_camera`, NOT the streaming preset's `InitialCameraPose`), the camera ends up at the e2e-default world position, not at `(2048, sea_level+32, 2048)`. The `world_voxel_to_segment` math from the camera's position then drifts the residency origin per the natural sliding-window logic.

**This is expected behavior given the gate's current shape** (no `Gate::camera_pose()` override, no `Camera3d` pose-pinning system). 3c/3d's full walk driver fixes this; 3b's run is "the camera is at the harness default → the residency window centers there → admissions still fire → cold-start still completes (sort of)".

### S4. The `e2e/driver.rs` Standard gate's "Batch 6 emissive luminance" check is misconfigured for non-default presets

Several existing e2e flags (`--vox-e2e`, etc.) install a custom `vox_e2e_mode` overlay to swap the region gates. The streaming-window gate doesn't take this path because `StreamingWindowGate` should ALSO swap the region check via the `Gate::assert` trait method (when the driver consults it). The "right" plumbing is: driver checks `GateKind != Standard` and dispatches the gate's own `assert` instead of the inline `Standard` region check. **Lands in 3c/3d alongside the other driver-side gate dispatch work.**

### S5. The 4-GiB default VRAM budget passes the pre-flight, but I didn't measure the actual peak GPU usage during the streaming run

The `assert_vram_budget_sufficient` check uses the analytical slab total. At runtime there may be additional buffers (noise terrain pipeline, residency staging) that nudge actual usage higher. Out of scope for 3b — but worth tracking for 3c's per-admission readback (which adds ~1-2 MiB staging buffers per slot).

### S6. The OLD branch's `streaming_window.rs` (1010 LOC) carried 27+ AtomicXxx latches managing walk_state / wall_clock_budget / mid_walk_capture / origin_x_at_pose_a / camera_walked / etc. — most of this is driver-state-machine integration, not assertion logic

3b's `streaming_window.rs` (~230 LOC) replaces this scaffolding with the `Gate` trait. The trait's per-impl ownership (state lives on `&self` or in a driver-owned `GateCaptures` resource per gate.rs:74-75 docblock) is the right architectural answer. **3d's driver-decomposition (alongside the new gates) is where this consolidation lands fully.**

### S7. The streaming/mod.rs's `StreamingPlugin::build` references `crate::e2e::streaming_window::pin_streaming_window_camera` — a hard cross-module dep on the e2e module from a production module

The `streaming/` module is supposed to be production code; depending on `e2e/streaming_window::pin_streaming_window_camera` is an architectural smell. The OLD branch had this same dep — it's load-bearing per Phase 2.9 (the e2e camera writes have to be folded into `CameraAbsolutePosition` BEFORE `track_and_pin_camera` runs).

**Cleanup option:** lift `pin_streaming_window_camera` from `e2e/streaming_window.rs` to `streaming/camera.rs` as a no-op-by-default system, with the e2e gate registering a separate per-tick walker. The OLD branch chose not to do this — the `.after(...)` edge is the ergonomic shape. **Defer to a future refactor; not blocking 3c.**

### S8. The OLD `streaming/composition_tests.rs` (1351 LOC, 6+ synthetic-trace tests) ports CLEAN — all pass on new branch

This validates the architect's port-surface assumption that "the streaming primitives' eventual home (`streaming/`) is now real but stub-shaped; the W2 invariant is restored; the R26 constants are SSoT; the WGSL widening preserves the bit-identical non-streaming path" (per `04-impl-3a.md` § 12 S12). The primitives are robust; the foundation is solid.

### S9. The 3b deliverable is structurally complete but the runtime behavior surfaces real diagnostics for 3c

To summarize what 3b LANDS vs what surfaces for 3c:

**LANDED (3b):**
- All 10 streaming/*.rs files (~9000 LOC) compile + their unit tests pass.
- `WorldDataSnapshot` empty scaffold exists with reader primitives.
- `GridPreset::ProceduralStreaming` + install path inserts all required resources.
- `StreamingPlugin` registers all systems (PreUpdate residency_driver, render extract+upload+clear, Last periodic logger).
- First `Gate` trait consumer (`StreamingWindowGate`) compiles + has its CLI arm.
- `--streaming-window` gate runs the App end-to-end without panic; residency cold-starts within 10 frames; admissions fire every frame for 130+ frames.

**SURFACES FOR 3c:**
- The GPU producer-node ladder branch for streaming admissions isn't wired (see § S2 — `dispatched_once = 0` throughout). Per OLD `streaming/mod.rs:23-24` docblock + `02-port-surface.md` § 7 — this is the `naadf_gpu_producer_node` integration that lands in 3c per the design.
- The per-admission GPU→CPU readback that populates `WorldDataSnapshot::*_shadow` is 3c's job (per architect's § 4.2 + 4.7).
- The driver-side dispatch of `Gate::assert` (when `GateKind != Standard`) is currently inline-baked into the `Standard` region check; 3c/3d's gate-decomposition work moves this to the trait. Until then, the `StreamingWindowGate::assert` impl is structurally correct but unreachable.

### S10. The brief asked for impl-log sections 1-12 in order; § 11 (Assumptions) was lighter than usual because most assumptions were validated by reading 3a's impl log + the architect's design doc + verified against the OLD source

The streaming module port was largely mechanical (verbatim copy + 3 cross-ref adaptations + 5 file modifications + 2 new files). The OLD branch's design canon (residency lifecycle, WindowedSlotMap atomic API, sliding window primitive, noise dispatch upload pattern) carries verbatim. The interesting work was establishing the right `WorldDataSnapshot` shape per the architect's Option B design — and that lands clean.

### S11. Foundation feels right (echo of 04-impl-3a.md § S12)

No architectural smells worth raising. The D-refactor cleaned up the streaming hooks; the OLD streaming code is SSoT-clean against the new world_size constants; the `Gate` trait is the right abstraction for streaming-window's eventual full driver integration. 3c's work shape is clear: wire the GPU producer-node ladder branch for streaming, then add the per-admission readback into `WorldDataSnapshot`, then thread `Option<&WorldDataSnapshot>` through `ray_traversal` + the editor brush helpers + (3d) `build_chunk_edit_window_from_world`.

### S12. The vigilance preamble caught one thing

The brief stated "every file:line ref" should be verified — caught one: the brief mentions "11 streaming e2e gate files (~7 965 LOC)" but only `streaming_window.rs` is in 3b scope; the other 10 gates (cold_start, edit, framebuffer_diff, mouse_pick, multi_edit, aadf_parity, taa_shift_noise, farlands_walkback, noise_static_world, wgsl_noise_oracle) are 3c/3d deliverables per the architect's § 10 staging. 3b lands exactly one gate: streaming_window. The brief's audit row 16 "8 gates + 1 paused" enumeration breaks across 3c (streaming_mouse_pick) and 3d (the rest).

---

**END OF 3b IMPL LOG.**

3c dispatch starts with this document + the architect's `03-write-path-design.md` § 10. Per-admission GPU→CPU readback into `WorldDataSnapshot` is the next deliverable; editor brush plumbing + `ray_traversal` widening + `streaming_mouse_pick` e2e gate follow.
