//! `streaming::noise_dispatch` — per-frame GPU dispatch wiring for the
//! streaming preset.
//!
//! Per `docs/orchestrate/streaming-world/02b-design-plan-b.md` §§ E + G:
//! Phase 2 routes the W5 stage-1 producer through a NEW shader
//! `noise_terrain.wgsl` instead of `generator_model.wgsl`. The output buffer
//! (`segment_voxel_buffer`) is byte-identical between the two shaders, so the
//! existing chunk_calc + bounds_calc chain runs over it unchanged.
//!
//! What this module owns:
//! - The Rust mirror of `NoiseTerrainParams` (the WGSL uniform block consumed
//!   by `noise_terrain.wgsl`), with static-asserted offsets so the WGSL
//!   `params.state` layout aligns with the Phase-1 `FnlState`.
//! - The shader-source helpers + bind-group layout descriptor + pipeline
//!   queue (mirrors `generator_model::*`).
//! - The combined-shader inliner (`build_noise_terrain_shader_src`), which
//!   concatenates `noise_fastnoiselite.wgsl` and `noise_terrain.wgsl` per the
//!   Phase-1 `build_oracle_dispatch_shader_src` precedent.
//!
//! The per-segment dispatch loop itself lives in
//! `render/construction/mod.rs`'s `naadf_gpu_producer_node` (a new
//! `streaming_mode_active` branch alongside the existing W5 + dense paths).
//! Reason: that node already has the right encoder + bind-group plumbing in
//! scope. Re-deriving it here would duplicate the W5 per-segment-submit
//! ordering fix (`mod.rs:2427-2453`).
//!
//! ## Extract-resource pattern
//!
//! The main-world `Residency` carries `admissions_this_frame` /
//! `evictions_this_frame`. The render-world mirrors these into a
//! [`StreamingExtractRender`] resource each frame via Bevy's `ExtractResource`.

use std::borrow::Cow;
use std::num::NonZeroU64;

use bevy::prelude::*;
use bevy::render::render_resource::{
    binding_types::{storage_buffer_sized, uniform_buffer_sized},
    BindGroupLayoutDescriptor, BindGroupLayoutEntries, BufferDescriptor, BufferUsages,
    CachedComputePipelineId, ComputePipelineDescriptor, PipelineCache, ShaderStages,
};
use bevy::render::renderer::{RenderDevice, RenderQueue};
use bevy::shader::Shader;
use bytemuck::{Pod, Zeroable};

use super::noise_fastnoiselite::NOISE_FASTNOISELITE_SHADER_SRC;
use super::noise_fastnoiselite_cpu_oracle::FnlState;
use super::residency::{Residency, SlotIndex, WorldSegmentPos};

/// Inlined WGSL noise-terrain source — `include_str!` of
/// `assets/shaders/noise_terrain.wgsl`. Relative to this `.rs` file.
pub const NOISE_TERRAIN_SHADER_SRC: &str =
    include_str!("../assets/shaders/noise_terrain.wgsl");

/// Asset path of the WGSL noise-terrain shader (for the `AssetServer.load`
/// production path; Phase 2 may use either the inlined-string or the asset-
/// loader path).
pub const NOISE_TERRAIN_SHADER_PATH: &str = "shaders/noise_terrain.wgsl";

/// `@workgroup_size(4, 4, 4)` per `noise_terrain.wgsl`.
pub const NOISE_TERRAIN_WORKGROUP_SIZE: u32 = 4;

/// Build the combined shader source by inlining `noise_fastnoiselite.wgsl`
/// ABOVE the `noise_terrain.wgsl` body. Same pattern as
/// [`super::noise_fastnoiselite::build_oracle_dispatch_shader_src`].
pub fn build_noise_terrain_shader_src() -> String {
    let mut combined = String::with_capacity(
        NOISE_FASTNOISELITE_SHADER_SRC.len() + NOISE_TERRAIN_SHADER_SRC.len() + 256,
    );
    // Strip `#define_import_path` from the noise module so the combined
    // single-translation-unit doesn't carry the directive.
    for line in NOISE_FASTNOISELITE_SHADER_SRC.lines() {
        if line.trim_start().starts_with("#define_import_path") {
            combined.push_str("// (stripped #define_import_path for inlined compilation)\n");
            continue;
        }
        combined.push_str(line);
        combined.push('\n');
    }
    combined.push('\n');
    // Append everything after the `// @begin` marker in the terrain shader.
    let mut past_marker = false;
    for line in NOISE_TERRAIN_SHADER_SRC.lines() {
        if !past_marker {
            if line.trim_start().starts_with("// @begin") {
                past_marker = true;
            }
            continue;
        }
        combined.push_str(line);
        combined.push('\n');
    }
    if !past_marker {
        // Fallback — marker missing, concatenate the whole file.
        combined.push_str(NOISE_TERRAIN_SHADER_SRC);
    }
    combined
}

/// Rust mirror of `NoiseTerrainParams` in `noise_terrain.wgsl`.
///
/// Layout (std140-compatible uniform — `align = 16` because the embedded
/// `FnlState` host-shareable struct is 16-aligned in WGSL std140; even though
/// its scalar members are only 4-aligned, top-level host-shared structs round
/// up to 16):
/// - Row 0 (offset 0, 16 B): `seg_origin_in_voxels_{xyz}` (i32) +
///   `terrain_voxel_type_id` (u32).
/// - Row 1 (offset 16, 16 B): `group_size_in_chunks_x/y` (u32) +
///   `sea_level` (f32) + `terrain_amplitude` (f32).
/// - Row 2 (offset 32, 16 B): farlands-precision shape A-lite
///   `seg_post_xform_{xyz}: f32` (precomputed `R · (seg_origin * frequency)`
///   in f64 on the CPU, cast to f32 for transport) + 4 B pad. See
///   `docs/orchestrate/farlands-precision/05-consolidated-log.md` § Design.
/// - Rows 3..7 (offset 48, 80 B): `FnlState`.
///
/// Total size = 128 B.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct NoiseTerrainParams {
    // Row 0
    pub seg_origin_in_voxels_x: i32,
    pub seg_origin_in_voxels_y: i32,
    pub seg_origin_in_voxels_z: i32,
    pub terrain_voxel_type_id: u32,
    // Row 1
    pub group_size_in_chunks_x: u32,
    pub group_size_in_chunks_y: u32,
    pub sea_level: f32,
    pub terrain_amplitude: f32,
    // Row 2 — farlands-precision shape A-lite (see crate docs).
    pub seg_post_xform_x: f32,
    pub seg_post_xform_y: f32,
    pub seg_post_xform_z: f32,
    pub _pad_row2: f32,
    // Rows 3..7 — FnlState (80 B).
    pub state: FnlState,
}

// Compile-time layout pins. Total size = 48 B header + 80 B FnlState = 128 B.
const _: () = assert!(std::mem::size_of::<NoiseTerrainParams>() == 128);
const _: () = assert!(std::mem::align_of::<NoiseTerrainParams>() == 16);
const _: () = assert!(std::mem::offset_of!(NoiseTerrainParams, seg_origin_in_voxels_x) == 0);
const _: () = assert!(std::mem::offset_of!(NoiseTerrainParams, group_size_in_chunks_x) == 16);
const _: () = assert!(std::mem::offset_of!(NoiseTerrainParams, seg_post_xform_x) == 32);
const _: () = assert!(std::mem::offset_of!(NoiseTerrainParams, state) == 48);

/// Build the `noise_terrain_layout` bind-group-layout descriptor.
///
/// Bindings (`@group(0)`):
/// - 0: `chunk_data_rw` — `segment_voxel_buffer` (same buffer chunk_calc
///   consumes as read-only on its side).
/// - 1: `params` — [`NoiseTerrainParams`] uniform.
pub fn noise_terrain_layout_descriptor() -> BindGroupLayoutDescriptor {
    let params_size =
        NonZeroU64::new(std::mem::size_of::<NoiseTerrainParams>() as u64).unwrap();
    BindGroupLayoutDescriptor::new(
        "naadf_streaming_noise_terrain_bind_group_layout",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::COMPUTE,
            (
                storage_buffer_sized(false, None),
                uniform_buffer_sized(false, Some(params_size)),
            ),
        ),
    )
}

/// Queue the `noise_terrain` pipeline against the given layout.
pub fn queue_noise_terrain_pipeline(
    asset_server: &AssetServer,
    pipeline_cache: &PipelineCache,
    layout: BindGroupLayoutDescriptor,
) -> CachedComputePipelineId {
    let shader = asset_server.load(NOISE_TERRAIN_SHADER_PATH);
    queue_noise_terrain_pipeline_with_handle(pipeline_cache, layout, shader)
}

/// Queue the `noise_terrain` pipeline against an already-resolved shader
/// handle. Used by the unit tests + the streaming pipeline init path that
/// builds the inlined shader source.
pub fn queue_noise_terrain_pipeline_with_handle(
    pipeline_cache: &PipelineCache,
    layout: BindGroupLayoutDescriptor,
    shader: Handle<Shader>,
) -> CachedComputePipelineId {
    pipeline_cache.queue_compute_pipeline(ComputePipelineDescriptor {
        label: Some("naadf_streaming_noise_terrain_pipeline".into()),
        layout: vec![layout],
        shader,
        entry_point: Some(Cow::from("fill_chunk_data_with_noise")),
        ..default()
    })
}

