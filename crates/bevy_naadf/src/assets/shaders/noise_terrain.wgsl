// noise_terrain.wgsl — sliding-window streaming-world noise → segment_voxel_buffer.
//
// Phase-2 deliverable of `docs/orchestrate/streaming-world/02b-design-plan-b.md` § E.1.
//
// Drop-in replacement for `generator_model.wgsl::fill_chunk_data_with_model_data`
// (W5 stage-1 producer) in the streaming preset. The output byte layout is
// **byte-identical** to what `generator_model.wgsl` produces:
//
//   chunk_data_rw[group_index * 2048 + local_index * 32 + i] = voxel1 | (voxel2 << 16u)
//
// where each voxel is `(1u << 15) | type_id` for solid, `0` for empty.
//
// Composition with Phase 1: the Rust harness inlines
// `noise_fastnoiselite.wgsl` ABOVE this file's `// @begin` marker (the same
// pattern Phase 1 uses for `noise_oracle_dispatch.wgsl`).
//
// Classification (OQ.1 — height-relative, per `02b-design-plan-b.md` § Phase 2
// design refinements):
//
//   let n = fnl_get_noise_3d(state, world_x, world_y, world_z);
//   let height_term = (sea_level - world_y) / terrain_amplitude;
//   let is_solid = (n + height_term) > 0.0;
//
// Produces ground + rolling hills + caves Minecraft-style.

// @begin

// `NoiseTerrainParams` mirrors `crate::streaming::noise_dispatch::NoiseTerrainParams`
// in the Rust port — 80 B `FnlState` + a few scalar params + segment origin,
// padded to a single uniform.
struct NoiseTerrainParams {
    // Row 0 (offset 0): segment origin in voxels (signed i32 — segments live in
    // world coords).
    seg_origin_in_voxels_x: i32,
    seg_origin_in_voxels_y: i32,
    seg_origin_in_voxels_z: i32,
    terrain_voxel_type_id: u32,  // low 15 bits = VoxelTypeId for solid voxels.
    // Row 1 (offset 16): segment-cubic dispatch shape + classification config.
    group_size_in_chunks_x: u32, // X stride for `group_index`.
    group_size_in_chunks_y: u32, // Y stride for `group_index`.
    sea_level: f32,              // world-Y at which `noise == 0` flips solid/empty.
    terrain_amplitude: f32,      // height span over which noise transitions.
    // Row 2 (offset 32): farlands-precision shape A-lite — `R · (seg_origin
    // * frequency)` precomputed in f64 on the CPU, cast to f32 for transport.
    // The GPU adds the small `R · (local * frequency)` contribution and
    // dispatches `fnl_gen_fractal_fbm_3d` directly. See
    // `docs/orchestrate/farlands-precision/05-consolidated-log.md`.
    seg_post_xform_x: f32,
    seg_post_xform_y: f32,
    seg_post_xform_z: f32,
    _pad_row2: f32,
    // Rows 3..7 (offset 48): the full FnlState (80 B = 5 × 16-byte rows).
    state: FnlState,
};

@group(0) @binding(0) var<storage, read_write> chunk_data_rw: array<u32>;
@group(0) @binding(1) var<uniform> params: NoiseTerrainParams;

// Solid-voxel encoding (matches `generator_model.wgsl:149-154`).
const VOXEL_FULL_FLAG_LOCAL: u32 = (1u << 15u);
const VOXEL_PAYLOAD_MASK_LOCAL: u32 = 0x7FFFu;

/// **farlands-precision shape A-lite** — local-side mirror of
/// `fnl_transform_noise_coordinate_3d` (`noise_fastnoiselite.wgsl:533-563`).
/// Takes a small `(local * frequency)` input and applies the rotation matrix
/// selected by `state.rotation_type_3d` / `state.noise_type`. Constants are
/// verbatim from the upstream WGSL helper. Operating on small inputs (max
/// `SEGMENT_VOXELS * frequency = 256 * 0.02 = 5.12` for SimpleTerrain) so f32
/// is exact throughout.
fn fnl_transform_local_3d(state: FnlState, p_in: vec3<f32>) -> vec3<f32> {
    var p = p_in;
    let rot = state.rotation_type_3d;
    if (rot == FNL_ROTATION_IMPROVE_XY_PLANES) {
        let xy = p.x + p.y;
        let s2 = xy * -0.211324865405187;
        let zp = p.z * 0.577350269189626;
        let nx = p.x + s2 - zp;
        let ny = p.y + s2 - zp;
        let nz = zp + xy * 0.577350269189626;
        p = vec3<f32>(nx, ny, nz);
    } else if (rot == FNL_ROTATION_IMPROVE_XZ_PLANES) {
        let xz = p.x + p.z;
        let s2 = xz * -0.211324865405187;
        let yp = p.y * 0.577350269189626;
        let nx = p.x + s2 - yp;
        let nz = p.z + s2 - yp;
        let ny = yp + xz * 0.577350269189626;
        p = vec3<f32>(nx, ny, nz);
    } else {
        let nt = state.noise_type;
        if (nt == FNL_NOISE_OPENSIMPLEX2 || nt == FNL_NOISE_OPENSIMPLEX2S) {
            let r3 = 2.0 / 3.0;
            let r = (p.x + p.y + p.z) * r3;
            p = vec3<f32>(r - p.x, r - p.y, r - p.z);
        }
    }
    return p;
}

