// render_pipeline_common.wgsl — render-pipeline constants, the voxel-type
// decompress, the camera / render-params uniforms, ray-direction setup, the
// G-buffer pack, the specular-path virtual-path reconstruction, and the
// screen-projection helpers.
//
// Derives from: render/common/commonRenderPipeline.fxh +
// render/versions/albedo/renderFirstHit.fx's uniform block + the
// `compressFirstHitData` helper (`03-design.md` §5.5, `09-design-b.md` §2.2 /
// §5.2).
//
// Phase A: the `HIT_*` / `SURFACE_*` consts, `VoxelType` +
// `decompressVoxelType`, the `NORMAL[8]` LUT, `getRayDir`, `compressFirstHitData`.
// Phase B adds (`09-design-b.md` §5.2): the full specular `getHitDataFromPlanes`
// (the 3-iteration specular-reflection loop + `SPECULAR_MIRROR_FAC` LUT, entity
// branch omitted), `getReflectanceFresnel`, `getSpecularNormals`, `getTang`, the
// `getScreenPosProjection` / `getScreenIndexProjection` pair (promoted here from
// `taa.wgsl` so `renderSampleRefine` / `renderSpatialResampling` can share
// them), the `FirstHitResult` + `SampleValid` structs, and the
// `is_diffuse` parameter on `compress_first_hit_data` (the 5-arg `base/`
// variant — `base/renderFirstHit.fx:18`).
//
// naga-oil import module.

#import "shaders/common.wgsl"::PI

// --- hit / surface constants (commonRenderPipeline.fxh) ---------------------

// "no hit" marker for a packed normal-tang plane code (HLSL `HIT_NOTHING`).
const HIT_NOTHING: u32 = 0x1FFFFu;
// "this plane is undefined / unused" (HLSL `HIT_UNDEFINED`).
const HIT_UNDEFINED: u32 = 0u;
// "no entity" sentinel (HLSL `ENTITY_FREE`). Phase A is entity-free, so every
// `first_hit_data.x` entity field is this value.
const ENTITY_FREE: u32 = 0x3FFFu;

// Base material classes (HLSL `SURFACE_*`).
const SURFACE_DIFFUSE: u32 = 0u;
const SURFACE_EMISSIVE: u32 = 1u;
const SURFACE_SPECULAR_ROUGH: u32 = 2u;
const SURFACE_SPECULAR_MIRROR: u32 = 3u;

// Normal lookup table indexed by the 3-bit normal index of a plane code
// (HLSL `static const float3 NORMAL[8]`).
const NORMAL: array<vec3<f32>, 8> = array<vec3<f32>, 8>(
    vec3<f32>(0.0, 0.0, 0.0),
    vec3<f32>(-1.0, 0.0, 0.0),
    vec3<f32>(1.0, 0.0, 0.0),
    vec3<f32>(0.0, -1.0, 0.0),
    vec3<f32>(0.0, 1.0, 0.0),
    vec3<f32>(0.0, 0.0, -1.0),
    vec3<f32>(0.0, 0.0, 1.0),
    vec3<f32>(0.0, 0.0, 0.0),
);

// The per-axis mirror-fac LUT indexed by the 3-bit normal index — used by
// `get_hit_data_from_planes` to fold the accumulated reflection sign
// (HLSL `static const float3 SPECULAR_MIRROR_FAC[7]`).
const SPECULAR_MIRROR_FAC: array<vec3<f32>, 7> = array<vec3<f32>, 7>(
    vec3<f32>(1.0, 1.0, 1.0),
    vec3<f32>(-1.0, 1.0, 1.0),
    vec3<f32>(-1.0, 1.0, 1.0),
    vec3<f32>(1.0, -1.0, 1.0),
    vec3<f32>(1.0, -1.0, 1.0),
    vec3<f32>(1.0, 1.0, -1.0),
    vec3<f32>(1.0, 1.0, -1.0),
);