/// Allocate the `noise_terrain_params_buffer` (96 B uniform, rewritten in
/// place per admitted segment).
pub fn create_noise_terrain_params_buffer(
    device: &RenderDevice,
    queue: &RenderQueue,
) -> bevy::render::render_resource::Buffer {
    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("naadf_streaming_noise_terrain_params"),
        size: std::mem::size_of::<NoiseTerrainParams>() as u64,
        usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let zeroed: NoiseTerrainParams = Zeroable::zeroed();
    queue.write_buffer(&buf, 0, bytemuck::bytes_of(&zeroed));
    buf
}

// -----------------------------------------------------------------------------
// Render-world extract resource — per-frame mirror of `Residency`'s per-frame
// admissions/evictions.
// -----------------------------------------------------------------------------

/// Main-world `Resource` holding the long-lived strong handle to the
/// inlined-source `noise_terrain` shader. Seeded once at startup by
/// [`seed_noise_terrain_shader`]; the render-world `ExtractSchedule` mirrors
/// the handle into [`StreamingExtractRender::noise_terrain_shader`] so
/// `prepare_construction` can pick it up and queue the pipeline lazily.
///
/// **Why on the main world?** `Assets<Shader>` lives in the main world; the
/// render-world `PipelineCache` reads it via the standard asset-server
/// extraction. Registering the inlined-source shader once at main-world
/// startup is the simplest path to a stable handle (Bevy's render-world
/// `Assets<Shader>` isn't reliably reachable from `init_gpu_resource`
/// callbacks).
#[derive(Resource, Clone)]
pub struct StreamingShaderHandle(pub Handle<Shader>);

/// `Startup` system — register the inlined-source `noise_terrain` shader
/// (`build_noise_terrain_shader_src`) as an `Assets<Shader>` asset and stash
/// the strong handle in [`StreamingShaderHandle`]. Wired by
/// [`super::StreamingPlugin::build`].
pub fn seed_noise_terrain_shader(
    mut commands: Commands,
    mut shaders: ResMut<bevy::asset::Assets<bevy::shader::Shader>>,
) {
    let combined = build_noise_terrain_shader_src();
    let shader = bevy::shader::Shader::from_wgsl(
        combined,
        "shaders/noise_terrain_combined.wgsl",
    );
    let handle = shaders.add(shader);
    commands.insert_resource(StreamingShaderHandle(handle));
}

/// Render-world mirror of the main-world [`Residency`] per-frame deltas.
///
/// `ExtractSchedule` writes this from the main-world residency resource each
/// frame; the streaming-mode branch of `naadf_gpu_producer_node` consumes it.
#[derive(Resource, Clone, Debug)]
pub struct StreamingExtractRender {
    /// `true` when the main world is running the `ProceduralStreaming` preset.
    /// Off otherwise.
    pub streaming_mode_active: bool,
    /// `true` when the main world is running the `ProceduralStatic` preset
    /// (Phase 2.4 — independent of `streaming_mode_active`; the two are
    /// mutually exclusive). Drives the one-shot full-world dispatch branch
    /// in `naadf_gpu_producer_node`.
    pub static_mode_active: bool,
    /// Per-frame admissions (camera-distance-sorted, capped at
    /// `--max-segments-per-frame`).
    ///
    /// farlands-precision Phase 10
    /// (`docs/orchestrate/farlands-precision/10-consolidated-fix.md`) — the
    /// third element is the **binding-generation counter** captured at the
    /// moment Pass 3 of `residency_driver` bound the slot. The render-world
    /// producer node echoes this generation back via
    /// `push_dispatched_once_ack(slot, gen)` after each `submit`. Carrying the
    /// generation across the extract barrier lets `apply_dispatch_acks` (next
    /// frame's `PreUpdate`) drop stale ACKs for slots that were evicted +
    /// re-bound between dispatch and ACK.
    pub admissions_this_frame: Vec<(WorldSegmentPos, SlotIndex, u32)>,
    /// Per-frame evictions.
    pub evictions_this_frame: Vec<SlotIndex>,
    /// Camera-anchored sea level + amplitude + noise state — copied from the
    /// main-world [`super::chunk_source::NoiseChunkSource`].
    pub noise_state: FnlState,
    pub sea_level: f32,
    pub terrain_amplitude: f32,
    pub solid_voxel_type_id: u32,
    /// Mirror of the main-world [`StreamingShaderHandle`] — the inlined-source
    /// `noise_terrain` shader handle. `prepare_construction` queues the
    /// pipeline lazily once this becomes `Some`.
    pub noise_terrain_shader: Option<Handle<Shader>>,
    /// streaming-world Phase 2.6 — flat copy of
    /// [`Residency::window`]`::indirection_buffer()`. 512 u32s.
    /// [`upload_window_indirection`] copies this into the GPU buffer at
    /// `Render::Queue`.
    pub window_indirection: Vec<u32>,
    /// streaming-world Phase 2.6 — the live residency origin in segments.
    /// Used by the streaming dispatch loop to compute window-local positions
    /// (`local = world_seg - origin`) without needing to know slot indices.
    pub window_origin: bevy::math::IVec3,
    /// streaming-world Phase 2.11
    /// (`docs/orchestrate/streaming-world/03n-diagnosis-aadf-building.md`
    /// punch-list item 1) — mirrors `Residency::is_cold_start_complete()`.
    /// `true` once every slot in the window has been admitted at least once.
    /// Gates the W3 regime-1 seed in `prepare_construction` so the seed
    /// fires AFTER all chunks_buffer slots carry real chunk_calc-produced
    /// state — prevents the W3 chain from baking stale long-skip AADFs
    /// through yet-to-be-admitted zero-chunks (the bug in `03n` § Root
    /// cause). Steady-state boundary crossings drop this to false until
    /// the new admissions complete; the W3 seed only re-runs in scoped form
    /// via the per-admission re-seed (Phase 2.11 punch-list item 2) once
    /// cold-start is again complete.
    pub cold_start_complete: bool,
    /// streaming-world Phase 2.11
    /// (`03n-diagnosis-aadf-building.md` punch-list item 2) — `true` when
    /// this frame triggered any origin shift (evictions > 0 or
    /// admissions > 0). Drives the render-world W3 full-world re-seed
    /// dispatch.
    ///
    /// Why full-world re-seed (not scoped): the chunks_buffer is slot-
    /// indexed; AADFs are stored per slot. When origin shifts, the
    /// indirection table rebinds (slot S now at a different window-local
    /// position), but slot S's chunks_buffer data does NOT move. The
    /// AADFs in slot S's chunks describe neighbour relationships at
    /// PRE-SHIFT window-local coords. The renderer + bounds-chain
    /// interpret them via POST-SHIFT indirection → neighbour-via-indirection
    /// now resolves to a different slot, so the AADF skip distance may now
    /// "lie" (skip past terrain that is now adjacent in window-local space).
    ///
    /// Scope-aware re-seed (Phase 2.11 punch-list item 2's original
    /// proposal) covers ONLY the just-admitted segments + a 1-group
    /// border. That's too narrow: AADFs up to 31 chunks long can lie
    /// about chunks far from any admission boundary. The full-world
    /// re-seed (mark every group's mask bit, re-enqueue all 32768 groups
    /// at size 0) is the simple correct fix. Cost: the W3 regime-2
    /// background chain re-converges over ~30 frames at one bound size
    /// per round; user-visible during shift bursts, invisible at
    /// steady-state.
    pub w3_reseed_full_world: bool,
    /// streaming-world Phase 2.12
    /// (`docs/orchestrate/streaming-world/02e-design-phase-2-12.md` § B,
    /// MUST-1) — mirror of `Residency::clear_on_bind_queue`: slot indices
    /// whose binding changed this frame (newly bound in Pass 3). The
    /// render-world `clear_streaming_bound_slots` system drains this list
    /// at `Render::Queue` time, issuing one `clear_buffer` per slot on a
    /// single command encoder. Each `clear_buffer` zeroes 32 KiB
    /// (`CHUNKS_PER_SLOT * 8` = 4096 chunks × `vec2<u32>`). Cost:
    /// ~50 us per slot × up to 32 slots per shift = ~1.6 ms on shift
    /// frames; zero on steady-state non-shift frames.
    pub clear_on_bind_slots: Vec<SlotIndex>,
    /// farlands-precision Phase 12
    /// (`docs/orchestrate/farlands-precision/12b-architecture-v2-revised.md`
    /// § F4 option a) — flat copy of [`Residency::window`]`.generations_buffer()`.
    /// Same length and shape as [`Self::window_indirection`]: 512 u32s
    /// (one per slot in the 16×2×16 window). The producer's pop helper
    /// [`pop_admissions_batch_generation_validated`] uses this as the
    /// pop-time generation mirror — Layer 3 of the three-layer
    /// validation chain.
    pub window_generations: Vec<u32>,
    /// farlands-precision Phase 12
    /// (`docs/orchestrate/farlands-precision/12b-architecture-v2-revised.md`
    /// § Detailed touch list item 3) — mirror of
    /// `Residency::max_segments_per_frame` (the CLI's
    /// `--max-segments-per-frame` value, SSoT). Threaded through the extract
    /// so the producer's pop helper knows the per-render-frame cap WITHOUT
    /// hard-coding it on the render side. Per
    /// `feedback-ssot-vs-agentic-divergence`, the residency-side field is
    /// the single source of truth.
    pub max_segments_per_frame: u32,
}

