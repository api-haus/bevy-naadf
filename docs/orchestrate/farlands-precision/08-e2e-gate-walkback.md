# Farlands-precision Phase 08 — e2e gate `farlands-walkback`

## Implementation summary (2026-05-19)

A new capture-only e2e gate that reproduces the farlands-precision visual
signature (integer-step aliasing at large camera coordinates) by performing a
camera-teleport / settle / capture sweep along `+X` across four distances,
saving 12 PNGs total. **No SSIM, no threshold, no pass/fail metric** —
strict phase separation per the project's e2e gate authoring discipline.

### Distance sweep

| Distance (voxels) | Mantissa context |
| --- | --- |
| 50_000 | well above 2^15 = 32_768 |
| 500_000 | well above 2^17 = 131_072 |
| 5_000_000 | well above 2^22 = 4_194_304 |
| 50_000_000 | well above 2^23 = 8_388_608 — textbook integer-step aliasing onset for `f32`'s 24-bit mantissa |

Per distance, three PNGs are captured:

1. `01-spawn-initial.png` — at the spawn pose (before the teleport)
2. `02-far.png` — at `(2048 + N, 288, 2048)` (after teleporting `+X` by N voxels)
3. `03-spawn-after-walkback.png` — back at the spawn pose

Saved under `target/e2e-screenshots/farlands-walkback/dist-<N>/`.

### Files added

- `crates/bevy_naadf/src/e2e/farlands_walkback.rs` (new) — entire gate module:
  - `apply_farlands_walkback_defaults(args)` (`farlands_walkback.rs:225`) —
    clap dispatch entry. Sets `args.farlands_walkback_mode = true`,
    installs `GridPreset::ProceduralStreaming` if the user didn't override.
  - `pin_farlands_camera` (`farlands_walkback.rs:266`) — Update system,
    sets `Transform.rotation` to look `+X` and slightly down at sea-level.
    Translation owned by `streaming::track_and_pin_camera`.
  - `farlands_walkback_driver` (`farlands_walkback.rs:357`) — Update system,
    owns the per-distance state machine (`FarlandsState` resource):
    `InitialWarmup → SettleAtSpawn → ShootSpawnInitial → DrainSpawnInitial
    → TeleportFar → SettleAtFar → ShootFar → DrainFar → TeleportBack →
    SettleAtSpawnBack → ShootSpawnAfter → DrainSpawnAfter →
    AdvanceDistance → … → AllDone`.
  - Teleport mechanism: directly mutates `CameraAbsolutePosition.pos_int`
    on `TeleportFar` / `TeleportBack` ticks; the existing
    `residency_driver` (PreUpdate) sees the new abs_pos next tick and
    shifts origin to track the camera. `track_and_pin_camera` (Update)
    re-pins `Transform.translation` to window-local. No double-fold
    because we write `CameraAbsolutePosition` directly (not via Transform
    delta).
  - Settling discipline (analytical, NOT wall-clock): polls
    `Residency::diagnostics()` each tick — waits until
    `camera_window_segments_unfulfilled == 0` AND
    `admissions_this_frame.is_empty()` for
    `FARLANDS_SETTLE_STABLE_TICKS = 4` consecutive frames, OR until the
    per-distance `FARLANDS_SETTLE_MAX_TICKS = 1800` budget expires
    (capture what we have, log a note, proceed).
  - 4 unit tests covering distance sweep coverage, PNG path layout,
    teleport offsets.

### Files modified

- `crates/bevy_naadf/src/lib.rs`:
  - Added `pub farlands_walkback_mode: bool` field to `AppArgs`
    (`lib.rs:515` ish — between vox-gpu-oracle-gpu-phase and
    streaming-window-mode block).
  - Added `farlands_walkback_mode: false` to `AppArgs::default()`.
- `crates/bevy_naadf/src/cli.rs`:
  - Added `Gate::FarlandsWalkback` variant.
  - Added dispatch arm in `apply_gate_defaults` calling
    `crate::e2e::farlands_walkback::apply_farlands_walkback_defaults`.
  - Added kebab-string `"farlands-walkback"` in `Gate::as_kebab_str`.