// The first-hit virtual-path reconstruction result (HLSL `struct FirstHitResult`).
struct FirstHitResult {
    pos: vec3<f32>,
    normal: vec3<f32>,
    normal_mirror_fac: vec3<f32>,
    dist: f32,
    normal_tang: u32,
    ray_dir: vec3<f32>,
}

// The compressed lit GI sample (HLSL `struct SampleValid { uint4 data1, data2 }`).
// GPU-only working data — mirrors `gpu_types::GpuSampleValid` (a raw `[u32;8]`);
// the shaders pack/unpack the bitfields directly (`renderGlobalIllum.fx:34-48`).
//
// PORT NOTE: the HLSL field names are `data1` / `data2`, but naga-oil rejects
// trailing-digit identifiers in a composable module's struct ("must not require
// substitution according to naga writeback rules"). The fields are `data_a` /
// `data_b` here — same `data1` / `data2` content, naga-oil-safe names.
struct SampleValid {
    data_a: vec4<u32>,
    data_b: vec4<u32>,
}

// --- voxel-type material (commonRenderPipeline.fxh) -------------------------

// Decompressed voxel-type material entry (HLSL `struct VoxelType`).
struct VoxelType {
    material_base: u32,
    material_layer: u32,
    color_base: vec3<f32>,
    color_layer: vec3<f32>,
    roughness: f32,
}

// `decompressVoxelType` — unpack a 128-bit material entry (HLSL
// `decompressVoxelType(uint4 comp)`). The 6 colour channels + roughness are
// `f16`s packed two per `u32`; `unpack2x16float` is the WGSL `f16tof32` pair.
fn decompress_voxel_type(comp: vec4<u32>) -> VoxelType {
    var ty: VoxelType;
    ty.material_base = comp.x & 0x3u;
    ty.material_layer = (comp.x >> 2u) & 0x3u;
    let cy = unpack2x16float(comp.y);
    let cz = unpack2x16float(comp.z);
    let cw = unpack2x16float(comp.w);
    ty.color_base = vec3<f32>(cy.x, cy.y, cz.x);
    ty.color_layer = vec3<f32>(cz.y, cw.x, cw.y);
    // roughness is the high half-word of comp.x.
    ty.roughness = unpack2x16float(comp.x).y;
    return ty;
}

// --- camera / render-params uniforms (renderFirstHit.fx uniform block) ------

// Camera uniform (mirrors `gpu_types::GpuCamera`). The int+frac camera-relative
// position (D1) plus the inverse view-projection matrix `get_ray_dir` uses.
//
// No explicit padding members: naga-oil's composable-module round-trip rejects
// the explicit `_pad` members the Rust `#[repr(C)]` struct carries. WGSL's
// std140-ish uniform layout pads `vec3` to a 16-byte slot anyway, so the field
// offsets here match the padded Rust struct exactly — `inv_view_proj` (0..64),
// `cam_pos_int` (64..76, slot 64..80), `cam_pos_frac` (80..92, slot 80..96),
// total 96 bytes.
struct GpuCamera {
    // `world_from_clip` — HLSL `matrix invCamMatrix`.
    inv_view_proj: mat4x4<f32>,
    // HLSL `int camPosIntX,Y,Z`.
    cam_pos_int: vec3<i32>,
    // HLSL `float3 camPosFrac`.
    cam_pos_frac: vec3<f32>,
}

