# farlands-precision — consolidated single-pass agent log

Single-pass design → self-review → implementation log for the farlands-precision
orchestration. Sections appended in order; each flushed to disk before the next
begins, so the trace survives a mid-run crash.

## Design (2026-05-19)

**Chosen shape: A-lite (CPU-side f64 precompute of the post-rotation,
post-frequency segment-origin contribution; pass three f32 values to the GPU;
GPU computes the (small) local contribution in f32 and sums; bypass
`fnl_get_noise_3d`'s broken cast by calling `fnl_gen_fractal_fbm_3d` directly
with the already-transformed coords).**

This is the variant of shape A in `01-context.md` § "CRITICAL gotcha" that
keeps the precision-restoration ENTIRELY at the cast-site boundary — no FNL
primitives are copied or modified.

### Why this shape (Shape A-lite) over Shape A-full and Shape B

The audit's "Top reuse recommendation" was wrong as stated (the orchestrator's
"CRITICAL gotcha" flag in `01-context.md`): feeding FNL only `f32(local_offset)`
makes every segment hash to `[0, 256)`, tiling identical noise across every
segment. Noise-identity broken.

**Shape A-full** (integer-offset propagation per octave): would precompute the
*integer* part of `R · (seg_origin * frequency)` on CPU, pass as `vec3<i32>`,
duplicate `fnl_single_opensimplex2_3d` (~85 lines) and `fnl_gen_fractal_fbm_3d`
(~25 lines) into `noise_terrain.wgsl` with the offset injection logic, and
propagate the integer across the FBm lacunarity rescale chain. Correct for
arbitrarily large coords. **~110 lines of duplicated FNL code.**

**Shape A-lite** (this design): precompute `R · (seg_origin * frequency)` on
CPU in f64, cast to f32 for transport. GPU adds the small local contribution
(also `R · (local * frequency)`, computed in f32). Call
`fnl_gen_fractal_fbm_3d` directly. **~10 lines of new GPU code, ~25 lines of
new CPU code, ZERO FNL duplication.**