impl Default for StreamingExtractRender {
    fn default() -> Self {
        // `FnlState` is `Pod + Zeroable` — a zeroed state is a valid empty
        // configuration. The `streaming_mode_active = false` discriminator
        // means consumers never read these defaults in practice.
        Self {
            streaming_mode_active: false,
            static_mode_active: false,
            admissions_this_frame: Vec::new(),
            evictions_this_frame: Vec::new(),
            noise_state: Zeroable::zeroed(),
            sea_level: 0.0,
            terrain_amplitude: 1.0,
            solid_voxel_type_id: 1,
            noise_terrain_shader: None,
            window_indirection: Vec::new(),
            window_origin: bevy::math::IVec3::ZERO,
            cold_start_complete: false,
            w3_reseed_full_world: false,
            clear_on_bind_slots: Vec::new(),
            window_generations: Vec::new(),
            // Default = 0 so the no-streaming case skips the pop entirely
            // (cap=0 → empty result). The streaming-active path overrides
            // with the residency SSoT below.
            max_segments_per_frame: 0,
        }
    }
}

/// `ExtractSchedule` system — mirror the main-world residency state into the
/// render-world [`StreamingExtractRender`] resource. Wired by the
/// [`super::StreamingPlugin`].
///
/// Phase 2.4 — also mirrors the `ProceduralStaticActive` marker resource so
/// the render-world picks up the static preset's one-shot dispatch branch.
/// The streaming and static branches are mutually exclusive (the install
/// paths insert exactly one of `Residency` / `ProceduralStaticActive` —
/// never both).
/// streaming-world Phase 2.12 (`02e-design-phase-2-12.md` § B) — static
/// cross-world accumulator for pending clear-on-bind slot ids. Extract
/// APPENDS to it from the main world; the render-world
/// `clear_streaming_bound_slots` system DRAINS it once `WorldGpu` is
/// available and the per-slot `clear_buffer` GPU command has been
/// recorded. This pattern survives the Frame-0 race where `WorldGpu`
/// isn't yet allocated by `prepare_world_gpu` (a build-once
/// `PrepareResources` system that may take 1-3 frames). A naive
/// `Vec<SlotIndex>` mirror on `StreamingExtractRender` would silently
/// drop the cold-start binds during that race window.
pub static PENDING_CLEAR_ON_BIND_SLOTS: std::sync::Mutex<Vec<SlotIndex>> =
    std::sync::Mutex::new(Vec::new());

/// streaming-world Phase 2.13
/// (`docs/orchestrate/streaming-world/03r-diagnosis-cold-start-gap.md` MUST-1)
/// — cross-world ACK accumulator for slot dispatches that the render-world
/// producer has actually submitted.
///
/// **Direction**: render world (producer node) APPENDS post-`submit`; main
/// world (`apply_dispatch_acks` in `PreUpdate`) DRAINS and inserts into
/// `Residency::dispatched_once`. Mirrors `PENDING_CLEAR_ON_BIND_SLOTS`'s
/// shape, but reverses the data flow.
///
/// **Why static**: same rationale as `PENDING_CLEAR_ON_BIND_SLOTS` — the
/// render-world `naadf_gpu_producer_node` writes from inside the render
/// graph's `Core3d::PostProcess` set; passing a `Resource` borrow into the
/// node would require it on the node's `In<…>` query, which is not how
/// the existing producer node is structured. A static `Mutex<Vec>` is the
/// minimum-surface analogue.
///
/// **Why deferred**: pre-Phase-2.13, `process_pending_admissions` inserted
/// slot ids into `Residency::dispatched_once` UNCONDITIONALLY at the moment
/// it picked them (`residency.rs:513`). The render-world producer node has
/// 11+ silent early-return paths covering "pipelines not yet compiled",
/// "WorldGpu not yet allocated", "bind groups not yet built", "params
/// buffers not yet allocated", etc. — every frame these fire, the main
/// world has already burned the slot into `dispatched_once` without the
/// dispatch firing. The filter at `residency.rs:502` then excludes those
/// slots forever (until eviction), and the chunks_buffer regions stay at
/// UNIFORM_EMPTY (the clear-on-bind state) — the cold-start gap diagnosed
/// in `03r`.
///
/// **Steady-state behaviour**: in the steady state, every frame the
/// producer dispatches `min(admissions_this_frame.len(),
/// max_segments_per_frame)` segments and pushes their slot ids here; next
/// frame's `apply_dispatch_acks` drains and inserts into
/// `dispatched_once`. Re-pick is impossible because the filter excludes
/// `dispatched_once` members. There is a single-frame window where a slot
/// can be re-picked — see `03s-impl-cold-start-fix.md` § Pre-impl
/// self-review Q1 for the race analysis (verdict: harmless, deterministic
/// duplicate dispatch).
///
/// **farlands-precision Phase 10**
/// (`docs/orchestrate/farlands-precision/10-consolidated-fix.md`): entries
/// now carry the slot's binding-generation counter at submit time. The
/// main-world `apply_dispatch_acks` validates the generation against
/// `WindowedSlotMap::generation_of(slot)`; mismatched generations are
/// dropped silently (the slot has been re-bound to a different world
/// segment between the producer's submit and the ACK drain — the new
/// binding owns its own dispatch lifecycle).
pub static PENDING_DISPATCHED_ONCE_SLOTS: std::sync::Mutex<Vec<(SlotIndex, u32)>> =
    std::sync::Mutex::new(Vec::new());

/// farlands-precision Phase 12
/// (`docs/orchestrate/farlands-precision/12b-architecture-v2-revised.md`) —
/// cross-world admissions queue. Mirrors [`PENDING_DISPATCHED_ONCE_SLOTS`]'s
/// shape but flows in the OPPOSITE direction: the **main world**
/// `residency_driver` (tail block, post-`process_pending_admissions`)
/// APPENDS per-frame admissions; the **render world** producer node
/// (`render/construction/mod.rs::naadf_gpu_producer_node`, streaming branch)
/// POPs up to `max_segments_per_frame` entries per render frame.
///
/// **Why static** (not on `StreamingExtractRender`): the per-render-frame
/// extract pattern overwrites the resource each frame, so the v2-original
/// design — drain at extract into the resource — loses entries when main
/// runs at a faster cadence than render (the next main frame's
/// `admissions_this_frame.clear()` at `residency.rs:529` wipes the Vec
/// BEFORE the next render frame's extract observes it). Putting the queue
/// in a cross-world `Mutex<HashMap<…>>` decouples it from the per-frame
/// extract overwrite — it accumulates across multiple main frames and the
/// producer pops at its own cadence. See `12b-architecture-v2-revised.md`
/// § F1 (sub-option a) and § "Steady-state queue size walk".
///
/// **Why `HashMap<(SlotIndex, u32), WorldSegmentPos>`**: the key is
/// `(slot, generation)` because the same slot can be re-bound to a
/// different world segment with a bumped generation between main frames.
/// Push-time consolidation in [`push_pending_admissions`] drops the older
/// generation when a newer one arrives, so the queue holds at most one
/// entry per slot at the LATEST generation. The value is the world segment
/// that pairs with `(slot, gen)` — the producer needs it to compute
/// `seg_origin_v` and to revalidate the binding via the
/// `window_indirection` mirror at pop time. The HashMap dedups identical
/// `(S, gen)` pushes across consecutive main frames (the canonical
/// "main runs 2× render and re-picks the same 4 slots until the ACKs
/// land" pattern — see Q4 race walk).
///
/// **Why `LazyLock`**: `HashMap::new()` is NOT a `const fn` in stable
/// Rust (`RandomState::new()` pulls process entropy), so a plain `static`
/// + `Mutex::new(HashMap::new())` won't compile. `LazyLock` is the stdlib
/// pattern; stable since 1.80 (current toolchain is 1.95).
pub static PENDING_ADMISSIONS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<(SlotIndex, u32), WorldSegmentPos>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// streaming-v2 Phase 3c-tail-C — cross-world readback signal queue.
///
/// The render-world `naadf_gpu_producer_node` (streaming branch) APPENDS
/// `(slot, generation)` here AFTER each per-admission `submit` lands (after
/// both Encoder 1 + Encoder 2 — voxel_bounds is the last per-admission submit
/// per `04-impl-3c-tail-B.md` § 9 S8). The render-world per-admission readback
/// state machine (`render/construction/readback.rs::
/// populate_streaming_snapshot_from_gpu_producer`) DRAINS this queue at
/// `ExtractSchedule` (after `extract_streaming_state`). On any non-empty drain
/// the state machine kicks off a full-buffer GPU→CPU readback cycle (chunks
/// + sized blocks/voxels) which, once mapped, repopulates `WorldDataSnapshot`
/// via the main-world handoff at [`PENDING_SNAPSHOT_POPULATION`] below.
///
/// **Why a separate queue** (not reusing `PENDING_DISPATCHED_ONCE_SLOTS` or
/// observing `admissions_this_frame` at extract-time):
/// - `PENDING_DISPATCHED_ONCE_SLOTS` is drained by the main-world
///   `apply_dispatch_acks` system PreUpdate; reading it from the render-world
///   would race the drain.
/// - `admissions_this_frame` is the residency_driver's per-frame output; the
///   producer may pop a different set after revalidation
///   (`pop_admissions_batch_generation_validated` drops stale entries). The
///   producer's actual dispatch is the load-bearing signal — we mirror exactly
///   what the producer dispatched.
///
/// **Steady-state size**: ≤ `max_segments_per_frame` entries per frame
/// (4 by default). Cold-start: up to ~32 entries across the 8-frame admission
/// burst, bounded by the per-frame admission cap. The readback drains all
/// queued entries per cycle and gates fresh issue on `state == NotStarted`,
/// so the queue auto-drains as the state machine progresses.
pub static PENDING_READBACK_SLOTS: std::sync::Mutex<Vec<(SlotIndex, u32)>> =
    std::sync::Mutex::new(Vec::new());