// Render-params uniform (mirrors `gpu_types::GpuRenderParams`).
//
// Again no explicit padding — WGSL's `vec3` 16-byte slotting + `vec2` 8-byte
// alignment reproduce the padded Rust `#[repr(C)]` layout: the four `u32`s sit
// at 0/4/8/12, `taa_index`/`flags`/`max_ray_steps_primary`/`pad0b` at
// 16/20/24/28, `sky_sun_dir` slots to 32, `sun_color` to 48, `taa_jitter` to
// 64, `bounding_box_min` to 80, `bounding_box_max` to 96 — total 112 bytes.
// `max_ray_steps_primary` (offset 24) was `pad0a`, formerly `exposure` /
// `tone_mapping_fac` — the custom final-blit tonemap constants. The
// TAA-fidelity track switched the port to Bevy's built-in tonemapping
// (`naadf_final.wgsl` outputs raw linear HDR), so the pad slot was free; this
// dispatch reclaims it for the runtime-tunable primary-ray DDA cap (the
// quality panel — `21-design-quality-panel.md` §4.1). Layout-preserving
// rename only; the 112-byte struct size is unchanged.
struct GpuRenderParams {
    screen_width: u32,
    screen_height: u32,
    frame_count: u32,
    rand_counter: u32,

    taa_index: u32,
    // packed `showRayStep` / `checkSun` / `isTAA` — see the `FLAG_*` consts.
    flags: u32,
    // Max DDA step count for the primary G-buffer ray
    // (`naadf_first_hit.wgsl::shoot_ray`). Runtime knob promoted from the WGSL
    // `MAX_RAY_STEPS_PRIMARY` const (`ray_tracing.wgsl:122`) — quality panel.
    // Default 120 = pre-dispatch const bit-equivalent. Consumer clamps
    // `max(_, 1u)` defensively.
    max_ray_steps_primary: u32,
    pad0b: u32,

    sky_sun_dir: vec3<f32>,
    sun_color: vec3<f32>,
    taa_jitter: vec2<f32>,
    bounding_box_min: vec3<f32>,
    bounding_box_max: vec3<f32>,
}

// `flags` bits (mirror `gpu_types::FLAG_*`).
const FLAG_SHOW_RAY_STEP: u32 = 1u;
const FLAG_CHECK_SUN: u32 = 2u;
const FLAG_IS_TAA: u32 = 4u;
// The `base/` first-hit ray-marches the atmosphere along each primary-ray
// segment (`WorldRenderBase.isAtmosphereInteraction`). Phase B / Batch 2.
const FLAG_IS_ATMOSPHERE_INTERACTION: u32 = 8u;
// The final blit decodes its source as `final_color`'s packing (no weight
// field) — the Batch-2 deliberate temporary seam (`09-design-b.md` §11 Batch 2
// step 8). Batch 6 reverts the blit source to `taa_sample_accum` + clears this.
const FLAG_BLIT_FINAL_COLOR: u32 = 16u;
// Override surface albedo with a deterministic hash-based palette colour keyed
// on the hit voxel's world coord. Set by the host when the
// `procedural-streaming` preset is active — the streaming preset ships a
// single-entry warm-grey palette so every solid voxel renders the same
// `color_base`, hiding per-frame drift from the SSIM gate. Read by
// `naadf_first_hit.wgsl` + `naadf_global_illum.wgsl` at the albedo-application
// sites; non-streaming presets see this bit clear and use the imported
// `voxel_type.color_base` unchanged. Gate-instrumentation, NOT a fix
// (`docs/orchestrate/farlands-precision/16-palette-recalibration.md`).
const FLAG_PALETTE_HASH: u32 = 32u;