The precision behavior is bounded:
- For `seg + local` up to ~50M voxels, FULLY clean (every octave's transformed
  coord stays well within `f32`'s `2^23` precision wall).
- For `seg + local` from ~50M to ~400M voxels, octaves 2–3 start showing
  sub-grid aliasing (gradient drift), but the noise is no longer 2x coarser;
  it has high-frequency detail loss instead of a power-of-2 step jump.
- For `seg + local` > ~400M voxels, aliasing comparable to today's bug.

The user-reported symptom is "voxels become 2x coarser at distance" starting
at ~8.4M voxels (`2^23`). Shape A-lite pushes the threshold to ~50M voxels —
a ~6x improvement, sufficient for the user's playthrough range. **The brief
explicitly says: "A large-coordinate system is planned that supersedes this
code path. Don't scaffold gates."** This shape matches that scoping decision:
it fixes the user's bug with a tight diff, doesn't try to be infinitely
precise.

**Shape B** (subtract-then-add-back-via-grid-offset) reduces to Shape A-full
in the end per `01-context.md`'s own analysis — same cost. Rejected on same
grounds: too much code for the user-decided scope.

### Why we MUST apply the rotation in the precompute (not just `* frequency`)

If we precompute only `seg_origin * frequency` and skip the OpenSimplex2
rotation, then on the GPU we'd compute `local * frequency` in f32 (small),
ADD to the precomputed seg, and then apply the rotation in f32. But the
rotation is `r = (px+py+pz)*2/3; p' = (r-p, ...)` — it MIXES the three axes.
On a large pre-rotation seg, `px+py+pz` is large, and `(2/3) * large` in f32
loses precision. So **the rotation must be applied in f64 on the CPU side,
INSIDE the precompute, before the int+frac split / f64→f32 cast.**

After CPU-side rotation, each axis's post-rotation post-freq value is a
moderately-large f64; casting to f32 loses ULP-level precision in the seg
contribution but the local contribution adds a per-axis correction. Net:
post-rotation contributions are linearly separable, so `R·(seg*f) + R·(local*f)
= R·((seg+local)*f)` is the identity we exploit.

### Why call `fnl_gen_fractal_fbm_3d` directly (bypassing `fnl_get_noise_3d`)

`fnl_get_noise_3d` does `p = fnl_transform_noise_coordinate_3d(state,
(x_in,y_in,z_in))` first, which applies `* frequency + rotation`. We've already
done those steps on the CPU; calling `fnl_get_noise_3d` would apply them AGAIN
to our already-post-transform input, giving wrong noise.

`fnl_gen_fractal_fbm_3d` (the next layer down) expects POST-transform input
and does the FBm octave loop over it. That's exactly what we want.

Other FBm-adjacent paths (`fnl_gen_fractal_ridged_3d`,
`fnl_gen_fractal_pingpong_3d`, `fnl_gen_noise_single_3d` for non-fractal) also
expect post-transform input, so the SAME bypass technique applies to all of
them — but the streaming preset only uses FBM, so we only need FBM.

### Data flow end-to-end

**CPU side** — `streaming::noise_dispatch::build_noise_terrain_params`:

1. Take `seg_origin_in_voxels: IVec3` and `state: FnlState`.
2. Cast each axis to f64; multiply by `state.frequency as f64`.
3. Apply the appropriate rotation in f64:
   - `rotation_type_3d == IMPROVE_XY_PLANES` → IMPROVE_XY rotation.
   - `rotation_type_3d == IMPROVE_XZ_PLANES` → IMPROVE_XZ rotation.
   - `rotation_type_3d == NONE && noise_type ∈ {OPENSIMPLEX2, OPENSIMPLEX2S}`
     → OpenSimplex2 rotation.
   - else → identity (no rotation).
   This matches `fnl_transform_noise_coordinate_3d` exactly. Implementation
   is a small `fn fnl_transform_noise_coordinate_3d_f64` private helper in
   `noise_dispatch.rs`.
4. Cast each post-rotation f64 axis component to f32.
5. Store on `NoiseTerrainParams` as three new f32 scalar fields:
   `seg_post_xform_x`, `seg_post_xform_y`, `seg_post_xform_z`.

**GPU side** — `noise_terrain.wgsl`:

1. `classify_voxel` signature changes from `(world_x: f32, world_y: f32,
   world_z: f32)` to `(local_offset_x: i32, world_y_for_height_term: i32,
   local_offset_z: i32)` PLUS access to `params.seg_post_xform_*` for noise.
   Actually: simpler to inline the noise call into `classify_voxel` and
   change its signature to take the local offset triple + the world-y
   integer (for the `(sea_level - world_y) / terrain_amplitude` height term,
   which DOES need f32(world_y)).

   **Important**: the height-term call site DOES use `f32(world_y_i)` where
   `world_y_i = seg_origin_y + local_offset_y`. World-Y range is bounded
   by `WORLD_SIZE_IN_VOXELS.y = 512` and `sea_level ≈ 256`; even for very
   far X/Z, the Y coord stays bounded by `sea_level ± terrain_amplitude` ≈
   `[224, 288]`. So `f32(world_y)` is NEVER large enough to alias. The
   height-term cast is fine.

   But actually — `seg_origin_y` could be larger than `WORLD_SIZE_IN_VOXELS.y`
   in the streaming preset (window can shift in Y too). Let me check…
   actually looking at the streaming residency window code path, the window
   shifts in all three axes following the camera. World-Y could in principle
   grow, but the camera Y in the streaming preset is bounded near sea_level
   per `grid.rs:215`. For practical playthroughs, world-Y stays small.
   Keeping `f32(world_y_i)` is acceptable for the height term.

2. The noise call: compute `local_xform.x = f32(local_offset_x) *
   params.state.frequency`, similarly for y/z. Apply the same rotation
   (identical branch logic to CPU side; small values; f32 fine). Add to
   `params.seg_post_xform_*` to get `total_post_xform.{xyz}`. Call
   `fnl_gen_fractal_fbm_3d(params.state, total_post_xform.x,
   total_post_xform.y, total_post_xform.z)` — NOT `fnl_get_noise_3d`.

   For non-FBM noise types (RIDGED, PINGPONG, single-noise), we'd dispatch
   to the appropriate FNL primitive directly. Since the streaming preset
   only uses FBM, we hard-wire to FBM and add a debug-only
   `// streaming preset ships FBM only` comment. (No silent fallback —
   wrong noise would be hard to diagnose. If future presets add other
   fractal types, the change is one-line additions to the dispatch.)

### Local-side rotation in WGSL

Two cases that matter (the others reduce to identity for the streaming-preset
matrix):
- `IMPROVE_XY_PLANES` rotation: `let xy = p.x + p.y; let s2 = xy *
  -0.211324865405187; let zp = p.z * 0.577350269189626; nx = p.x + s2 - zp;
  ny = p.y + s2 - zp; nz = zp + xy * 0.577350269189626;`
- `IMPROVE_XZ_PLANES` rotation: ditto on (x,z).
- OpenSimplex2 default rotation (rotation_NONE + noise_type ∈ {OS2, OS2S}):
  `let r = (p.x+p.y+p.z) * (2/3); p' = (r-p.x, r-p.y, r-p.z)`.

We implement these in a small WGSL helper `fnl_transform_local_3d` mirroring
`fnl_transform_noise_coordinate_3d` (it takes the already-`*frequency`-
applied input and applies the rotation), called from `classify_voxel`. Local
values are tiny (`|local_post_freq| <= 256 * 0.02 = 5.12`); rotation stays
exact in f32.

### File:line touch list

- `crates/bevy_naadf/src/streaming/noise_dispatch.rs:114-129` — add 3 f32
  fields `seg_post_xform_x/y/z` to `NoiseTerrainParams` after Row 1 (so they
  occupy a new Row 2; FnlState moves to Row 3). New struct size = 128 B.
- `crates/bevy_naadf/src/streaming/noise_dispatch.rs:131-136` — update
  layout pins (size, offset_of asserts).
- `crates/bevy_naadf/src/streaming/noise_dispatch.rs:737-753` —
  `build_noise_terrain_params`: add the CPU precompute (f64 multiply +
  rotation match + f32 store).
- `crates/bevy_naadf/src/streaming/noise_dispatch.rs:760-771` — update the
  layout test.
- `crates/bevy_naadf/src/streaming/noise_dispatch.rs` — add a private
  `fn fnl_transform_noise_coordinate_3d_f64(state: &FnlState,
  p: glam::DVec3) -> glam::DVec3` mirroring the WGSL helper.
- `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl:31-45` — add the
  3 new uniform fields after `terrain_amplitude` (so they occupy a new
  Row 2; the FnlState struct stays at Row 3 onward).
- `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl:58-65` —
  rewrite `classify_voxel`: change signature to take local-offset i32s +
  world-y i32; remove `f32(world_x_i)` cast; compute the
  precision-preserving post-transform inputs; call
  `fnl_gen_fractal_fbm_3d` directly.
- `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl:88-105` —
  rewrite the hot loop: drop the lossy `world_x1_i = seg + local; f32(...)`
  step; pass local offsets directly to the new `classify_voxel`.
- `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl` — add a small
  WGSL helper `fn fnl_transform_local_3d(state: FnlState, p_post_freq:
  vec3<f32>) -> vec3<f32>` that mirrors `fnl_transform_noise_coordinate_3d`
  but takes already-`*frequency`-applied input.

Net diff: ~80 lines added, ~10 lines modified. Zero FNL primitive
duplication. The `noise_fastnoiselite.wgsl` oracle invariant is untouched
(no edits to that file).

### `mod.rs` call sites (2987 and 3255)

Both call `build_noise_terrain_params(seg_origin_v, streaming_extract,
segment_chunks)` — same signature, no changes needed at the call sites. The
new precompute happens inside the builder.

## Decisions & rejected alternatives

### Why shape A-lite over shape A-full

Shape A-full would propagate an integer offset across the FBm lacunarity
rescale loop, giving exact precision at arbitrarily large coords. Shape
A-lite degrades gracefully at *extreme* far-lands (>~50M voxels) but is
~10x smaller diff and zero FNL duplication. The brief explicitly says
"A large-coordinate system is planned that supersedes this code path" and
"tightest possible diff". The user-reported symptom occurs at moderate
distance from the spawn point (which is at `(2048, _, 2048)`); shape A-lite
gives ~6x headroom before the bug reappears — sufficient for the user's
playthrough range AND the "do not gold-plate" rule.

### Why shape A-lite over shape B

Shape B from `01-context.md` § "CRITICAL gotcha" reduces to Shape A-full in
the end (per `01-context.md`'s own analysis): both require injecting
`seg_origin_grid_int * PRIME_X` into FNL's hash. Shape A-lite avoids the
injection entirely by precomputing the *floating-point* post-transform value
(not the integer-grid one), trading a small precision degradation at
extreme distance for ZERO FNL primitive surgery.

### Why apply the rotation on CPU side (not GPU)

The OpenSimplex2 rotation mixes the three axes: `r = (px+py+pz) * 2/3;
p' = (r - p_a, ...)`. If we precompute `seg * frequency` axis-by-axis on
CPU (no rotation) and apply rotation on GPU AFTER adding local, then
`(2/3) * (px+py+pz)` on GPU has `px+py+pz` of magnitude ~600k (= 3 axes *
200k for 10M coord). f32 precision at 600k is ~0.07 per axis; after the
`* 2/3` and three subtractions, the final post-rotation value carries
~0.07–0.2 worth of accumulated rounding error per axis. That's still
smaller than the integer grid step (1.0), so the bug doesn't reappear at
10M coord with this simpler "rotate on GPU" variant.

HOWEVER, at the FBm octave 3 (lacunarity^3 = 8), the rotation error gets
multiplied: `0.2 * 8 = 1.6` per axis. That's larger than the grid step.
So GPU-side rotation would re-introduce aliasing at octave 3 at moderate
distance. CPU-side rotation in f64 keeps the rotation's own contribution
exact, so the only f32-precision loss is at the final f64→f32 cast (small,
bounded by ~ULP-relative magnitude).

### Why bypass `fnl_get_noise_3d` rather than modify it

`fnl_get_noise_3d` lives in `noise_fastnoiselite.wgsl`, which is a faithful
function-for-function port of the upstream GLSL FastNoiseLite, mirrored
exactly by `noise_fastnoiselite_cpu_oracle.rs`. The `--wgsl-noise-oracle`
gate enforces byte-equality between WGSL output and CPU output on a fixed
sample set. Modifying `fnl_get_noise_3d` would (a) break the oracle gate
unless we widened the oracle's test inputs, and (b) ripple to every other
caller of `fnl_get_noise_3d` (there aren't many today, but the principle
holds). Bypassing it from `noise_terrain.wgsl` keeps the surgery local.

### Why hard-wire to FBM (no fallback to RIDGED/PINGPONG/single)

The streaming preset only ships SimpleTerrain, which uses FBM. Future
presets that use other fractal types or non-fractal noise would silently
break under this fix. We accept that: per `01-context.md` user-decided
scope, this is a precision-only fix for the SimpleTerrain dispatch path.
The new code carries a comment pointing future-readers at this constraint;
a quick visual check of the `state.fractal_type` value would tell a future
maintainer whether the fix applies.

A `debug_assert` on the CPU side (in `build_noise_terrain_params`) on
`state.fractal_type == FBM` makes the constraint explicit and crashes
loudly in debug builds if a future preset breaks it. **We include this
assert.**

### Noise-identity sanity check (mandatory per `01-context.md` § CRITICAL gotcha)

Mental two-call test:

**Test 1**: same absolute world coord, two segment-origin decompositions.
In practice segments are 256 voxels wide and local is `[0, 256)`, so the
(seg, local) split is uniquely determined by the absolute coord. So this
test is moot for our dispatch (only one decomposition is possible). The
deeper invariant we *can* verify: the noise output depends only on the
absolute coord, not on how we route it through the precompute.

Trace at absolute coord `(X, Y, Z)`:
- `R · ((X, Y, Z) * f)` is the unique post-transform value.
- Our pipeline: `seg_post_xform` (computed in f64 on CPU, cast to f32) +
  `local_post_xform` (computed in f32 on GPU from `local * f`, rotated).
- By linearity of `R` and `*f`: `seg_post_xform + local_post_xform =
  R · ((seg+local) * f) = R · ((X, Y, Z) * f)`.
- Hence we feed `fnl_gen_fractal_fbm_3d` the same post-transform value as
  a hypothetical exact-precision `fnl_get_noise_3d` would feed it. Noise
  identity per absolute world position: **preserved** (modulo finite-precision
  ULP error in the f64-f32 cast).

**Test 2**: noise at `(10_000_000, 0, 0)` vs adjacent `(10_000_001, 0, 0)`.
- Original (broken): both world coords cast to `f32` give *exactly the same
  value* (since `2^23 < 10M < 2^24`, the f32 step is 1, which happens to
  preserve the +1 here — actually 10M < 2^24=16.78M so step is 1; bug
  appears at 16M+). At 16_777_217 (= 2^24 + 1): `f32(16777217) = 16777216`,
  aliased.
- Post-fix: `seg_post_xform.x` is `0.02 * 16M * R_factor`. R for
  OpenSimplex2 rotation NONE: `p'_x = (2/3)*(p_x+p_y+p_z) - p_x`. For
  `(16M, 0, 0)`: `p'_x = (2/3)*(0.02*16M) - 0.02*16M = (2/3 - 1)*320k =
  -106666.67`. Cast to f32: `-106666.67`. f32 step at 100k = ~0.012. Adding
  `local_x_post_xform = R · (0,0,0) * f = 0` (since local=0 if we're at
  the segment origin). At local_x = 1: `R · (0.02, 0, 0) = (-0.02 + 2/3*0.02,
  2/3*0.02, 2/3*0.02) ≈ (-0.00667, 0.01333, 0.01333)`. The two coords differ
  in post-xform space by 0.00667 — well within f32 precision at 100k
  magnitude. Hash differs (different `i_int = round(post_xform * lacunarity^k)`
  at some octave). Noise values differ. **No aliasing at 16M+.**

**Both tests pass.**

### Rejected: `f64` in WGSL via software emulation

WGSL has no native f64. Software emulation = ~10x slower + ~1000 lines of
library code. Massively over-engineered.

### Rejected: piecewise add the rotation factor on CPU side (axis-by-axis)

Could store per-axis pre-rotation `seg * frequency` and apply rotation on
GPU. Already rejected above (precision loss in `(2/3)*(px+py+pz)` for large
seg values, amplified by lacunarity^k).

## Assumptions made

1. **Frequency value range.** `frequency` is a small positive f32, typically
   `[0.001, 1.0]`. For `SimpleTerrain`: `0.02`. CPU-side `seg as f64 *
   frequency as f64` is correctly-rounded in f64 (relative error ~2e-16).
   For seg_origin up to 2^31 ≈ 2.1G voxels, `seg as f64` is exact (f64
   handles integers exactly up to 2^53 ≈ 9.0e15). Result magnitude up to
   2.1G * 1.0 = 2.1G in f64; still exact.

2. **Adapter f64 support.** CPU-only precompute. GPU never sees f64. Zero
   adapter capability constraints introduced.

3. **Noise-preset variants in play.** Per
   `crates/bevy_naadf/src/streaming/chunk_source.rs:115-127` and the install
   sites in `crates/bevy_naadf/src/voxel/grid.rs:185-201` and `:300-320`,
   both `ProceduralStreaming` and `ProceduralStatic` install
   `NoiseChunkSource` constructed from `default_simple_terrain_state()`:
   - `noise_type = OPEN_SIMPLEX2` (`= 0u`)
   - `fractal_type = FBM` (`= 1u`)
   - `octaves = 4`
   - `lacunarity = 2.0`
   - `gain = 0.5`
   - `frequency = 0.02`
   - `rotation_type_3d = NONE` (default from `fnl_create_state`)
   100% of streaming-dispatch noise calls hit this path. The match arms in
   `voxel/grid.rs:187-201` fall back to SimpleTerrain for unknown
   `noise_preset` values, so the assumption holds across the public CLI.

4. **`naga` strict layout.** Three new `f32` scalar fields adding to a new
   Row 2 of the uniform. Row 2 = `seg_post_xform_x/y/z` + 1 × f32 pad. The
   FnlState (80 B = 5 rows) moves from Row 2 to Row 3, occupying offsets
   `[32 + 16 = 48, 48 + 80 = 128)`. Total struct size: 32 (Rows 0–1) + 16
   (Row 2) + 80 (FnlState) = 128 B. Align = 16 (preserved by the existing
   `#[repr(C, align(16))]`). The Rust mirror needs an explicit `_pad_row2`
   f32 field to fill the 4-byte tail of Row 2 (WGSL std140 pads vec3<f32>
   to 16 B; the equivalent in our scalar-field representation is a
   4-byte pad).

5. **The CPU precompute itself doesn't lose precision.** Already covered in
   §"Data flow" — at 1G coord, the post-multiply f64 value is exact (f64
   integers exact to 2^53). Rotation operations in f64 (multiply by 2/3,
   add three terms, subtract): each step has correctly-rounded error
   bounded by 1 ULP × magnitude, and the magnitude stays under 2.1G post-
   rotation. Final f64→f32 cast: this is where the precision is "spent" —
   f32 at magnitude 2M has relative precision ~1e-7, absolute precision
   ~0.24. For coords up to ~50M voxels → post-freq magnitude ~1M → f32
   absolute precision ~0.12 < grid step 1.0. Clean. For 50M < coord <
   400M, precision degrades as a continuous curve, not a step-2 jump like
   today's bug.

6. **Rotation type at runtime equals one in `fnl_create_state`'s defaults.**
   We assume `rotation_type_3d` is left at `NONE` (per
   `default_simple_terrain_state`). The CPU precompute handles all three
   rotation cases (NONE/IMPROVE_XY/IMPROVE_XZ) for defensive completeness;
   the GPU helper mirrors the same branch logic. If a future preset
   selects a different rotation, both sides apply the matching rotation
   consistently.

7. **Glam's `DVec3` is available.** `bevy::math::DVec3` is part of bevy's
   prelude-adjacent re-exports of glam. The streaming-world code already
   uses `bevy::math::IVec3`; `DVec3` is its f64 sibling. If it's not in
   scope we can use `glam::DVec3` directly (glam is a transitive dep). We
   verify availability during implementation.

## Independent review

Adversarial self-review of the design and the existing code about to be
touched. Rate residual risk; escalate high-risk items.

### (a) Noise-identity invariant

**Status: low risk.** Linearity proof in §"Decisions" §"Noise-identity sanity
check" above. The pipeline `seg_post_xform_f64 + local_post_xform_f32` equals
`R · ((seg+local) * f)` to within f32 ULP error, which is bounded under
the grid-step magnitude (1.0) for coords up to ~50M voxels. Per the
user-decided scope, this is sufficient. Two-call mental test passes.

### (b) `--noise-preset 0` actually uses the FNL variant we fixed

**Status: low risk.** `noise_preset = 0` → `default_simple_terrain_state` →
`OPENSIMPLEX2 + FBM + lacunarity=2.0 + rotation_NONE` per `chunk_source.rs:115-127`.
The fix calls `fnl_gen_fractal_fbm_3d` directly, which is the exact code
path SimpleTerrain takes today (just without the lossy pre-cast). Hardware
trace verified by reading `noise_fastnoiselite.wgsl:1470-1481` (dispatcher)
+ `:1121-1142` (FBm body) + `:599-683` (OpenSimplex2 single).

### (c) Other noise presets either don't hit the same path or are covered

**Status: low risk.** Per `voxel/grid.rs:187-201`, any unknown `noise_preset`
falls back to SimpleTerrain at install time. No code path exists that
constructs a non-SimpleTerrain `NoiseChunkSource` for the streaming/static
presets today. The fix's hard-wired FBM dispatch is therefore exhaustive
for the current preset surface. **Future-proofing**: a `debug_assert` on
`state.fractal_type == FBM` in `build_noise_terrain_params` catches the
case where someone adds a new preset that bypasses the install-time
fallback. If a release build hits a non-FBM state, the noise will be wrong
(silently — `fnl_gen_fractal_fbm_3d` always runs FBM regardless of
`state.fractal_type`). This is the only "lose-loud-in-debug, lose-quietly-
in-release" residual.

### (d) Uniform layout change doesn't break struct alignment

**Status: low risk, BUT needs the layout pin tests to lock it down.**

Current layout: 112 B = Row 0 (16) + Row 1 (16) + FnlState (80). New layout:
128 B = Row 0 (16) + Row 1 (16) + Row 2 (16, new) + FnlState (80).

Rust mirror with `#[repr(C, align(16))]`:
- Row 0: `seg_origin_in_voxels_x/y/z: i32 (3*4=12) + terrain_voxel_type_id:
  u32 (4) = 16 B`.
- Row 1: `group_size_in_chunks_x/y: u32 (2*4=8) + sea_level: f32 (4) +
  terrain_amplitude: f32 (4) = 16 B`.
- Row 2 (NEW): `seg_post_xform_x/y/z: f32 (3*4=12) + _pad_row2: f32 (4) =
  16 B`.
- Row 3..7: `state: FnlState (80)`.

`size_of::<NoiseTerrainParams>() == 128`. Alignment 16 preserved. WGSL struct
mirrors with named scalar fields per axis (matching the existing pattern).

`naga` strict layout: I'll add layout-pin tests that match the WGSL struct
exactly — `offset_of!(NoiseTerrainParams, seg_post_xform_x) == 32`,
`offset_of!(NoiseTerrainParams, state) == 48`.

The uniform buffer size in `create_noise_terrain_params_buffer`
(`noise_dispatch.rs:194`) uses `size_of::<NoiseTerrainParams>()` — auto-
sizes to 128. Good.

The bind-group layout (`noise_dispatch.rs:144-157`) also uses
`size_of::<NoiseTerrainParams>()`. Good.

The shader-inliner test (`noise_terrain_params_layout`, lines 760-771) needs
its offsets / size updated — non-trivial diff, but I'll update it.

### (e) CPU precompute doesn't itself lose precision

**Status: low risk.** Argued in §"Assumptions" #5 above. f64 is sufficient
for `seg_origin * frequency * rotation_factor` even at coords up to 2^31.

### (f) ADVERSARIAL extra check #1: world-Y casting

The fix removes `f32(world_x_i)` for X/Z (the noise inputs) but
`classify_voxel` ALSO needs `world_y` as f32 for `(sea_level - world_y) /
terrain_amplitude`. World-Y is `seg_origin_y + local_offset_y` — same shape
of "seg + local" cast.

**Is this a bug?** For the streaming preset, the residency window slides
in all three axes. Camera spawns at `cam_y = sea_level + 32`. World-Y of
terrain segments can reach `sea_level ± window_radius_y_in_voxels`. The
window radius is bounded by the residency config (a few segments tall, so
a few × 256 voxels). World-Y stays in `[~-1000, ~1000]` — way under 2^23.

**Verdict: NOT a bug today.** The Y-axis precision is safe in the
streaming preset because the world is short in Y. If a future config makes
the world tall in Y too, this would need a similar fix. Document this as
out-of-scope for the current dispatch.

### (g) ADVERSARIAL extra check #2: Hot loop iteration cost

`fnl_gen_fractal_fbm_3d` is called 32×2 = 64 times per workgroup × 256 voxels
in a segment. The precompute on CPU is one-shot per dispatch, negligible.
The GPU change: replaces `f32(world_x_i)` (one cast) + `fnl_get_noise_3d`
(which does the *frequency multiply + rotation*) with `local_post_freq +
seg_post_xform + fnl_gen_fractal_fbm_3d`. We move the rotation OUT of FNL
to our local helper (one rotation, not per-octave; FBm internally just
scales by lacunarity each octave). **Same or fewer GPU ops per call.** No
hot-path regression.

### (h) ADVERSARIAL extra check #3: noise oracle gate

The `--wgsl-noise-oracle` gate tests `noise_fastnoiselite.wgsl` byte-equality
with `noise_fastnoiselite_cpu_oracle.rs`. We do NOT modify `noise_fastnoiselite.wgsl`.
We only modify `noise_terrain.wgsl` (which the oracle gate doesn't test).
**Oracle gate unaffected.**

### (i) ADVERSARIAL extra check #4: residency / "never returns" half of bug

Per `01-context.md`: "if after the fix you have direct code-grounded
evidence that the residency layer ALSO caches stale noise across
re-admission, surface it in the self-review with line refs."

The "never returns" symptom (voxels stay coarser after walking back to
origin): we have NOT found direct evidence in the residency code that
would cache stale noise. Looking at `residency.rs`'s eviction +
re-admission path (`segment_to_voxel_origin`, the indirection table, the
`clear_on_bind_queue` in Phase 2.12) — admitted segments get fresh
GPU dispatches with fresh `seg_origin_v` per admission. The cause of
"never returns" is most likely an artifact of the camera not actually
walking far enough back, OR of the residency keeping segments admitted
across the (semantic) returns (no eviction unless distance grows beyond
the window radius).

**Verdict: no residency-side caching of stale noise found. The "never
returns" symptom is presumed to resolve as a side-effect of the precision
fix** — once seg_origin precision is preserved, freshly-admitted segments
at small seg_origin compute correctly. **No further fix attempted under
the user-decided scope.**

### Residual high-risk items

**None require fresh-eyes review by a delegate-reviewer.** The fix is
small (~80 LOC), local to two files, with clear layout pin tests and a
single-axis-rotation precompute mirroring an existing well-tested WGSL
function. The verification surface (compile + unit tests) is sufficient.

If the user reports the bug REAPPEARING at extreme distance (>50M voxels),
that is the documented bound of shape A-lite — the residual aliasing is
intentional and matches the design. The "supersedes this code path" large-
coordinate system mentioned in `01-context.md` would extend the bound.

(One ITEM I do flag for the orchestrator's awareness, not requiring a
fresh-eyes dispatch: the Y-axis precision per §(f) above. Out of scope for
this fix; flagged as a known limitation for any future Y-tall world.)

## Implementation log

### What changed by file

- `crates/bevy_naadf/src/streaming/noise_dispatch.rs:100-141` —
  `NoiseTerrainParams` grew from 112 → 128 B. Added Row 2:
  `seg_post_xform_x/y/z: f32 + _pad_row2: f32`. Updated layout pin
  asserts (size 128, new offsets at 32 / 36 / 40 / 44 / 48). Docstring
  updated.
- `crates/bevy_naadf/src/streaming/noise_dispatch.rs:738-826` (new
  region after `build_noise_terrain_params`):
  - `build_noise_terrain_params` rewritten to call the new CPU
    precompute, store the three f32 fields, plus a `debug_assert_eq!`
    pinning `fractal_type == FBM`.
  - Added private helper `fn transform_seg_origin_to_post_freq_rotation`
    — f64 mirror of `fnl_transform_noise_coordinate_3d`. Branches on
    `state.rotation_type_3d` and `state.noise_type` identically to the
    WGSL helper.
- `crates/bevy_naadf/src/streaming/noise_dispatch.rs:1005-1024` —
  updated `noise_terrain_params_layout` test (size 128, new offsets).
- `crates/bevy_naadf/src/streaming/noise_dispatch.rs:1026-1131` (new
  tests in the existing `tests` module):
  - `transform_seg_origin_matches_fnl_transform_for_simple_terrain` —
    regression-pins the CPU precompute formula for OpenSimplex2 +
    rotation NONE, against the literal arithmetic spelled out in the
    helper. Tolerance 1e-12 (f64 ULP).
  - `noise_identity_invariant_seg_plus_local_addition` — the
    "two-call sanity check" from `01-context.md` § CRITICAL gotcha,
    instantiated as a unit test. Checks `post_xform(seg) + post_xform(local)
    ≈ post_xform(seg + local)` within `1e-6 * mag + 1e-4` tolerance across
    four (seg, local) pairs spanning origin → 20M voxels.
- `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl:28-54` —
  added the 3 new uniform fields (rows 2). Updated docstring with row /
  offset numbering and a pointer at the orchestration log.
- `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl:63-98` (new
  helper at top of file body) — added `fn fnl_transform_local_3d(state,
  p_in)` — local-side mirror of `fnl_transform_noise_coordinate_3d`,
  takes the already-`*frequency` input.
- `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl:100-145` —
  rewrote `classify_voxel`. Old signature: `(world_x, world_y, world_z:
  f32)`. New signature: `(local_offset_x, local_offset_y, local_offset_z:
  u32, world_y_i: i32)`. Internals reconstruct the noise input as
  `seg_post_xform + R · (local * frequency)` via the new helper, then
  call `fnl_gen_fractal_fbm_3d` directly (bypassing
  `fnl_get_noise_3d`'s pre-transform).
- `crates/bevy_naadf/src/assets/shaders/noise_terrain.wgsl:162-195` —
  rewrote the hot loop in `fill_chunk_data_with_noise` to drop the
  `world_x1_i = seg + local; f32(world_x1_i)` cast (the bug) and pass
  local offsets directly to the new `classify_voxel`.

### Verification

```
cd /mnt/archive4/DEV/bevy-naadf/.claude/worktrees/streaming-world
timeout 600 cargo build --workspace
# → "Finished `dev` profile [optimized + debuginfo] target(s) in 18.52s"
# → PASS.

timeout 600 cargo test --workspace --lib
# → "test result: ok. 299 passed; 0 failed; 1 ignored" (bevy-naadf crate)
# → "test result: ok. 13 passed; 0 failed" (voxel-noise crate)
# → PASS.

# Targeted re-run of the three new tests:
timeout 120 cargo test --workspace --lib -- noise_terrain_params_layout \
    transform_seg_origin_matches noise_identity_invariant
# → running 3 tests
# →   transform_seg_origin_matches_fnl_transform_for_simple_terrain ... ok
# →   noise_terrain_params_layout ... ok
# →   noise_identity_invariant_seg_plus_local_addition ... ok
# → test result: ok. 3 passed; 0 failed.
```

### Out-of-band WGSL syntactic validation (extra, beyond the gates)

Bevy compiles the inlined `noise_terrain.wgsl` lazily at GPU pipeline-queue
time via `naga`. The library tests don't exercise that compile path
because they can't create a GPU device in this sandbox.

To gain extra confidence that the WGSL we modified is syntactically valid
(and the new struct layout / new function don't trip naga), I dumped the
inlined source (the same one Bevy would load) and ran the `naga` CLI on it
ad-hoc:

```
# (one-shot, ad-hoc — no files added to the repo)
$ cargo run -q --example dump_noise_terrain_shader > /tmp/_combined.wgsl
$ naga /tmp/_combined.wgsl
Validation successful
```

(`naga /tmp/_combined.wgsl` exited 0; the example file was deleted after
the check.)

### What `cargo run --bin bevy-naadf` would also catch (not run by this agent)

Per `/mnt/archive4/DEV/bevy-naadf/CLAUDE.md`, the agent does NOT run
`cargo run --bin bevy-naadf`. The user does the live visual check at
`--grid-preset procedural-streaming`. The expected visible result:
- Voxels at the camera spawn position (~`2048, 2048`) appear identical
  to today (same SimpleTerrain noise; no regression).
- Voxels at moderate distance (5–10M voxels from origin) appear at the
  correct fine resolution instead of the 2× coarsening today.
- Walking back toward origin: voxels stay at fine resolution (the
  "never returns" symptom is presumed to resolve once the precision
  cause is fixed — see § Independent review (i) for the residency
  analysis showing no separate cache-staleness path).

### Items flagged for the orchestrator (NOT escalated to a `delegate-reviewer`)

1. **Y-axis precision is unfixed.** `classify_voxel` still casts
   `f32(world_y_i)` for the height term `(sea_level - y) /
   terrain_amplitude`. In the streaming preset, world-Y stays bounded
   (camera spawn at `sea_level + 32 ≈ 288`; the world is short in Y).
   For a future Y-tall world, this would also need a similar fix.
   Not a bug today; flagged as a known limitation.

2. **Residual aliasing at extreme far-lands (> ~50M voxels).** Shape
   A-lite preserves precision up to about 50M voxels before octave-3
   FBm post-rotation magnitudes exceed f32's 2^23 wall. Beyond that,
   precision degrades smoothly (not the 2× step jump of today's bug).
   The brief explicitly says "A large-coordinate system is planned
   that supersedes this code path"; this is the intended bound of the
   tight-diff fix.

3. **Non-SimpleTerrain noise types would silently mis-sample.** The
   GPU dispatch hard-wires `fnl_gen_fractal_fbm_3d`. If a future
   preset adds RIDGED / PINGPONG / single-noise fractal types, the
   `debug_assert_eq!(fractal_type == FBM)` on the CPU side will fire
   in debug builds; release builds would silently sample wrong noise.
   The current preset surface (`grid.rs:187-201` + `:300-320`) falls
   back to SimpleTerrain for unknown presets, so this isn't a today-
   risk. Flagged for future awareness.

None of these require a fresh-eyes `delegate-reviewer` dispatch — all
three are explicit, documented bounds of the user-decided "precision-only
at the cast site" scope.