/// streaming-v2 Phase 3c-tail-C — render-world → main-world snapshot
/// population payload. The render-world readback state machine writes here
/// once a full-buffer readback cycle's `map_async` callbacks have all fired
/// + the CPU-side `Vec`s have been built. The main-world drain system
/// (`streaming::apply_snapshot_populations`, registered in
/// `StreamingPlugin::build`'s `PreUpdate`, ordered `.after(apply_dispatch_acks)
/// .before(residency_driver)`) DRAINS this queue and calls
/// `WorldDataSnapshot::populate_slot` for each spatial bucket the readback
/// covered.
///
/// **Spatial bucket per entry** = a 4096-chunk contiguous slice of the
/// flat-spatial `chunks` buffer. Total buckets across the world =
/// `WORLD_SIZE_IN_CHUNKS.x * .y * .z / CHUNKS_PER_SLOT = 256*32*256 / 4096
/// = 512`. Each readback cycle pushes one [`SnapshotPopulationBatch`] holding
/// the full set of 512 buckets' worth of data, sized so the main-world
/// applier can iterate them deterministically.
///
/// **Why drain on main world**: `WorldDataSnapshot` lives in the main world
/// (per `voxel/grid.rs:245` install). Mutating it from the render-world
/// requires `ResMut<MainWorld>` access; cleaner to ship the bytemuck'd vecs
/// across the boundary and let the main-world drain own the mutation.
///
/// **Bounded**: at most a few payloads queue if main-world cadence drops
/// behind render-world cadence (which is unusual since main runs first per
/// frame). The drain runs every `PreUpdate`; steady-state queue depth is 0–1.
pub static PENDING_SNAPSHOT_POPULATION: std::sync::Mutex<Vec<SnapshotPopulationBatch>> =
    std::sync::Mutex::new(Vec::new());

/// streaming-v2 Phase 3c-tail-C — cross-world payload for the readback
/// state machine's main-world handoff. One `SnapshotPopulationBatch`
/// represents the full output of a single readback cycle (one full-buffer
/// readback of `WorldGpu::{chunks, blocks, voxels}`), sliced into
/// per-spatial-bucket views the main-world drain forwards to
/// `WorldDataSnapshot::populate_slot`.
///
/// See [`PENDING_SNAPSHOT_POPULATION`] for the queueing pattern.
#[derive(Debug)]
pub struct SnapshotPopulationBatch {
    /// Full `chunks_buffer` `.x` channel readback — `WORLD_SIZE_IN_CHUNKS.x
    /// * .y * .z` u32s total. The chunks buffer on GPU is `array<vec2<u32>>`;
    /// we keep only the `.x` channel (chunk state) per the W5 readback pattern
    /// at `readback.rs:478-482`. Indexing: `chunks_full[spatial_idx]` where
    /// `spatial_idx = z*sx*sy + y*sx + x` (the `chunk_calc.wgsl` flat-spatial
    /// layout that the producer writes to).
    pub chunks_full: Vec<u32>,
    /// Sized blocks readback — `min(blocks_alloc_len_u32s, world_chunks*64)`
    /// u32s. Sized to cover the WORLD's full block range under the streaming
    /// preset (where `gpu_producer_enabled = true`'s `blocks_alloc_len` is
    /// `chunk_count*64`). The producer writes block words at
    /// `blocks[chunk_idx*64 + block_in_chunk]` so the layout matches
    /// `WorldDataSnapshot::block_at_spatial(spatial_chunk_idx, block_in_chunk)
    /// = blocks_full[spatial_chunk_idx*64 + block_in_chunk]`.
    pub blocks_full: Vec<u32>,
    /// Sized voxels readback — `min(voxels_alloc_len_u32s, world_chunks*
    /// VOXEL_U32S_PER_CHUNK_BUDGETED)` u32s. The producer writes voxel pair
    /// words at `voxels[(chunk_idx*64+block)*32+local_pair_idx]` so the layout
    /// matches `WorldDataSnapshot::voxel_pair_at_spatial(spatial_chunk_idx,
    /// pair_in_chunk) = voxels_full[spatial_chunk_idx*2048 + pair_in_chunk]`.
    pub voxels_full: Vec<u32>,
    /// Diagnostic — readback cycle counter (monotonically increasing). Logged
    /// by the main-world applier so the cross-cycle ordering is visible in
    /// the e2e gate's per-frame trace.
    pub cycle: u32,
    /// Diagnostic — number of (slot, generation) entries the readback
    /// observed from `PENDING_READBACK_SLOTS` when it kicked off this cycle.
    /// Useful for confirming "readback responds to producer pushes" without
    /// reading the producer log directly.
    pub observed_readback_slots: u32,
}

/// streaming-v2 Phase 3c-tail-C — producer-side push helper. Called by
/// `naadf_gpu_producer_node`'s streaming branch AFTER both per-admission
/// `submit` calls land (Encoder 1 + Encoder 2; voxel_bounds is the last
/// per-admission submit). Public so the producer module can append from
/// outside this crate.
///
/// Pairs with [`drain_pending_readback_slots`] — the readback state machine's
/// drain helper called at the start of each readback cycle to snapshot the
/// pending set + clear it atomically.
pub fn push_pending_readback(slot: SlotIndex, generation: u32) {
    if let Ok(mut acc) = PENDING_READBACK_SLOTS.lock() {
        acc.push((slot, generation));
    }
}

/// streaming-v2 Phase 3c-tail-C — readback-state-machine drain helper.
/// Atomically returns the current queue contents + clears the queue. Called
/// by the readback state machine when transitioning `NotStarted →
/// CopiesIssued` to record which slots motivated the cycle (diagnostic +
/// "should we kick off a fresh cycle?" gate).
pub fn drain_pending_readback_slots() -> Vec<(SlotIndex, u32)> {
    match PENDING_READBACK_SLOTS.lock() {
        Ok(mut acc) => std::mem::take(&mut *acc),
        Err(_) => Vec::new(),
    }
}

/// streaming-v2 Phase 3c-tail-C — observability surface for diagnostics. O(1)
/// under the existing Mutex; lock poisoning returns 0 (best-effort).
pub fn pending_readback_slots_count() -> usize {
    match PENDING_READBACK_SLOTS.lock() {
        Ok(acc) => acc.len(),
        Err(_) => 0,
    }
}

/// streaming-v2 Phase 3c-tail-C — main-world drain helper. Returns the queued
/// `SnapshotPopulationBatch`es + clears the queue atomically. Called by
/// `streaming::apply_snapshot_populations` in `PreUpdate`.
pub fn drain_pending_snapshot_populations() -> Vec<SnapshotPopulationBatch> {
    match PENDING_SNAPSHOT_POPULATION.lock() {
        Ok(mut acc) => std::mem::take(&mut *acc),
        Err(_) => Vec::new(),
    }
}

/// streaming-v2 Phase 3c-tail-C — render-world publish helper. Called by the
/// readback state machine once a full-buffer readback cycle's CPU-side Vecs
/// have been built. Pushes the payload onto [`PENDING_SNAPSHOT_POPULATION`].
pub fn publish_snapshot_population(batch: SnapshotPopulationBatch) {
    if let Ok(mut acc) = PENDING_SNAPSHOT_POPULATION.lock() {
        acc.push(batch);
    }
}

/// Producer-node helper: push a `(slot, generation)` pair onto
/// `PENDING_DISPATCHED_ONCE_SLOTS` after a successful `render_queue.submit`.
/// Public so `render/construction/mod.rs::naadf_gpu_producer_node` can call
/// it from the streaming branch.
///
/// farlands-precision Phase 10 — the generation is the value the producer
/// received via the per-admission triple `(world_seg, slot, gen)` in
/// `StreamingExtractRender.admissions_this_frame`; it is the
/// `WindowedSlotMap::generation_of(slot)` captured at the moment Pass 3 of
/// `residency_driver` bound the slot. `apply_dispatch_acks` consults the
/// generation to discriminate ACKs for the current binding from stale ACKs
/// for a prior binding of the same slot.
pub fn push_dispatched_once_ack(slot: SlotIndex, generation: u32) {
    if let Ok(mut acc) = PENDING_DISPATCHED_ONCE_SLOTS.lock() {
        acc.push((slot, generation));
    }
}

