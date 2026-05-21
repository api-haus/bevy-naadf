# Phase 3h-gate — symptom-2 e2e gate authoring

## Phase 3h-gate — symptom-2 e2e gate authoring (2026-05-21)

This dispatch authored an `e2e_render` gate that captures **symptom 2** of the
`streaming-v2` orchestration programmatically — the user's live-visual report
(verbatim): *"the streaming however is broken - every reposition the world
moves forward."* It does **not** apply the symptom-2 fix (that is a separate
downstream dispatch). It captures the **pre-fix artefact** and reduces it to an
analytical metric. The architect's `04-impl-3h-design.md` § 1 traced the
symptom; this gate is bound to that traced mechanism.

### The gate as built

**New CLI mode:** `cargo run --bin e2e_render -- --streaming-window-shift`

**Files touched:**

- `crates/bevy_naadf/src/e2e/streaming_window_shift.rs` — **new file.** The gate
  module: `StreamingWindowShiftGate` (`Gate` trait impl), the forced-shift
  `Update` system `drive_streaming_window_shift`, the analytical assertion
  `assert_streaming_window_shift`, the `StreamingWindowShiftState` driver-owned
  capture stash resource, the defaults overlay + `run_streaming_window_shift`
  entry point, the PNG-save helper, and the metric/origin latches.
- `crates/bevy_naadf/src/e2e/mod.rs` — registered the module (`pub mod
  streaming_window_shift;`); `init_resource::<StreamingWindowShiftState>()`;
  added `drive_streaming_window_shift` as an `Update` system
  `.after(driver::e2e_driver).before(crate::streaming::track_and_pin_camera)`.
- `crates/bevy_naadf/src/e2e/gate.rs` — added `GateKind::StreamingWindowShift`.
- `crates/bevy_naadf/src/e2e/driver.rs` — added 8 new `E2ePhase` variants
  (`StreamingWindowShiftWarmup` / `ShootA` / `DrainA` / `DoShift` /
  `WaitPostShift` / `ShootB` / `DrainB` / `Assert`); a dedicated driver
  fast-path route-in on the `streaming_window_shift_mode` flag; the 8 phase
  arms driving warmup → capture A → forced shift → settle → capture B →
  assert. Also added the `LateGateStates` `SystemParam` bundle struct — see
  *Side notes* below for why.
- `crates/bevy_naadf/src/app_args.rs` — added `streaming_window_shift_mode:
  bool` field + `false` default.
- `crates/bevy_naadf/src/bin/e2e_render.rs` — added the `--streaming-window-shift`
  arg → `BootCommand::NamedGate { gate: GateKind::StreamingWindowShift, run:
  run_streaming_window_shift }` dispatch entry in `parse_gate_command`.

**Reused (not rebuilt):** the `Gate` trait (`e2e/gate.rs`), the driver state
machine + `shoot_primary_window` readback + `Framebuffer` capture/PNG/Δ helpers,
the `StreamingMousePickGate`'s before/after-capture-pair gate shape, the
production `Residency` / `WindowedSlotMap::set_origin` / `CameraAbsolutePosition`
streaming API, and the streaming preset install path
(`apply_streaming_window_defaults` → `GridPreset::ProceduralStreaming`).

### The capture mechanism — and why it isolates the artefact from camera parallax

The gate boots the **actual main `App`** (`run_e2e_render_with_args`, same
`build_app` / same systems as `cargo run --bin bevy-naadf`) on the streaming
preset, then takes **two framebuffer captures**:

- **Capture A** — at the boot residency origin.
- **Capture B** — after a forced window-origin `set_origin` shift, at the
  **identical absolute camera world position** as capture A.

The decisive design choice — and the answer to the brief's "must isolate the
artefact from camera parallax" requirement: **the camera's
`CameraAbsolutePosition` is never moved between the two captures.** Both
captures are taken with the camera at the exact same absolute world position.
The *only* thing that changes between A and B is the residency window origin:

1. After warmup + capture A, the gate's `drive_streaming_window_shift` `Update`
   system calls `WindowedSlotMap::set_origin` **directly** on the live
   `Residency` resource, advancing the origin by `+1` segment in X. This is the
   real production primitive (`residency.rs` Pass 1 calls the identical
   `set_origin` with the identical eviction-callback shape) — the gate just
   invokes it on demand instead of waiting for a camera-segment crossing.