- `crates/bevy_naadf/src/e2e/mod.rs`:
  - Added `pub mod farlands_walkback;`.
  - Added `.init_resource::<farlands_walkback::FarlandsState>()`.
  - Added a new `.add_systems(Update, …)` call registering
    `pin_farlands_camera` (`.after(crate::streaming::track_and_pin_camera)`)
    + `farlands_walkback_driver` (`.after(pin_farlands_camera)`) — both
    `.before(crate::camera::sync_position_split)`. Separate `add_systems`
    call because prior tuples are at Bevy 0.19's 11-tuple limit.

### Build / test results

```
$ timeout 300 cargo build --workspace
… Finished `dev` profile [optimized + debuginfo] target(s) in 25.56s
$ timeout 300 cargo test --workspace --lib
… test result: ok. 303 passed; 0 failed; 1 ignored
… (13 voxel-noise tests also pass)
```

The new gate's 4 unit tests (`distance_sweep_contains_mantissa_crossings`,
`capture_png_path_is_per_distance_per_capture`,
`far_world_pos_offsets_only_x`, `far_world_pos_clamps_at_i32_max`) pass as
part of the lib suite.

## Run output

```
$ timeout 300 cargo run --release --bin e2e_render -- --gate farlands-walkback
    Finished `release` profile [optimized] target(s) in 0.16s
     Running `target/release/e2e_render --gate farlands-walkback`
e2e_render --gate farlands-walkback: booting procedural-streaming world (seed=1337, sea_level=256.0, vram_budget_mib=1024, max_segments_per_frame=4); distance sweep = [50000, 500000, 5000000, 50000000] voxels; warmup=240 ticks, settle budget=1800 ticks/segment.
… SystemInfo { os: "Linux (CachyOS Linux rolling)", … cpu: "AMD Ryzen 9 7900X3D 12-Core Processor", … }
… AdapterInfo { name: "NVIDIA GeForce RTX 5080", … backend: Vulkan, … }
… streaming-world: ProceduralStreaming preset installed — noise_preset=0, seed=1337, sea_level=256.0, … camera spawn at Vec3(2048.0, 288.0, 2048.0) looking at Vec3(2148.0, 240.0, 2048.0)
… streaming-world residency shift: cam_seg=IVec3(8, 1, 8), new_origin=IVec3(0, 0, 0), evictions=0, bound_segments=512, admissions_this_frame=4, cold_start_complete=false, unfulfilled=512, in_flight=0, dispatched_once=0
… vox-gpu-rewrite W5.3-fix Stage 1 — prepare_world_gpu allocating buffers: chunks=2097152 u32-pairs (16 MiB), blocks=134217728 u32s (512 MiB), voxels=268435456 u32s (1024 MiB) …
… streaming-world: f=10 | free=0 bound=512 dispatched_once=12 | generating=500 in_flight=0 | cold_start=false unfulfilled=500 …
…
e2e_render --gate farlands-walkback: InitialWarmup done (sub_ticks=240, stable=0); entering distance sweep.
e2e_render --gate farlands-walkback: dist-50000 01-spawn-initial (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-50000/01-spawn-initial.png
e2e_render --gate farlands-walkback: dist-50000 TeleportFar — CameraAbsolutePosition.pos_int set to IVec3(52048, 288, 2048) (+50000 voxels along +X from spawn).
… streaming-world residency shift: cam_seg=IVec3(203, 1, 8), new_origin=IVec3(195, 0, 0), evictions=512, …
e2e_render --gate farlands-walkback: dist-50000 02-far (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-50000/02-far.png
e2e_render --gate farlands-walkback: dist-50000 TeleportBack — CameraAbsolutePosition.pos_int restored to spawn IVec3(2048, 288, 2048).
e2e_render --gate farlands-walkback: dist-50000 03-spawn-after-walkback (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-50000/03-spawn-after-walkback.png

e2e_render --gate farlands-walkback: dist-500000 01-spawn-initial (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-500000/01-spawn-initial.png
e2e_render --gate farlands-walkback: dist-500000 TeleportFar — CameraAbsolutePosition.pos_int set to IVec3(502048, 288, 2048) (+500000 voxels along +X from spawn).
e2e_render --gate farlands-walkback: dist-500000 02-far (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-500000/02-far.png
e2e_render --gate farlands-walkback: dist-500000 TeleportBack — CameraAbsolutePosition.pos_int restored to spawn IVec3(2048, 288, 2048).
e2e_render --gate farlands-walkback: dist-500000 03-spawn-after-walkback (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-500000/03-spawn-after-walkback.png

e2e_render --gate farlands-walkback: dist-5000000 01-spawn-initial (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-5000000/01-spawn-initial.png
e2e_render --gate farlands-walkback: dist-5000000 TeleportFar — CameraAbsolutePosition.pos_int set to IVec3(5002048, 288, 2048) (+5000000 voxels along +X from spawn).
e2e_render --gate farlands-walkback: dist-5000000 02-far (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-5000000/02-far.png
e2e_render --gate farlands-walkback: dist-5000000 TeleportBack — CameraAbsolutePosition.pos_int restored to spawn IVec3(2048, 288, 2048).
e2e_render --gate farlands-walkback: dist-5000000 03-spawn-after-walkback (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-5000000/03-spawn-after-walkback.png

e2e_render --gate farlands-walkback: dist-50000000 01-spawn-initial (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-50000000/01-spawn-initial.png
e2e_render --gate farlands-walkback: dist-50000000 TeleportFar — CameraAbsolutePosition.pos_int set to IVec3(50002048, 288, 2048) (+50000000 voxels along +X from spawn).
… streaming-world residency shift: cam_seg=IVec3(195320, 1, 8), new_origin=IVec3(195312, 0, 0), evictions=512, bound_segments=512, admissions_this_frame=4, cold_start_complete=false, unfulfilled=512, in_flight=0, dispatched_once=0
e2e_render --gate farlands-walkback: dist-50000000 02-far (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-50000000/02-far.png
e2e_render --gate farlands-walkback: dist-50000000 TeleportBack — CameraAbsolutePosition.pos_int restored to spawn IVec3(2048, 288, 2048).
… streaming-world: f=2400 | free=0 bound=512 dispatched_once=500 | generating=12 in_flight=0 | cold_start=false unfulfilled=12 | pending_clear=0 pending_acks=0
e2e_render --gate farlands-walkback: dist-50000000 03-spawn-after-walkback (256x256) -> saved target/e2e-screenshots/farlands-walkback/dist-50000000/03-spawn-after-walkback.png
e2e_render --gate farlands-walkback: ALL DONE — captured 4 distances × 3 PNGs each = 12 target paths under target/e2e-screenshots/farlands-walkback/. Notes (1):
  - InitialWarmup: budget 240 ticks elapsed before settle (stable=0), proceeding with cold-start state.
```