/// farlands-precision Phase 12 — push a batch of per-frame admissions onto
/// the cross-world [`PENDING_ADMISSIONS`] queue. Called from the **main
/// world** at the tail of `residency_driver` after
/// `process_pending_admissions` populates `Residency::admissions_this_frame`
/// (drained via `std::mem::take`).
///
/// **Push-time consolidation** (the load-bearing race protection per F4
/// option a): for each `(W_new, S, gen_new)` in `drained`, this function
/// drops any existing `(S, gen_old)` entries with `gen_old < gen_new` from
/// the HashMap. Single-threaded main-world ordering guarantees `gen_new`
/// is the latest binding-generation for `S` at the moment of the push, so
/// any prior in-flight entry for the same slot represents a stale binding
/// (the slot was evicted-and-rebound between the prior push and this one).
///
/// After consolidation, the entry is upserted into the HashMap. Identical
/// `(S, gen)` pushes (the canonical Q4 case — same slot, same generation,
/// same world; no intervening ACK so the same 4 slots are re-picked) are
/// idempotent — the HashMap insertion is just a no-op upsert at the same
/// `(key, value)`.
///
/// See `docs/orchestrate/farlands-precision/12b-architecture-v2-revised.md`
/// § Detailed touch list item 1 + § Q6 race walk.
pub fn push_pending_admissions(
    drained: Vec<(WorldSegmentPos, SlotIndex, u32)>,
) {
    if drained.is_empty() {
        return;
    }
    let Ok(mut queue) = PENDING_ADMISSIONS.lock() else {
        return;
    };
    for (world, slot, gen_new) in drained {
        // Drop any existing `(slot, gen_old)` with `gen_old < gen_new`.
        // The HashMap typically holds at most a few entries per slot
        // (steady-state ≤ cap entries total under F1 (a)'s walk), so the
        // scan is microseconds.
        queue.retain(|(s_existing, g_existing), _| {
            !(*s_existing == slot && *g_existing < gen_new)
        });
        // Upsert. Idempotent when `(slot, gen_new)` already present.
        queue.insert((slot, gen_new), world);
    }
}

/// farlands-precision Phase 12 — pop up to `cap` admissions from
/// [`PENDING_ADMISSIONS`] for the render-world producer to dispatch.
///
/// Three validation layers run while the lock is held (cheapest first;
/// mismatched entries are REMOVED from the HashMap so they don't linger):
///
/// 1. **Window bounds**: `world_seg - window_origin` must fall inside
///    `[0, window_size[axis])` for every axis. If the seg-pos has
///    drifted out of the camera window since push (a camera teleport
///    between push and pop), drop the entry.
/// 2. **Indirection match**: `window_indirection[pack(local)]` must equal
///    `slot.0`. If the slot is no longer bound at this local position (the
///    indirection table now points the local position at a different slot,
///    OR the slot is unbound entirely — `EMPTY_SLOT`), drop the entry.
/// 3. **Generation match** (F4 option a): `window_generations[slot.0 as usize]`
///    must equal the entry's `gen`. The bind may still exist at this slot
///    but at a DIFFERENT generation (the slot was evicted-and-rebound
///    between push and pop; an older generation is stale). Drop on
///    mismatch.
///
/// All three validations happen inside the same lock acquisition; mismatched
/// entries are removed from the HashMap as we walk it. The validated
/// candidates are sorted gen-descending then SlotIndex-ascending
/// (deterministic order across runs); the first up to `cap` triples are
/// removed from the HashMap and returned to the caller.
///
/// **Why pop-time generation revalidation exists** even though push-time
/// consolidation already drops older-gen entries: belt-and-suspenders. If
/// a future refactor breaks the push-time consolidation, the pop-time
/// generation mirror catches the stale entry against the live extract's
/// mirror. See `12b-architecture-v2-revised.md` § F4 option (a).
pub fn pop_admissions_batch_generation_validated(
    cap: usize,
    window_indirection: &[u32],
    window_generations: &[u32],
    window_origin: bevy::math::IVec3,
    window_size: [u32; 3],
) -> Vec<(WorldSegmentPos, SlotIndex, u32)> {
    if cap == 0 {
        return Vec::new();
    }
    let Ok(mut queue) = PENDING_ADMISSIONS.lock() else {
        return Vec::new();
    };
    // Collect (and drop mismatched) into a validated candidate Vec while
    // holding the lock. Cheaper layers first so the predicate short-
    // circuits on stale entries before touching the indirection/generation
    // arrays.
    //
    // We collect into a Vec first because the HashMap iteration order is
    // non-deterministic. Sorting + cap-take happens against the validated
    // Vec; we then remove the chosen entries from the HashMap.
    let mut to_remove: Vec<(SlotIndex, u32)> = Vec::new();
    let mut validated: Vec<((SlotIndex, u32), WorldSegmentPos)> = Vec::new();
    for ((slot, gen), world) in queue.iter() {
        // Layer 1: window bounds.
        let local = world.0 - window_origin;
        if local.x < 0
            || local.x >= window_size[0] as i32
            || local.y < 0
            || local.y >= window_size[1] as i32
            || local.z < 0
            || local.z >= window_size[2] as i32
        {
            to_remove.push((*slot, *gen));
            continue;
        }
        // Layer 2: indirection match. `pack` mirrors `WindowedSlotMap::pack`
        // — row-major X-fastest: `idx = (lz * y + ly) * x + lx`.
        let idx = ((local.z as u32) * window_size[1] + (local.y as u32))
            * window_size[0]
            + (local.x as u32);
        if let Some(actual_slot) = window_indirection.get(idx as usize).copied() {
            if actual_slot != slot.0 {
                to_remove.push((*slot, *gen));
                continue;
            }
        } else {
            // indirection buffer shorter than expected — treat as miss.
            to_remove.push((*slot, *gen));
            continue;
        }
        // Layer 3: generation match.
        if let Some(actual_gen) = window_generations.get(slot.0 as usize).copied() {
            if actual_gen != *gen {
                to_remove.push((*slot, *gen));
                continue;
            }
        } else {
            // generations buffer shorter than expected — treat as miss.
            to_remove.push((*slot, *gen));
            continue;
        }
        validated.push(((*slot, *gen), *world));
    }
    // Remove the mismatched entries so they don't accumulate.
    for key in to_remove {
        queue.remove(&key);
    }
    // Sort validated gen-descending then SlotIndex-ascending (deterministic).
    validated.sort_by(|a, b| {
        // Descending by gen first (newer first).
        b.0 .1
            .cmp(&a.0 .1)
            // Then ascending by slot for deterministic ordering at the
            // same gen.
            .then_with(|| a.0 .0 .0.cmp(&b.0 .0 .0))
    });
    let take = cap.min(validated.len());
    let mut out = Vec::with_capacity(take);
    for ((slot, gen), world) in validated.into_iter().take(take) {
        queue.remove(&(slot, gen));
        out.push((world, slot, gen));
    }
    out
}

/// farlands-precision Phase 12 — observability surface for
/// [`super::residency::StreamingDiagnostics`] (mirror of
/// [`pending_clear_on_bind_count`] / [`pending_dispatch_ack_count`]).
///
/// Returns the current depth of [`PENDING_ADMISSIONS`] (the cross-world
/// admissions queue). A non-zero depth at frame N >> cold-start budget
/// signals one of:
/// - main world picked admissions but the render world hasn't fired enough
///   render frames to drain them yet (the expected cadence-divergence case);
/// - the producer is wedged on an early-return guard (pipelines not yet
///   compiled / `WorldGpu` not yet allocated);
/// - a teleport-burst just admitted many new segments and the queue is
///   bounded at ≤ 2 × window_size during the burst (the F4 worst case).
///
/// Cheap O(1) under the existing Mutex. Lock poisoning returns 0 (best-effort).
pub fn pending_admissions_count() -> usize {
    match PENDING_ADMISSIONS.lock() {
        Ok(q) => q.len(),
        Err(_) => 0,
    }
}

/// streaming-world Phase 2.14.d — observability surface for
/// [`super::residency::StreamingDiagnostics`].
///
/// Returns the current depth of `PENDING_CLEAR_ON_BIND_SLOTS` (the cross-world
/// accumulator that the main-world residency_driver APPENDS to on bind, and
/// that the render-world `clear_streaming_bound_slots` DRAINS once `WorldGpu`
/// is available). A non-zero depth at frame N >> 0 signals one of:
/// - cold-start in progress (the initial 512 binds are still draining);
/// - `WorldGpu` initialization stalled (the drainer cannot run);
/// - a new burst of binds just landed (steady-state shift).
///
/// Cheap O(1) under the existing Mutex. If the lock is poisoned (a panicking
/// holder), returns 0 — diagnostics are best-effort and must not propagate
/// poisoning.
pub fn pending_clear_on_bind_count() -> usize {
    match PENDING_CLEAR_ON_BIND_SLOTS.lock() {
        Ok(acc) => acc.len(),
        Err(_) => 0,
    }
}

/// streaming-world Phase 2.14.d — observability surface for
/// [`super::residency::StreamingDiagnostics`].
///
/// Returns the current depth of `PENDING_DISPATCHED_ONCE_SLOTS` (the
/// cross-world ACK accumulator that the render-world producer APPENDS to
/// post-submit, and that the main-world `apply_dispatch_acks` DRAINS each
/// `PreUpdate`). A non-zero depth indicates ACKs in flight that haven't yet
/// been merged into `Residency::dispatched_once`.
///
/// Cheap O(1) under the existing Mutex. Lock poisoning returns 0 (best-effort).
pub fn pending_dispatch_ack_count() -> usize {
    match PENDING_DISPATCHED_ONCE_SLOTS.lock() {
        Ok(acc) => acc.len(),
        Err(_) => 0,
    }
}