2. The camera's `CameraAbsolutePosition` is left untouched. The production
   `track_and_pin_camera` system (which runs every `Update`) re-pins the camera
   `Transform` to *window-local* coordinates for the new origin — that
   window-local re-pin is the legitimate, expected consequence of an origin
   shift, and the renderer consuming it is exactly the path that makes the
   symptom-2 artefact appear.
3. The gate also pins `residency.last_camera_seg` to the camera's current
   (unchanged) world segment so the production `residency_driver` sees
   `do_shift == false` on its next tick and leaves the forced origin in place
   — without this, `residency_driver` would re-center the origin on the very
   next frame (the camera never moved, so it would recompute
   `target_origin_for_camera_seg(boot_seg) = (0,0,0)`).

**Why this isolates the artefact:** because the camera's absolute world
position is byte-identical across A and B, and the world is fixed in world
space, a *correctly-addressed* renderer **must produce the same frame** for A
and B — the origin shift is a purely internal re-addressing that a correct
`window_indirection` layer compensates for. Therefore **any non-trivial pixel
difference between A and B is 100% attributable to the window-origin shift,
with a zero camera-parallax component.** A naive "camera walks, capture
before/after" comparison would conflate the spurious world-translation with
legitimate camera-motion parallax (a before/after delta then mixes the two and
is not attributable to the origin shift) — driving `set_origin` directly while
holding the camera fixed eliminates that conflation entirely. The brief for
this dispatch explicitly permitted driving `set_origin` directly; it is the
choice that makes the isolation airtight.

This matches the architect's § 1.4 traced mechanism: under the symptom-2 bug
the renderer indexes `chunks[]` by a window-local-derived `chunk_pos` against a
flat full-world layout, so on a window-origin shift it re-addresses the
already-resident terrain one segment over — "the resident terrain visually
slides by exactly one segment per origin advance while the buffer content stays
physically put." The gate's two captures expose precisely that: same camera,
shifted origin, terrain re-addressed.

### The analytical metric

The gate reduces the artefact to a number, printed to stdout: the **mean
per-pixel RGB delta** between capture A and capture B, computed over the full
frame and over a central 30%×30% rect. A correctly-addressed renderer drives
this toward ~0 (only TAA / GI temporal jitter survives on otherwise-identical
frames); the symptom-2 bug drives it large (visible terrain translation).

The `STREAMING_WINDOW_SHIFT_DELTA_FLOOR = 8.0` constant is a **PROVISIONAL,
UNCALIBRATED placeholder** — clearly marked as such in the code and in the
stdout. This dispatch does NOT calibrate a pass/fail threshold; the gate is a
**capture harness** that reports the raw metric and exits 0. The threshold is
calibrated in the downstream fix dispatch against the user-confirmed pre-fix
captures.

### Window-origin `set_origin` shift confirmation

The shift fired and did real work. From the run's verbatim stdout:

```
e2e_render --streaming-window-shift: forced WindowedSlotMap::set_origin — origin IVec3(0, 0, 0) -> IVec3(1, 0, 0) (advanced +1 segment(s) in X); 32 slot eviction(s); camera CameraAbsolutePosition left untouched (camera stays at the identical absolute world pose for capture B).
...
e2e_render --streaming-window-shift: set_origin shift FIRED — origin X 0 -> 1, origin Z 0 -> 0, evictions=32
```