/// Per-voxel classification.
///
/// **farlands-precision shape A-lite**: we no longer cast the absolute world-
/// voxel coords to f32 (the bug). Instead we take the **local** offset
/// (in `[0, SEGMENT_VOXELS)`, so always representable exactly) and the world
/// Y as f32 (small in the streaming preset, see
/// `docs/orchestrate/farlands-precision/05-consolidated-log.md` §
/// "Independent review" (f)). The X/Z noise input is reconstructed as
/// `seg_post_xform + R · (local * frequency)` — see `compute_noise_at_local`
/// below.
///
/// `n + (sea_level - y) / terrain_amplitude > 0 → solid`.
fn classify_voxel(local_offset_x: u32, world_y_i: i32, local_offset_z: u32, local_offset_y: u32) -> u32 {
    let world_y_f = f32(world_y_i);

    // Reconstruct the post-transform noise coordinate. Linear decomposition:
    //   R · ((seg + local) * f) = R · (seg * f) + R · (local * f)
    // CPU precomputed the first term in f64 → params.seg_post_xform_*.
    let local_post_freq = vec3<f32>(
        f32(i32(local_offset_x)) * params.state.frequency,
        f32(i32(local_offset_y)) * params.state.frequency,
        f32(i32(local_offset_z)) * params.state.frequency,
    );
    let local_post_xform = fnl_transform_local_3d(params.state, local_post_freq);
    let total_post_xform = vec3<f32>(
        params.seg_post_xform_x + local_post_xform.x,
        params.seg_post_xform_y + local_post_xform.y,
        params.seg_post_xform_z + local_post_xform.z,
    );

    // Direct FBM dispatch — bypasses `fnl_get_noise_3d`'s pre-transform
    // step (which we've already done in extended precision above). The
    // streaming preset hard-wires fractal_type=FBM; if a future preset adds
    // other fractal modes, dispatch on `params.state.fractal_type` here.
    let n = fnl_gen_fractal_fbm_3d(
        params.state,
        total_post_xform.x,
        total_post_xform.y,
        total_post_xform.z,
    );
    let height_term = (params.sea_level - world_y_f) / params.terrain_amplitude;
    if ((n + height_term) > 0.0) {
        return (params.terrain_voxel_type_id & VOXEL_PAYLOAD_MASK_LOCAL) | VOXEL_FULL_FLAG_LOCAL;
    }
    return 0u;
}

/// `numthreads(4,4,4)` — one workgroup per chunk in the segment; 64 threads
/// per workgroup, each handling 32 u32s × 2 voxels = 64 voxels' worth.
/// Same dispatch shape as `generator_model.wgsl:121-122`.
@compute @workgroup_size(4, 4, 4)
fn fill_chunk_data_with_noise(
    @builtin(local_invocation_id) local_id: vec3<u32>,
    @builtin(workgroup_id) group_id: vec3<u32>,
    @builtin(local_invocation_index) local_index: u32,
) {
    // Match `generator_model.wgsl:130-132` flat-index math so the output buffer
    // layout is byte-identical.
    let group_index = group_id.x
        + group_id.y * params.group_size_in_chunks_x
        + group_id.z * params.group_size_in_chunks_x * params.group_size_in_chunks_y;

    for (var i: u32 = 0u; i < 32u; i = i + 1u) {
        let i2 = i * 2u;
        // Voxel-pair position inside this thread's 4×4×4 block (matches
        // `generator_model.wgsl:137`).
        let voxel_pos_in_block = vec3<u32>(i2 % 4u, (i2 / 4u) % 4u, i2 / 16u);

        // Local (within-segment) voxel offset in u32 components. Bounded by
        // SEGMENT_VOXELS = 256, so always fits in f32 with full precision.
        let local_offset_x = group_id.x * 16u + local_id.x * 4u + voxel_pos_in_block.x;
        let local_offset_y = group_id.y * 16u + local_id.y * 4u + voxel_pos_in_block.y;
        let local_offset_z = group_id.z * 16u + local_id.z * 4u + voxel_pos_in_block.z;

        // World-Y is the only world coord we still cast to f32. World-Y is
        // small in the streaming preset (camera Y bounded near sea_level
        // ≈ 256). See `05-consolidated-log.md` § Independent review (f).
        let world_y1_i = params.seg_origin_in_voxels_y + i32(local_offset_y);

        // farlands-precision shape A-lite: pass the local offset directly
        // to `classify_voxel`; X/Z noise input is reconstructed inside via
        // `params.seg_post_xform_* + R · (local * frequency)`. NO
        // `f32(seg + local)` cast — that was the precision bug.
        //
        // Voxel 2 is `world_x + 1` (the X-pair packing matches
        // `generator_model.wgsl:146`). For the noise input that means
        // `local_offset_x + 1u` — the +1 stays in the small local-offset
        // range (max 256), exactly representable.
        let v1 = classify_voxel(local_offset_x,        world_y1_i, local_offset_z, local_offset_y);
        let v2 = classify_voxel(local_offset_x + 1u,   world_y1_i, local_offset_z, local_offset_y);

        // Pack the two voxels into one u32 of `chunk_data` (matches
        // `generator_model.wgsl:157-158`).
        let dst = group_index * 2048u + local_index * 32u + i;
        chunk_data_rw[dst] = v1 | (v2 << 16u);
    }
}