pub fn extract_streaming_state(
    mut commands: Commands,
    main_world: ResMut<bevy::render::MainWorld>,
) {
    // streaming-world Phase 2.12 — `ResMut<MainWorld>` so the extract can
    // DRAIN `Residency::clear_on_bind_queue` atomically into the cross-
    // world `PENDING_CLEAR_ON_BIND_SLOTS` accumulator. The accumulator
    // outlives any single frame, so a Frame-0 race where `WorldGpu`
    // isn't yet allocated does NOT lose binds — they stay in
    // `PENDING_CLEAR_ON_BIND_SLOTS` until the render system drains them.
    // Mirrors the `extract_world_changes` ResMut<MainWorld> pattern at
    // `render/construction/mod.rs:815-832`.
    let main_world: &mut bevy::ecs::world::World = &mut **main_world.into_inner();

    let shader = main_world
        .get_resource::<StreamingShaderHandle>()
        .map(|s| s.0.clone());
    let static_active = main_world
        .get_resource::<super::chunk_source::ProceduralStaticActive>()
        .is_some();
    if static_active {
        // Static preset path: NoiseChunkSource is the only required companion;
        // there is no Residency.
        let Some(chunk_source) =
            main_world.get_resource::<super::chunk_source::NoiseChunkSource>()
        else {
            // NoiseChunkSource missing — should never happen if the install
            // path ran. Emit a default-ish state with the shader handle so
            // the pipeline-queue path can still progress.
            let mut default_state = StreamingExtractRender::default();
            default_state.noise_terrain_shader = shader;
            commands.insert_resource(default_state);
            return;
        };
        commands.insert_resource(StreamingExtractRender {
            streaming_mode_active: false,
            static_mode_active: true,
            admissions_this_frame: Vec::new(),
            evictions_this_frame: Vec::new(),
            noise_state: chunk_source.state,
            sea_level: chunk_source.sea_level,
            terrain_amplitude: chunk_source.terrain_amplitude,
            solid_voxel_type_id: chunk_source.solid_voxel_type_id,
            noise_terrain_shader: shader,
            // Static preset never uses the indirection table — it writes at
            // absolute world chunk coords via the flat-coord layout.
            window_indirection: Vec::new(),
            window_origin: bevy::math::IVec3::ZERO,
            // Static preset: not streaming, so the W3 cold-start gate is
            // irrelevant; the static branch flips `bounds_initialized = true`
            // directly. Set to false; the streaming-only W3 seed gate
            // (`!streaming_active` branch) doesn't consume this field.
            cold_start_complete: false,
            w3_reseed_full_world: false,
            clear_on_bind_slots: Vec::new(),
            // farlands-precision Phase 12 — static preset uses neither
            // generations nor the per-frame admissions cap.
            window_generations: Vec::new(),
            max_segments_per_frame: 0,
        });
        return;
    }
    // Read main-world NoiseChunkSource (read-only, optional).
    let chunk_source_data = main_world
        .get_resource::<super::chunk_source::NoiseChunkSource>()
        .map(|c| {
            (
                c.state,
                c.sea_level,
                c.terrain_amplitude,
                c.solid_voxel_type_id,
            )
        });

    // Now take the mutable Residency borrow (needed to DRAIN the
    // clear-on-bind queue atomically with extract — see § B above).
    let Some(mut residency) = main_world.get_resource_mut::<Residency>() else {
        // Even when streaming isn't active, propagate the shader handle so
        // the lazy queue path picks it up the moment streaming flips on.
        let mut default_state = StreamingExtractRender::default();
        default_state.noise_terrain_shader = shader;
        commands.insert_resource(default_state);
        return;
    };
    let Some((noise_state, sea_level, terrain_amplitude, solid_voxel_type_id)) =
        chunk_source_data
    else {
        let mut default_state = StreamingExtractRender::default();
        default_state.noise_terrain_shader = shader;
        commands.insert_resource(default_state);
        return;
    };
    // streaming-world Phase 2.11 — flag a full-world W3 re-seed when this
    // frame had any origin shift (admissions or evictions). The chunks_buffer
    // is slot-indexed; AADFs are interpreted via the indirection table.
    // Origin shifts rebind indirection without moving the chunks_buffer data,
    // so all slot-stored AADFs become stale (they describe neighbours at
    // PRE-SHIFT window-local positions; the renderer now resolves neighbours
    // via POST-SHIFT indirection → potentially different slots with
    // potentially-solid content). Simple correct fix: full-world re-seed
    // (re-enqueues all 32768 groups at bound_size 0; the chain reconverges
    // over ~30 frames at 1 round per axis-size combo). Gated on
    // `cold_start_complete` so cold-start admissions don't repeatedly fire
    // the seed.
    let w3_reseed_full_world = !residency.admissions_this_frame.is_empty()
        || !residency.evictions_this_frame.is_empty();

    // Phase 2.12 (`02e-design-phase-2-12.md` § B) — DRAIN the main-world
    // `clear_on_bind_queue` into the cross-world `PENDING_CLEAR_ON_BIND_SLOTS`
    // accumulator. `std::mem::take` moves the Vec out of main-world residency
    // (replacing it with an empty Vec); the freed slot-id list is appended to
    // the accumulator which the render-world drains once `WorldGpu` is ready.
    // This survives the Frame-0 race where `WorldGpu` isn't yet allocated by
    // the build-once `prepare_world_gpu` system.
    let drained_from_main = std::mem::take(&mut residency.clear_on_bind_queue);
    if !drained_from_main.is_empty() {
        if let Ok(mut acc) = PENDING_CLEAR_ON_BIND_SLOTS.lock() {
            acc.extend(drained_from_main);
        }
    }

    commands.insert_resource(StreamingExtractRender {
        streaming_mode_active: true,
        static_mode_active: false,
        // farlands-precision Phase 12
        // (`docs/orchestrate/farlands-precision/12b-architecture-v2-revised.md`
        // § Load-bearing data-flow change) — the producer no longer reads
        // `admissions_this_frame` off the extract. The drain moved to the
        // tail of `residency_driver` (main world, every main frame), where
        // it pushes into the cross-world `PENDING_ADMISSIONS` queue. The
        // producer pops from that queue at its own cadence. We retain the
        // field on the extract for layout/compat but populate it EMPTY here.
        admissions_this_frame: Vec::new(),
        evictions_this_frame: residency.evictions_this_frame.clone(),
        noise_state,
        sea_level,
        terrain_amplitude,
        solid_voxel_type_id,
        noise_terrain_shader: shader,
        // Phase 2.6 — copy the live indirection table so
        // `upload_window_indirection` (Render::Queue) can write it to GPU.
        // 2 KB clone per frame — cheap.
        window_indirection: residency.window.indirection_buffer().to_vec(),
        window_origin: residency.window.origin(),
        cold_start_complete: residency.is_cold_start_complete(),
        w3_reseed_full_world,
        // Phase 2.12 — the `clear_on_bind_slots` field on
        // `StreamingExtractRender` is retained for compatibility but is now
        // populated EMPTY. The render-world clear system reads
        // `PENDING_CLEAR_ON_BIND_SLOTS` directly (the cross-world
        // accumulator survives the Frame-0 `WorldGpu`-not-ready race).
        clear_on_bind_slots: Vec::new(),
        // farlands-precision Phase 12 — clone the per-slot generations
        // buffer parallel to `window_indirection`. The producer's pop
        // helper uses this as the pop-time generation-mirror (Layer 3
        // of the three-layer validation chain). 2 KB clone per frame.
        window_generations: residency.window.generations_buffer().to_vec(),
        // farlands-precision Phase 12 — mirror the residency's CLI-driven
        // cap. SSoT lives in `Residency::max_segments_per_frame`
        // (`residency.rs:90`). Per `feedback-ssot-vs-agentic-divergence`,
        // never hard-code on the render side.
        max_segments_per_frame: residency.max_segments_per_frame,
    });
}


// -----------------------------------------------------------------------------
// Phase 2.6 — per-frame GPU upload of the window indirection table.
// -----------------------------------------------------------------------------

/// Render-app `Render::Queue` system — write the
/// [`StreamingExtractRender::window_indirection`] bytes into the GPU buffer
/// `ConstructionGpu::window_indirection_buffer` (allocated in
/// `prepare_construction` on the first streaming-active frame).
///
/// Runs in `Render::Queue` so the write_buffer call happens BEFORE the
/// producer node consumes the bind group (the renderer-side world bind
/// group binds the same buffer at `@group(0) @binding(8)`).
///
/// Per `docs/orchestrate/streaming-world/02c-design-windowed-slot-map.md` § D6
/// — dedicated upload system, separate from `prepare_construction`'s
/// allocation site.
pub fn upload_window_indirection(
    gpu: Option<bevy::prelude::Res<crate::render::construction::ConstructionGpu>>,
    streaming_extract: Option<bevy::prelude::Res<StreamingExtractRender>>,
    render_queue: bevy::prelude::Res<RenderQueue>,
) {
    let (Some(gpu), Some(s)) = (gpu, streaming_extract) else {
        return;
    };
    if !s.streaming_mode_active {
        return;
    }
    if s.window_indirection.is_empty() {
        return;
    }
    let Some(buf) = gpu.window_indirection_buffer.as_ref() else {
        return;
    };
    render_queue.write_buffer(buf, 0, bytemuck::cast_slice(&s.window_indirection));
}