- **Origin before:** `IVec3(0, 0, 0)` (boot — the preset cold-starts at world
  centre; `residency_driver`'s first tick logs `new_origin=IVec3(0, 0, 0)`).
- **Origin after:** `IVec3(1, 0, 0)` (advanced `+1` segment in X = 256 voxels).
- **Evictions:** 32 slots — the X=0 column of the 16×2×16 window
  (`1·2·16 = 32`) fell out of the new window and was evicted, confirming the
  shift was a genuine window slide, not a no-op.

### Captured screenshots (absolute paths — one PNG per captured frame)

```
/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/target/e2e-screenshots/streaming-window-shift/streaming_window_shift_frame_a.png
/mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-v2/target/e2e-screenshots/streaming-window-shift/streaming_window_shift_frame_b.png
```

`frame_a` = capture A (boot origin); `frame_b` = capture B (origin advanced
`+1` segment in X, **identical absolute camera pose**). Both are 256×256 and
show real streamed voxel terrain. Visual inspection: the two frames show
clearly different terrain even though the camera's absolute world position was
held identical — the world translated under the origin shift.

### Pre-fix run — verbatim stdout (key lines) + raw metric

```
e2e_render --streaming-window-shift: capture A (boot origin) 256x256
e2e_render --streaming-window-shift: screenshot saved to target/e2e-screenshots/streaming-window-shift/streaming_window_shift_frame_a.png
e2e_render --streaming-window-shift: forced WindowedSlotMap::set_origin — origin IVec3(0, 0, 0) -> IVec3(1, 0, 0) (advanced +1 segment(s) in X); 32 slot eviction(s); camera CameraAbsolutePosition left untouched (camera stays at the identical absolute world pose for capture B).
e2e_render --streaming-window-shift: capture B (origin advanced +1 segment X, identical absolute camera pose) 256x256
e2e_render --streaming-window-shift: screenshot saved to target/e2e-screenshots/streaming-window-shift/streaming_window_shift_frame_b.png
e2e_render --streaming-window-shift: set_origin shift FIRED — origin X 0 -> 1, origin Z 0 -> 0, evictions=32
e2e_render --streaming-window-shift: ANALYTICAL METRIC — A->B mean per-pixel RGB Δ: full-frame=56.070, central-rect=(89,89,166,166) frac=(0.35,0.35,0.65,0.65) Δ=59.378
e2e_render --streaming-window-shift: PROVISIONAL verdict (placeholder floor 8.0, UNCALIBRATED — not load-bearing): central-rect Δ 59.378 >= floor — artefact provisionally PRESENT (capture A and B differ above the placeholder floor — consistent with symptom 2 pre-fix)
e2e_render: streaming-window-shift gate — pre-fix capture run complete. This gate is a capture harness for symptom 2 ("every reposition the world moves forward"); it reports the raw analytical metric and exits 0. The threshold is a PROVISIONAL uncalibrated placeholder and is calibrated downstream against the user-confirmed captures.
```

**Raw pre-fix analytical metric:**

| metric | value |
|---|---|
| full-frame mean per-pixel RGB Δ (A→B) | **56.070** |
| central-rect (30%×30%, px 89,89→166,166) mean per-pixel RGB Δ (A→B) | **59.378** |

Both deltas are very large — far above any TAA/GI temporal-jitter noise floor
(unedited streaming terrain settles to ~0–3 per-pixel Δ). With the camera's
absolute world pose held identical across the two captures, this Δ is
attributable purely to the `set_origin` shift — i.e. it is the symptom-2
"world moves forward" artefact, captured in isolation. **This is a pre-fix
data point only — the threshold is uncalibrated and the verdict is not
load-bearing; the user visually confirms the captures before the gate is
treated as analytically valid.**

### Verification

- `cargo build --workspace` — **clean** (`Finished dev profile ... in 30.54s`,
  zero errors/warnings).
- `cargo run --bin e2e_render -- --streaming-window-shift` — ran **once**
  (wrapped in `timeout 200s`); completed well within budget; output verbatim
  above. Both PNGs written.
- `cargo run --bin e2e_render -- baseline` — ran (wrapped in `timeout 200s`);
  **PASS** — `e2e_render: PASS (batch 6) — 96 warmup + 48 camera-motion + 1
  settle frames ...`. The new gate code did not break the existing baseline
  gate.
- `cargo run --bin bevy-naadf` — NOT run (proves nothing per project
  `CLAUDE.md`).
- The gate was run **once**; no rebuild→rerun loop.

## Side notes / observations / complaints

- **`e2e_driver`'s `SystemParam` count hit Bevy's 16-tuple cap.** Adding the
  `StreamingWindowShiftState` `ResMut` made `e2e_driver` a 17-param system;
  Bevy's `SystemParam` tuple impls only go to 16, and the failure mode is
  *not* a clear "too many params" error — it surfaces as a misleading `the
  trait IntoSystemSet is not implemented for fn item {e2e_driver}` on the
  *unrelated* `.after(driver::e2e_driver)` call sites. I fixed it cleanly by
  bundling the three single-capture/capture-pair gate states (`vox_gpu_oracle`,
  `vox_web_parity`, `streaming_window_shift`) into a `LateGateStates`
  `SystemParam` struct. **`e2e_driver` is at the structural ceiling** — the
  next gate that needs a driver-owned state resource will hit this again. The
  honest fix is a `GateStates` `SystemParam` bundling *all* the per-gate state
  resources (`resize_test`, `oasis`, `small_edit`, `small_edit_repro`, + the
  three already bundled). I did the minimal bundle to stay in scope; flag it
  for a future cleanup phase.

- **The `e2e_driver` state machine is a 40-plus-variant `E2ePhase` enum with a
  ~1000-line `match`.** Every new gate bolts on 6–8 phases + a fast-path
  route-in + a `match` arm block. This is the exact "each gate locally
  defensible, the seams accumulating" shape the `gate.rs` module doc says the
  `Gate` trait was *introduced to absorb* (D6 step 2/3 of the
  codebase-tightening refactor). The `Gate` trait exists but the driver
  decomposition that was meant to consume it (D6 step 3/4) never landed — so
  every gate still hand-writes its phase arms. The `Gate` trait's
  `frame_budget()` / `camera_pose()` / `apply_edit()` / `capture_filenames()`
  methods are *implemented* by `StreamingWindowShiftGate` but the driver only
  calls `assert()` — the rest is dead surface. This gate followed the existing
  pattern (mirrored `streaming_mouse_pick` / `oasis`) rather than fight it, but
  the driver is genuinely rotting and a `/refactor` toward a generic
  `Gate`-driven phase loop would pay for itself within two more gates.

- **The capture mechanism is robust, not fragile — but it depends on one
  production invariant.** The isolation hinges on `track_and_pin_camera`
  keeping the renderer camera window-local (it re-derives `Transform` from
  `CameraAbsolutePosition` each tick). If a future change made the renderer
  camera world-absolute, holding `CameraAbsolutePosition` fixed across the
  shift would no longer hold the *renderer's* input fixed and the isolation
  would weaken. This is the same invariant the architect's design § 1.5 +
  "Assumptions made" already flagged as load-bearing — the gate inherits that
  dependency, it does not introduce a new one. I consider the mechanism sound;
  I do not suspect it cannot cleanly isolate the artefact.

- **The post-shift `unfulfilled=32` is expected, not a second artefact.** After
  the `+1` X shift, the new origin's window includes a segment column at
  world-X=16 that does not exist (`WORLD_SIZE_IN_SEGMENTS.x = 16`, valid
  segments are X∈[0,16)), so 32 window slots are permanently unfulfilled (the
  streaming diagnostics log `free=32 bound=480 ... unfulfilled=32` steady from
  f=210 on). The camera looks `+X` from world-segment 8; the off-world column
  is at the far `+X` edge of the window and does not project onto the
  centre-rect the metric samples — so it does not contaminate the central-rect
  Δ. Worth noting for the downstream fix dispatch: a `+1` X shift on this
  whole-world window genuinely slides part of the window off-world, which is
  correct behaviour and not a bug — the gate captures the *re-addressing*
  artefact on the still-resident terrain, which is the symptom-2 mechanism.

- **The metric is huge (Δ ≈ 56–59) — the artefact is unambiguous, not
  marginal.** That is good news for downstream threshold calibration: the
  pre-fix signal has a wide margin over the noise floor, so a post-fix
  threshold anywhere in, say, the ~5–10 range would cleanly separate fixed
  from broken. But this is a *pre-fix observation only* — I am explicitly not
  proposing a post-fix expectation or a calibrated threshold; that is the
  downstream dispatch's job, after the user has visually confirmed the
  captures.

- **Capture B is at a post-cold-start, post-shift settled state** (200 warmup
  frames to cold-start complete at f=132, then 200 post-shift wait frames). The
  streaming diagnostics show `generating=0 pending_clear=0 pending_acks=0`
  steady well before capture B, so capture B is not contaminated by
  mid-refill holes — the Δ is the addressing artefact, not a transient
  producer-refill artefact. The frame budgets are generous on purpose; the run
  still completed comfortably inside `timeout 200s`.