// --- per-voxel palette (gate-instrumentation) -------------------------------
//
// 32-entry palette spanning hue / luminance — designed to maximise SSIM
// discrimination, NOT aesthetics. Mix of bright + dark + saturated +
// desaturated so neighbouring voxels (which hash to nearby indices in a
// scrambled way) almost always differ in luminance, not just hue. SSIM weights
// the luminance channel ~58%, so luminance variance is the load-bearing
// property here.
//
// Generated by sampling HSV around the wheel at 12 hues × ~3 brightness
// levels, with some near-black + near-white anchors at the ends to ensure the
// palette has both extremes. Indices are interleaved high/low luminance so
// `(idx + 1) % 32` likely lands on a very different luminance — useful because
// neighbouring world voxels often hash to adjacent palette indices through
// `pcg_hash`.
const PALETTE: array<vec3<f32>, 32> = array<vec3<f32>, 32>(
    vec3<f32>(0.92, 0.18, 0.18), // 0: bright red
    vec3<f32>(0.15, 0.55, 0.85), // 1: medium blue
    vec3<f32>(0.95, 0.85, 0.20), // 2: bright yellow
    vec3<f32>(0.10, 0.10, 0.10), // 3: near-black
    vec3<f32>(0.30, 0.78, 0.30), // 4: medium green
    vec3<f32>(0.88, 0.45, 0.10), // 5: bright orange
    vec3<f32>(0.50, 0.20, 0.70), // 6: dark purple
    vec3<f32>(0.95, 0.95, 0.95), // 7: near-white
    vec3<f32>(0.20, 0.70, 0.65), // 8: teal
    vec3<f32>(0.85, 0.30, 0.65), // 9: hot pink
    vec3<f32>(0.45, 0.45, 0.18), // 10: olive
    vec3<f32>(0.65, 0.65, 0.65), // 11: medium grey
    vec3<f32>(0.80, 0.20, 0.40), // 12: crimson
    vec3<f32>(0.20, 0.30, 0.78), // 13: deep blue
    vec3<f32>(0.75, 0.92, 0.30), // 14: lime
    vec3<f32>(0.15, 0.15, 0.30), // 15: midnight
    vec3<f32>(0.90, 0.55, 0.55), // 16: salmon
    vec3<f32>(0.25, 0.50, 0.25), // 17: forest
    vec3<f32>(0.95, 0.70, 0.40), // 18: peach
    vec3<f32>(0.35, 0.20, 0.10), // 19: dark brown
    vec3<f32>(0.50, 0.85, 0.95), // 20: sky cyan
    vec3<f32>(0.70, 0.40, 0.85), // 21: lavender
    vec3<f32>(0.85, 0.80, 0.65), // 22: cream
    vec3<f32>(0.18, 0.45, 0.18), // 23: dark green
    vec3<f32>(0.95, 0.20, 0.95), // 24: magenta
    vec3<f32>(0.40, 0.55, 0.70), // 25: slate
    vec3<f32>(0.65, 0.30, 0.15), // 26: rust
    vec3<f32>(0.90, 0.92, 0.50), // 27: pale yellow
    vec3<f32>(0.10, 0.60, 0.40), // 28: emerald
    vec3<f32>(0.80, 0.60, 0.80), // 29: orchid
    vec3<f32>(0.30, 0.30, 0.55), // 30: navy
    vec3<f32>(0.55, 0.70, 0.45), // 31: sage
);