// -----------------------------------------------------------------------------
// streaming-world Phase 2.12 — clear-on-bind chunks_buffer system
// (`docs/orchestrate/streaming-world/02e-design-phase-2-12.md` § B, MUST-1).
// -----------------------------------------------------------------------------

/// Render-app `Render::Queue` system — zero a slot's `chunks_buffer` region
/// the same frame `residency_driver`'s Pass 3 rebound that slot.
///
/// **Why this exists**: when origin shifts, up to 32 slots are evicted +
/// rebound to new world segments. `residency_driver` writes the new
/// indirection entries SYNCHRONOUSLY (`windowed_slot_map.rs::bind()`), but
/// the per-admission producer node only processes `max_segments_per_frame = 4`
/// admissions per frame. For the other ~28 rebound slots, the indirection
/// table points the NEW window-local positions at slots whose `chunks_buffer`
/// region STILL CONTAINS the previously-evicted segment's data. The renderer
/// + W3 bounds chain read this stale data as if it were current — producing
/// the "ghost of old terrain" visual corruption diagnosed in
/// `03p-diagnosis-remaining-bugs.md` § Bug 1.
///
/// **The fix**: every slot in `StreamingExtractRender::clear_on_bind_slots`
/// has its `chunks_buffer` region zeroed on a single command encoder before
/// the producer node runs. Post-clear, the chunks decode as `state = 0 >>
/// 30 = UNIFORM_EMPTY, AADFs = 0` — readers see UNIFORM_EMPTY (sky) for
/// un-admitted-yet slots, NOT ghost data.
///
/// **Cost**: ~50 us per slot × up to 32 slots per shift = ~1.6 ms on shift
/// frames; zero on steady-state non-shift frames (the list is empty).
///
/// **Ordering**: runs in `Render::Queue` (same set as
/// [`upload_window_indirection`]). Both must run BEFORE the producer node
/// (which lives in `Core3d::PostProcess`). Order between the two doesn't
/// matter — both write to GPU storage buffers; the renderer's first
/// chunks-buffer read happens at the start of the render-graph pass, well
/// after `Render::Queue`.
///
/// The per-admission `clear_buffer` call at `mod.rs:3301-3305` (Phase 2.11
/// item 3) is RETAINED as defensive code — for the 4-of-32 slots that
/// ALSO admit this frame, both clears fire (idempotent on zero data;
/// wgpu auto-merges the COPY-DST→COPY-DST barriers).
pub fn clear_streaming_bound_slots(
    world_gpu: Option<bevy::prelude::Res<crate::render::prepare::WorldGpu>>,
    streaming_extract: Option<bevy::prelude::Res<StreamingExtractRender>>,
    render_device: bevy::prelude::Res<bevy::render::renderer::RenderDevice>,
    render_queue: bevy::prelude::Res<RenderQueue>,
) {
    let (Some(world_gpu), Some(s)) = (world_gpu, streaming_extract) else {
        // Either `WorldGpu` not yet allocated by `prepare_world_gpu` (build-
        // once system; takes 1-3 frames on cold-start) or the
        // `StreamingExtractRender` resource isn't yet present (extract hasn't
        // run for the first time). Bail; the slot ids stay in
        // `PENDING_CLEAR_ON_BIND_SLOTS` for the next frame.
        return;
    };
    if !s.streaming_mode_active {
        return;
    }
    // Drain the cross-world accumulator. Survives Frame-0 races where
    // `WorldGpu` was unavailable.
    let pending: Vec<SlotIndex> = match PENDING_CLEAR_ON_BIND_SLOTS.lock() {
        Ok(mut acc) => std::mem::take(&mut *acc),
        Err(_) => return,
    };
    if pending.is_empty() {
        return;
    }
    /// 4096 chunks per slot (16×16×16 chunks per segment).
    const CHUNKS_PER_SLOT: u32 = 4096;
    /// `vec2<u32>` = 8 bytes per chunk_pair.
    const CHUNK_PAIR_BYTES: u64 = 8;
    let slot_size_bytes = (CHUNKS_PER_SLOT as u64) * CHUNK_PAIR_BYTES;
    let mut enc = render_device.create_command_encoder(
        &bevy::render::render_resource::CommandEncoderDescriptor {
            label: Some("naadf_streaming_clear_bound_slots_encoder"),
        },
    );
    for slot in &pending {
        let slot_offset_bytes = (slot.0 as u64) * slot_size_bytes;
        enc.clear_buffer(
            &world_gpu.chunks_buffer,
            slot_offset_bytes,
            Some(slot_size_bytes),
        );
    }
    render_queue.submit([enc.finish()]);
    bevy::log::debug!(
        "streaming-world Phase 2.12: cleared {} chunks_buffer slot region(s) \
         (clear-on-bind)",
        pending.len(),
    );
}

/// Build the [`NoiseTerrainParams`] for one segment admission.
///
/// **farlands-precision shape A-lite**: precomputes `R · (seg_origin *
/// frequency)` in f64 on the CPU and stores the post-rotation post-frequency
/// origin contribution as three f32 fields. The GPU adds the small local
/// contribution (also in post-transform space) and calls
/// `fnl_gen_fractal_fbm_3d` directly — bypassing the lossy `f32(seg + local)`
/// cast that previously caused 2×-coarser-voxel aliasing past `|coord| ≥
/// 2^23`. See `docs/orchestrate/farlands-precision/05-consolidated-log.md`.
pub fn build_noise_terrain_params(
    seg_origin_in_voxels: IVec3,
    state: &StreamingExtractRender,
    segment_chunks: u32,
) -> NoiseTerrainParams {
    // farlands-precision shape A-lite: the GPU-side fix hard-wires the FBM
    // dispatch in `noise_terrain.wgsl`. In debug builds, catch the case
    // where a future preset passes a non-FBM fractal type — at runtime that
    // would silently mis-sample. (Release builds skip the check to keep the
    // hot dispatch path branch-free.)
    debug_assert_eq!(
        state.noise_state.fractal_type,
        super::noise_fastnoiselite_cpu_oracle::fractal_type::FBM,
        "noise_terrain dispatch (farlands-precision shape A-lite) hard-wires \
         the FBM fractal path; non-FBM noise states would mis-sample",
    );
    let (xform_x, xform_y, xform_z) = transform_seg_origin_to_post_freq_rotation(
        &state.noise_state,
        seg_origin_in_voxels,
    );
    NoiseTerrainParams {
        seg_origin_in_voxels_x: seg_origin_in_voxels.x,
        seg_origin_in_voxels_y: seg_origin_in_voxels.y,
        seg_origin_in_voxels_z: seg_origin_in_voxels.z,
        terrain_voxel_type_id: state.solid_voxel_type_id,
        group_size_in_chunks_x: segment_chunks,
        group_size_in_chunks_y: segment_chunks,
        sea_level: state.sea_level,
        terrain_amplitude: state.terrain_amplitude,
        seg_post_xform_x: xform_x as f32,
        seg_post_xform_y: xform_y as f32,
        seg_post_xform_z: xform_z as f32,
        _pad_row2: 0.0,
        state: state.noise_state,
    }
}