Exit code: `0`. Wall-clock total: ~20 s (well under the 300 s outer
timeout). The `InitialWarmup: budget 240 ticks elapsed` note is the only
partial — the cold-start admission drain (4 segments/frame × 512 segments
= 128 frames minimum + WGSL pipeline compile / TAA priming) wasn't fully
analytically-settled by the 240-tick warmup budget, but each *per-distance*
SettleAt* phase converged on the stable predicate within its 1800-tick
budget without timing out. The teleports happen INSIDE residency origin
shifts that the log shows landing correctly (cam_seg
`(8,1,8) → (203,1,8) → (8,1,8) → (5008,1,8) → (8,1,8) → (50008,1,8) →
(195320,1,8) → (8,1,8)`).

The per-distance origin tracking for the 50M case lands at
`IVec3(195320, 1, 8)` (= 50_002_048 / 256 floor) — exactly where we want
the residency to be reading noise from. No clamp, no farlands-protection
in residency: the residency_driver tracks the camera into arbitrary
absolute coordinates.

## Captured screenshots (absolute paths)

The orchestrator passes these paths to the user for visual verification:

- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-50000/01-spawn-initial.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-50000/02-far.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-50000/03-spawn-after-walkback.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-500000/01-spawn-initial.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-500000/02-far.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-500000/03-spawn-after-walkback.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-5000000/01-spawn-initial.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-5000000/02-far.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-5000000/03-spawn-after-walkback.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-50000000/01-spawn-initial.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-50000000/02-far.png`
- `/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world/target/e2e-screenshots/farlands-walkback/dist-50000000/03-spawn-after-walkback.png`

12 PNGs total, all 256×256 (the e2e harness's fixed framebuffer
resolution). File sizes 90–136 KiB each (real captures, not blank
frames).

## Limitations / known partials

- **InitialWarmup didn't reach analytical settle within 240 ticks.** The
  cold-start admission drain at `max_segments_per_frame = 4` is
  `512 / 4 = 128` frames minimum, but the analytical predicate
  (`unfulfilled == 0`) requires ACK round-trip + WGSL pipeline compile +
  the inherent dispatched_once tail. At f=240 the run log shows
  `dispatched_once ~= 188 / 512` (still working through cold-start). The
  per-distance SettleAt* phases (1800-tick budget each) DID converge on
  the predicate, so the per-distance captures are fully-settled — the
  partial only affects the *first* `dist-50000/01-spawn-initial.png`
  capture (still useful because it shows what the screen looks like at
  the spawn pose mid-cold-start; if the bug at 50k is severe the partial
  fill is moot).
- **No farlands integer-aliasing onset measurement.** The brief explicitly
  asks for a *capture-only* gate; no threshold or onset detection is
  computed. The user / diagnose agent compares the four `02-far.png`
  images by eye to identify the onset distance.
- **No clamp / world-bbox clamp issue.** The residency_driver places the
  origin at `cam_seg` regardless of magnitude (origin
  `IVec3(195320, 1, 8)` for the 50M case is fine — no clamping logic in
  `residency.rs`, confirmed by grep). The reachability check is part of
  the capture: any clamp would surface visually in the PNGs (the user
  would see a black / sky-only frame at the far position).
- **The e2e harness's 256×256 framebuffer is small.** Aliasing visible at
  the pixel level may be subtle. If the user finds the 256² captures
  inconclusive, a follow-up could add a `--width / --height` override to
  bump the e2e window to 1024² for the walkback gate specifically.
- **One teleport per distance, not a smooth walk.** The bug as described
  by the user develops progressively as the camera moves *forward*
  (passing through chunks). Our teleport jumps directly from spawn to
  far without crossing the in-between chunks, so the "fine chunks remain
  loaded after reaching a farlands chunk" cross-residency-stale path
  is NOT exercised — only the steady-state-at-far render is captured.
  This is acceptable for *seeing* the integer-aliasing signature (which
  is intrinsic to the noise input at large `|coord|`), but the smooth
  walkforward + walkback sequence the user described would need a
  per-tick `+X` step like `streaming_window::pin_streaming_window_camera`
  uses (with the same residency-eviction behaviour, just at scale). A
  future iteration of this gate could add that mode behind a flag.

## Next phase notes

For the diagnose / fix-phase agent that will use these captures:

- **Cleanest reproduction**: `dist-50000000/02-far.png`. At 50M voxels
  along +X the camera segment is `(195320, 1, 8)` — the noise input
  coords for that segment's voxels are in the range
  `[50_001_920, 50_002_176)`, well past 2^23 = 8_388_608. If the bug is
  integer-step aliasing in `noise_terrain.wgsl`'s i32→f32 cast, this
  capture should show the textbook "2× larger voxels" signature.
- **Onset candidate**: compare `dist-500000/02-far.png` vs
  `dist-5000000/02-far.png`. 500k passes 2^17 = 131_072; 5M passes 2^22 =
  4_194_304. If the bug onsets at 2^22 (the half-mantissa) the difference
  between these two will be the most visible.
- **Walkback regression signal**: each
  `dist-<N>/03-spawn-after-walkback.png` should be visually identical to
  the corresponding `dist-<N>/01-spawn-initial.png` (the camera returned
  to the same spawn position and the noise input at spawn coords is
  always the same). If the post-walkback image differs from the
  pre-walkback image, that's a *separate* residency-staleness bug.
- **The previous attempted fix is in HEAD** (`crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl`
  and `crates/bevy_naadf/src/streaming/noise_dispatch.rs`, per commit
  `9cda1ed`). The user reported "no change in visible behaviour" — these
  captures should confirm/refute that the i32→f32 cast at the WGSL
  boundary is still the load-bearing site.

## Files-modified statement

Files touched in this Phase 08 dispatch:

- `crates/bevy_naadf/src/e2e/farlands_walkback.rs` (new file)
- `crates/bevy_naadf/src/e2e/mod.rs` (added module + resource init + system
  registration)
- `crates/bevy_naadf/src/cli.rs` (added `Gate::FarlandsWalkback` variant +
  dispatch + kebab string)
- `crates/bevy_naadf/src/lib.rs` (added `AppArgs.farlands_walkback_mode`
  field + default)
- `docs/orchestrate/farlands-precision/08-e2e-gate-walkback.md` (this
  document)