// `pcg_hash` — PCG variant from Mark Jarzynski's "Hash Functions for GPU
// Rendering" (2020). Cheap, well-distributed scrambler. Used here as a
// per-voxel-coord palette index source (NOT a security hash). Same input
// always yields the same output ⇒ deterministic palette assignment, the
// load-bearing property for SSIM-comparable captures.
fn pcg_hash(seed: u32) -> u32 {
    let state = seed * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

// Combine three i32 world coords into a 32-entry palette index via PCG.
// `i32 → u32` reinterpretation via `bitcast` so negative coords don't fold to
// 0 (negative world positions ARE legal — the streaming world extends to
// `WORLD_SIZE_IN_VOXELS` from origin but the camera CAN be teleported to
// arbitrary coords by the e2e gate's farlands walk).
fn palette_index_for_voxel(voxel_pos: vec3<i32>) -> u32 {
    let ux = bitcast<u32>(voxel_pos.x);
    let uy = bitcast<u32>(voxel_pos.y);
    let uz = bitcast<u32>(voxel_pos.z);
    // Three rounds of PCG fold the three coords into a single 32-bit hash.
    // Each axis gets prime-multiplied before mixing so x/y/z don't collide for
    // (a, b, c) vs (b, a, c) etc.
    let h0 = pcg_hash(ux);
    let h1 = pcg_hash(uy ^ (h0 * 2654435761u));
    let h2 = pcg_hash(uz ^ (h1 * 2246822519u));
    return h2 & 31u; // % 32 — power-of-two mask is one instruction.
}

// Look up the palette colour for a given world-coord voxel. The caller decides
// whether to apply this based on the `FLAG_PALETTE_HASH` flag bit; this
// function is unconditional.
fn palette_color_for_voxel(voxel_pos: vec3<i32>) -> vec3<f32> {
    return PALETTE[palette_index_for_voxel(voxel_pos)];
}

// --- ray-direction setup (commonRenderPipeline.fxh `getRayDir`) -------------

// `getRayDir` — the primary-ray direction for a pixel.
//
// HLSL:
//   float2 screenPos = (pixelPos + 0.5 + pixelOffset) / float2(w, h);
//   normalize(mul(float4((screenPos*2-1) * float2(1,-1), 1, 1), camTransform).xyz)
//
// `inv_view_proj` is built by `extract_camera` as a glam (column-major) matrix,
// so the unprojection uses the column-vector convention — `M * v`, NOT `v * M`
// (`v * M` would evaluate `Mᵀ @ v`, a transpose). The perspective `w`-divide is
// mandatory: NAADF's HLSL skips it only because its `invCamMatrix` is
// rotation-only, making `w` per-pixel-constant — the port reproduces the
// rotation-only matrix (`extract.rs`), but still does the divide explicitly so
// the direction is correct regardless. `ndc.z = 1.0` is the NEAR plane under
// Bevy's reverse-Z projection; for the translation-free view matrix the
// normalized direction is `ndc.z`-invariant after the divide, so `1.0` is a
// valid, non-degenerate choice (`0.0` would give `w == 0`).
fn get_ray_dir(
    inv_view_proj: mat4x4<f32>,
    pixel_pos: vec2<u32>,
    screen_width: u32,
    screen_height: u32,
    pixel_offset: vec2<f32>,
) -> vec3<f32> {
    let screen_pos = (vec2<f32>(pixel_pos) + vec2<f32>(0.5, 0.5) + pixel_offset)
        / vec2<f32>(f32(screen_width), f32(screen_height));
    let ndc = (screen_pos * 2.0 - vec2<f32>(1.0, 1.0)) * vec2<f32>(1.0, -1.0);
    let unprojected = inv_view_proj * vec4<f32>(ndc, 1.0, 1.0);
    return normalize(unprojected.xyz / unprojected.w);
}

// --- Phase-A G-buffer pack (renderFirstHit.fx `compressFirstHitData`) -------

// `compressFirstHitData` — pack the first-hit result into the `vec4<u32>`
// G-buffer element. The `base/` variant (HLSL `base/renderFirstHit.fx:18` —
// `compressFirstHitData(dist, normTangs, voxelTypeRaw, isDiffuse, entity)`) has
// 5 args: `.y = isDiffuse | ...` instead of the `albedo/` variant's `.y = 1 | ...`.
// (The Phase-A/A-2 call sites pass `1u` for `is_diffuse` until Batch 2 ports
// the `base/` first-hit — `09-design-b.md` §2.3.)
//
//   .x = entity        | (normTangs.x << 15)
//   .y = isDiffuse     | (normTangs.y << 15)
//   .z = voxelTypeRaw  | (normTangs.z << 15)
//   .w = f16(dist)&0x7FFF | (normTangs.w << 15)
fn compress_first_hit_data(
    dist: f32,
    norm_tangs: vec4<u32>,
    voxel_type_raw: u32,
    is_diffuse: u32,
    entity: u32,
) -> vec4<u32> {
    var first_hit: vec4<u32>;
    first_hit.x = entity | (norm_tangs.x << 15u);
    first_hit.y = is_diffuse | (norm_tangs.y << 15u);
    first_hit.z = voxel_type_raw | (norm_tangs.z << 15u);
    let dist_bits = pack2x16float(vec2<f32>(dist, 0.0)) & 0x7FFFu;
    first_hit.w = dist_bits | (norm_tangs.w << 15u);
    return first_hit;
}

// --- Phase-B: specular helpers (commonRenderPipeline.fxh) -------------------

// `getReflectanceFresnel` — Schlick Fresnel reflectance from an index-of-
// refraction triple (HLSL `getReflectanceFresnel`).
fn get_reflectance_fresnel(ior: vec3<f32>, cos_theta: f32) -> vec3<f32> {
    let r0 = pow((vec3<f32>(1.0) - ior) / (vec3<f32>(1.0) + ior), vec3<f32>(2.0));
    return r0 + (vec3<f32>(1.0) - r0) * pow(1.0 - cos_theta, 5.0);
}

// `getSpecularNormals` — pack the 3-bit normal index of each mirror-bounce
// plane (0..2) whose *next* plane is populated (HLSL `getSpecularNormals`).
fn get_specular_normals(hit: vec4<u32>) -> u32 {
    var normals = 0u;
    for (var i = 0u; i < 3u; i = i + 1u) {
        let next_normal_tang = hit[i + 1u] >> 15u;
        if (next_normal_tang != 0u) {
            normals |= ((hit[i] >> 15u) & 0x7u) << (i * 3u);
        }
    }
    return normals;
}

// `getTang` — the deepest populated plane's normal-tang code (HLSL `getTang`).
fn get_tang(first_hit: vec4<u32>) -> u32 {
    var normal_tang = 0u;
    for (var i = 0u; i < 4u; i = i + 1u) {
        let new_normal_tang = first_hit[i] >> 15u;
        if (new_normal_tang != 0u) {
            normal_tang = new_normal_tang;
        }
    }
    return normal_tang;
}

// --- Phase-B: screen-projection helpers ------------------------------------
// Port of `getScreenPosProjection` + `getScreenIndexProjection`
// (`commonRenderPipeline.fxh:133-152`). Promoted here from `taa.wgsl` (where
// A-2 kept them local) so `taa.wgsl` / `sample_refine.wgsl` /
// `spatial_resampling.wgsl` can share them (`09-design-b.md` §5.2). WGSL has no
// `out` params and no default args, so these return small structs and take
// `pixel_offset` explicitly.
//
// MATRIX CONVENTION: the HLSL `mul(float4(pos,1), transformation)` is the
// column-vector `transformation * vec4(pos, 1.0)` against a glam matrix — the
// `05-review.md` perspective-fix convention. Do NOT swap to `v * M`.

struct ScreenPosProj {
    valid: bool,
    screen_pos: vec2<f32>,
}

fn get_screen_pos_projection(
    screen_width: u32,
    screen_height: u32,
    pos: vec3<f32>,
    transformation: mat4x4<f32>,
) -> ScreenPosProj {
    var r: ScreenPosProj;
    let screen_projection = transformation * vec4<f32>(pos, 1.0);
    let ndc = screen_projection.xyz / screen_projection.w;
    if (ndc.x < -1.0 || ndc.x > 1.0 || ndc.y < -1.0 || ndc.y > 1.0
        || ndc.z < 0.0 || ndc.z > 1.0) {
        r.valid = false;
        r.screen_pos = vec2<f32>(0.0, 0.0);
        return r;
    }
    var ndc_y = ndc;
    ndc_y.y = ndc_y.y * -1.0;
    let ndc01 = (ndc_y.xy + vec2<f32>(1.0, 1.0)) * 0.5;
    r.valid = true;
    r.screen_pos = ndc01 * vec2<f32>(f32(screen_width), f32(screen_height));
    return r;
}

struct ScreenIndexProj {
    valid: bool,
    screen_index: u32,
}

fn get_screen_index_projection(
    screen_width: u32,
    screen_height: u32,
    pos: vec3<f32>,
    transformation: mat4x4<f32>,
    pixel_offset: vec2<f32>,
) -> ScreenIndexProj {
    let proj = get_screen_pos_projection(screen_width, screen_height, pos, transformation);
    // HLSL clamps `screenPos + pixelOffset` to `[0, (w-1, h-1)]` even when
    // `valid` is false — the index is still computed (and benignly clamped);
    // the caller gates on `valid`.
    let clamped = clamp(
        proj.screen_pos + pixel_offset,
        vec2<f32>(0.0, 0.0),
        vec2<f32>(f32(screen_width - 1u), f32(screen_height - 1u)),
    );
    let screen_pos_int = vec2<u32>(clamped);
    var r: ScreenIndexProj;
    r.valid = proj.valid;
    r.screen_index = screen_pos_int.x + screen_pos_int.y * screen_width;
    return r;
}

// --- Phase-B: the full specular `getHitDataFromPlanes` ---------------------
// Port of `commonRenderPipeline.fxh:154-213` — the 3-iteration specular-
// reflection loop + the tail. The `#ifdef ENTITIES` block (`:183-203`) is
// OMITTED (Phase B is entity-free — `09-design-b.md` §1 / §5.2), so the
// `entityInstancesHistory` + `taaIndex` parameters are dropped.
//
// When planes 1-3 are `HIT_UNDEFINED` the loop runs zero iterations and this
// reduces *exactly* to A-2's single-plane `get_hit_data_from_planes_a2` — so
// `taa.wgsl` calling this in place of its old local helper is not a behaviour
// change for the albedo path (`09-design-b.md` §5.2).
//
// `pos` is built from `cam_pos_frac` only — never adding `cam_pos_int` (the D1
// camera-relative trick), so the virtual hit position stays current-camera-int-
// relative.
fn get_hit_data_from_planes(
    first_hit: vec4<u32>,
    cam_pos_int: vec3<i32>,
    cam_pos_frac: vec3<f32>,
    ray_dir: vec3<f32>,
) -> FirstHitResult {
    var r: FirstHitResult;
    r.normal = vec3<f32>(0.0, 0.0, 0.0);
    r.normal_tang = first_hit.x >> 15u;
    r.pos = cam_pos_frac;
    r.dist = 0.0;
    r.normal_mirror_fac = vec3<f32>(1.0, 1.0, 1.0);
    r.ray_dir = ray_dir;

    for (var i = 0u; i < 3u; i = i + 1u) {
        let next_normal_tang = first_hit[i + 1u] >> 15u;
        if (next_normal_tang == HIT_UNDEFINED) {
            break;
        }
        // Apply reflection.
        r.normal_mirror_fac *= SPECULAR_MIRROR_FAC[r.normal_tang & 0x7u];
        r.normal = NORMAL[r.normal_tang & 0x7u];
        let ray_dir_comp_for_normal = abs(dot(r.ray_dir, r.normal));
        let dist_to_tang = abs(
            dot(r.pos, abs(r.normal))
            - (f32(r.normal_tang >> 3u) - dot(vec3<f32>(cam_pos_int), abs(r.normal)))
        );
        let dist_fac = dist_to_tang / ray_dir_comp_for_normal;
        r.dist += dist_fac;
        r.pos += r.ray_dir * dist_fac + r.normal * 0.01;
        r.ray_dir = reflect(r.ray_dir, r.normal);
        r.normal_tang = next_normal_tang;
    }

    // The `#ifdef ENTITIES` block is omitted — Phase B is entity-free.

    // Tail (`commonRenderPipeline.fxh:205-211`).
    r.normal = NORMAL[r.normal_tang & 0x7u];
    let ray_dir_comp_for_normal = abs(dot(r.ray_dir, r.normal));
    let dist_to_tang = abs(
        dot(r.pos, abs(r.normal))
        - (f32(r.normal_tang >> 3u) - dot(vec3<f32>(cam_pos_int), abs(r.normal)))
    );
    let dist_fac = dist_to_tang / ray_dir_comp_for_normal;
    r.dist += dist_fac;
    r.pos += r.ray_dir * dist_fac;
    return r;
}