/// **farlands-precision shape A-lite** — CPU-side f64 mirror of the
/// `fnl_transform_noise_coordinate_3d` step in
/// `crates/bevy_naadf/src/assets/shaders/noise_fastnoiselite.wgsl:533-563`.
///
/// Returns `R · (seg_origin_in_voxels * state.frequency)` per axis, in f64,
/// where `R` is the rotation matrix selected by
/// `state.rotation_type_3d` (and `state.noise_type` for the
/// `FNL_ROTATION_NONE + OPENSIMPLEX2/2S` special case).
///
/// The result is cast to f32 by the caller for transport in the uniform; this
/// function operates entirely in f64 so that the rotation's mixing of three
/// large-coordinate axes (`(2/3)*(px+py+pz)`) doesn't lose ULP precision.
fn transform_seg_origin_to_post_freq_rotation(
    state: &FnlState,
    seg_origin_in_voxels: IVec3,
) -> (f64, f64, f64) {
    use super::noise_fastnoiselite_cpu_oracle::{noise_type, rotation_type};

    let freq = state.frequency as f64;
    let mut px = (seg_origin_in_voxels.x as f64) * freq;
    let mut py = (seg_origin_in_voxels.y as f64) * freq;
    let mut pz = (seg_origin_in_voxels.z as f64) * freq;

    // Mirror of `fnl_transform_noise_coordinate_3d`
    // (`noise_fastnoiselite.wgsl:533-563`) in f64. Constants taken verbatim
    // from the WGSL file.
    if state.rotation_type_3d == rotation_type::IMPROVE_XY_PLANES {
        let xy = px + py;
        let s2 = xy * -0.211324865405187;
        let zp = pz * 0.577350269189626;
        let nx = px + s2 - zp;
        let ny = py + s2 - zp;
        let nz = zp + xy * 0.577350269189626;
        px = nx;
        py = ny;
        pz = nz;
    } else if state.rotation_type_3d == rotation_type::IMPROVE_XZ_PLANES {
        let xz = px + pz;
        let s2 = xz * -0.211324865405187;
        let yp = py * 0.577350269189626;
        let nx = px + s2 - yp;
        let nz = pz + s2 - yp;
        let ny = yp + xz * 0.577350269189626;
        px = nx;
        py = ny;
        pz = nz;
    } else if state.noise_type == noise_type::OPEN_SIMPLEX2
        || state.noise_type == noise_type::OPEN_SIMPLEX2S
    {
        // FNL_ROTATION_NONE + OpenSimplex2/2S: apply the implicit
        // (2/3, 2/3, 2/3) rotation.
        let r3 = 2.0_f64 / 3.0_f64;
        let r = (px + py + pz) * r3;
        let nx = r - px;
        let ny = r - py;
        let nz = r - pz;
        px = nx;
        py = ny;
        pz = nz;
    }
    // else: no rotation (FNL_ROTATION_NONE + non-OpenSimplex2 noise type).

    (px, py, pz)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_terrain_params_layout() {
        // farlands-precision shape A-lite: layout grew from 112 → 128 B
        // (one new Row 2 with seg_post_xform_{xyz} + pad).
        assert_eq!(std::mem::size_of::<NoiseTerrainParams>(), 128);
        assert_eq!(std::mem::align_of::<NoiseTerrainParams>(), 16);
        // Sanity-check Row 0 fields:
        assert_eq!(std::mem::offset_of!(NoiseTerrainParams, seg_origin_in_voxels_x), 0);
        assert_eq!(std::mem::offset_of!(NoiseTerrainParams, terrain_voxel_type_id), 12);
        // Row 1
        assert_eq!(std::mem::offset_of!(NoiseTerrainParams, group_size_in_chunks_x), 16);
        assert_eq!(std::mem::offset_of!(NoiseTerrainParams, sea_level), 24);
        // Row 2 (NEW — farlands-precision shape A-lite).
        assert_eq!(std::mem::offset_of!(NoiseTerrainParams, seg_post_xform_x), 32);
        assert_eq!(std::mem::offset_of!(NoiseTerrainParams, seg_post_xform_y), 36);
        assert_eq!(std::mem::offset_of!(NoiseTerrainParams, seg_post_xform_z), 40);
        assert_eq!(std::mem::offset_of!(NoiseTerrainParams, _pad_row2), 44);
        // FnlState starts at row 3.
        assert_eq!(std::mem::offset_of!(NoiseTerrainParams, state), 48);
    }

    #[test]
    fn transform_seg_origin_matches_fnl_transform_for_simple_terrain() {
        // farlands-precision shape A-lite: regression test that the CPU-side
        // f64 `transform_seg_origin_to_post_freq_rotation` reproduces the
        // upstream `fnl_transform_noise_coordinate_3d` (WGSL) within f32 ULP
        // for representative seg_origin values, in the SimpleTerrain
        // configuration (OpenSimplex2 + rotation NONE).

        let state = super::super::chunk_source::default_simple_terrain_state();

        // For each test seg_origin, compute the f64 transform on CPU side and
        // compare against a direct f32 sanity computation (the rotation
        // matrix entries are dyadic rationals so the f32 and f64 results
        // agree to ~ULP at small-magnitude inputs).
        let cases: [IVec3; 4] = [
            IVec3::new(0, 0, 0),
            IVec3::new(256, 0, 256),
            IVec3::new(1_000_000, 0, 1_000_000),
            // Past the f32 alias threshold (2^23). At this magnitude the
            // direct-f32 reference computation is itself slightly imprecise,
            // so we use a wider tolerance below.
            IVec3::new(20_000_000, 0, 20_000_000),
        ];

        for seg in cases.iter().copied() {
            let (px, py, pz) =
                super::transform_seg_origin_to_post_freq_rotation(&state, seg);

            // Reference: do the same arithmetic naively in f64 (we don't
            // have a separate independent oracle here; this regression test
            // pins the function's current shape so a future change has to
            // be explicit). The check below is that the precompute is
            // self-consistent and matches the documented formula.
            let freq = state.frequency as f64;
            let dx = (seg.x as f64) * freq;
            let dy = (seg.y as f64) * freq;
            let dz = (seg.z as f64) * freq;
            let r3 = 2.0_f64 / 3.0_f64;
            let r = (dx + dy + dz) * r3;
            let ex = r - dx;
            let ey = r - dy;
            let ez = r - dz;

            assert!(
                (px - ex).abs() < 1e-12,
                "px mismatch for seg={:?}: got {}, expected {}",
                seg,
                px,
                ex
            );
            assert!((py - ey).abs() < 1e-12, "py mismatch for seg={:?}", seg);
            assert!((pz - ez).abs() < 1e-12, "pz mismatch for seg={:?}", seg);
        }
    }

    #[test]
    fn noise_identity_invariant_seg_plus_local_addition() {
        // farlands-precision shape A-lite — the noise-identity sanity check
        // from `01-context.md` § "CRITICAL gotcha":
        //
        // For any (seg, local) where local fits in [0, SEGMENT_VOXELS), the
        // CPU-precomputed post-transform seg PLUS the local-side post-
        // transform contribution must equal the post-transform of (seg +
        // local). I.e., the linear-decomposition equation
        //
        //     R · ((seg + local) * f) = R · (seg * f) + R · (local * f)
        //
        // holds in the f64 + f32 hybrid precision we use, up to a small
        // tolerance set by f32 precision at the post-transform magnitude.

        let state = super::super::chunk_source::default_simple_terrain_state();

        // Mirror the WGSL `fnl_transform_local_3d` logic: rotation applied to
        // the small local-post-freq input. For OpenSimplex2 + rotation NONE,
        // this is the (2/3, 2/3, 2/3) rotation.
        fn local_post_xform(state: &FnlState, local: IVec3) -> (f32, f32, f32) {
            let freq = state.frequency;
            let lx = (local.x as f32) * freq;
            let ly = (local.y as f32) * freq;
            let lz = (local.z as f32) * freq;
            let r3 = 2.0_f32 / 3.0_f32;
            let r = (lx + ly + lz) * r3;
            (r - lx, r - ly, r - lz)
        }

        // Test segs and local offsets — focus on the case where seg is large
        // (precision-critical) and local is small (any value in [0, 256)).
        let cases: [(IVec3, IVec3); 4] = [
            (IVec3::new(0, 0, 0), IVec3::new(123, 45, 200)),
            (IVec3::new(256, 0, 256), IVec3::new(1, 2, 3)),
            (IVec3::new(1_000_000, 0, 1_000_000), IVec3::new(100, 50, 200)),
            (IVec3::new(20_000_000, 0, 20_000_000), IVec3::new(64, 32, 96)),
        ];

        for (seg, local) in cases.iter().copied() {
            let (sx, sy, sz) = super::transform_seg_origin_to_post_freq_rotation(
                &state, seg,
            );
            let (lx, ly, lz) = local_post_xform(&state, local);

            // Our split-precision reconstruction: cast seg to f32 (the
            // uniform-transport step) then add the f32 local.
            let total_x = (sx as f32) + lx;
            let total_y = (sy as f32) + ly;
            let total_z = (sz as f32) + lz;

            // Reference: compute the entire post-transform in f64 for the
            // combined (seg + local). This is the "ground truth" the GPU
            // would compute if it had f64.
            let combined = IVec3::new(seg.x + local.x, seg.y + local.y, seg.z + local.z);
            let (rx, ry, rz) = super::transform_seg_origin_to_post_freq_rotation(
                &state, combined,
            );

            // Tolerance: at the combined post-transform magnitude, f32 has
            // relative precision ~1e-7. So absolute tolerance =
            // 1e-6 * max(|rx|, |ry|, |rz|) + 1e-5 (floor for small values).
            let mag = rx.abs().max(ry.abs()).max(rz.abs()) as f32;
            let tol = 1e-6_f32 * mag + 1e-4_f32;

            assert!(
                (total_x - rx as f32).abs() < tol,
                "x mismatch for seg={:?} local={:?}: got {}, expected {} \
                 (tol={})",
                seg,
                local,
                total_x,
                rx,
                tol,
            );
            assert!(
                (total_y - ry as f32).abs() < tol,
                "y mismatch for seg={:?} local={:?}: got {}, expected {} \
                 (tol={})",
                seg,
                local,
                total_y,
                ry,
                tol,
            );
            assert!(
                (total_z - rz as f32).abs() < tol,
                "z mismatch for seg={:?} local={:?}: got {}, expected {} \
                 (tol={})",
                seg,
                local,
                total_z,
                rz,
                tol,
            );
        }
    }

    #[test]
    fn shader_inliner_strips_directive_and_finds_marker() {
        let src = build_noise_terrain_shader_src();
        assert!(src.contains("fn fnl_get_noise_3d"), "noise module not inlined");
        assert!(
            src.contains("fn fill_chunk_data_with_noise"),
            "noise_terrain entry point missing"
        );
        let has_directive = src
            .lines()
            .any(|line| line.trim_start().starts_with("#define_import_path"));
        assert!(!has_directive, "#define_import_path leaked into combined");
        let has_marker = src.lines().any(|line| line.trim_start().starts_with("// @begin"));
        assert!(!has_marker, "// @begin marker leaked");
    }
}
