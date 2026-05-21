//! streaming-v2 Phase 3f — bounded per-pick GPU→CPU readback for the
//! streaming editor mouse-pick.
//!
//! ## Why
//!
//! Under `GridPreset::ProceduralStreaming` the GPU producer generates
//! terrain but the CPU mirror (`WorldData::{chunks,blocks,voxels}_cpu`)
//! stays empty for un-edited terrain — the port-as-is `streaming_chunk_index`
//! WRITE path only grows the mirror at spatial offsets it has *written*
//! (Phase 3e, `04-impl-3e-port-as-is.md` § 4.3). So `WorldData::ray_traversal`
//! — the CPU mouse-pick — returns `None` over un-edited streaming terrain and
//! the editor brush never fires.
//!
//! The previous streaming-v2 phases "solved" this with a per-admission
//! GPU→CPU readback of the whole world buffer (~1.5 GiB/cycle) — a perf-budget
//! violation deleted in Phase 3e. This module is the *budget-respecting*
//! replacement: a **bounded per-pick readback**.
//!
//! ## What crosses GPU→CPU
//!
//! A mouse-pick is one ray for one cursor pixel. The GPU first-hit pass
//! (`naadf_first_hit.wgsl::calc_first_hit`) already writes a per-pixel
//! G-buffer (`FrameGpu::first_hit_data`, one `vec4<u32>` per pixel) every
//! frame. The data the pick needs is *one pixel* of that G-buffer — **16
//! bytes**. This module copies exactly that one 16-byte slice out of the
//! existing G-buffer per pick. No shader change, no new GPU buffer, no
//! per-frame or per-admission transfer — a fixed 16-byte `copy_buffer_to_buffer`
//! followed by a `map_async`.
//!
//! The G-buffer element packs (`render_pipeline_common.wgsl::compress_first_hit_data`):
//!   - `.z & 0x7FFF` — `voxelTypeRaw`, the hit voxel's 15-bit type id;
//!   - `.w & 0x7FFF` — `f16(distanceRay)`, the hit distance in voxels along
//!     the primary ray (a non-negative 15-bit f16, sign bit masked off).
//! `distanceRay < 0` (encoded `0`) ⇒ the ray missed all terrain.
//!
//! The pick path reconstructs the world-space hit from its *own* cursor ray
//! plus the read-back distance: `world_pos = camera_pos + ray_dir * dist`.
//! The camera ray and the renderer's primary ray share a direction and an
//! origin (the camera world position); the only divergence is f16 distance
//! quantisation (ulp ≈ dist/1024 — well under one voxel cell for picking
//! ranges).
//!
//! ## Cross-frame `map_async` state machine
//!
//! Mirrors the W5 `render/construction/readback.rs::CpuMirrorReadback`
//! shape — a stage enum + a staging buffer + an `Arc<AtomicBool>` flipped by
//! the `map_async` callback — but scoped to **one pixel / one hit** instead
//! of the whole world. Target-agnostic: `Device::poll(Poll)` drives the
//! callback on native, the JS event loop drives it on WebGPU.
//!
//! The readback runs continuously: each cycle reads the *currently requested*
//! pick pixel (`GpuPickRequest`, a main-world resource the editor / e2e gate
//! sets to the cursor pixel), and on completion publishes a `GpuPickResult`
//! into the main world. A pick that lands a few frames before the result is
//! published reads the most-recent `GpuPickResult` — at 240 FPS the 2-3 frame
//! request→result latency is imperceptible to a cursor.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use bevy::math::{IVec3, UVec2, Vec3};
use bevy::prelude::*;
use bevy::render::render_resource::{
    Buffer, BufferDescriptor, BufferUsages, CommandEncoderDescriptor, MapMode, PollType,
};
use bevy::render::renderer::{RenderDevice, RenderQueue};

/// Frame budget for the cross-frame pick readback state machine. If a cycle
/// does not progress past `Pending` within this many ticks the system emits
/// a diagnostic and force-resets to `Idle` (so the next pick can re-arm).
/// 600 frames ≈ 10 s @ 60 fps — per `feedback-e2e-gates-must-fail-fast.md`.
pub const PICK_READBACK_STALL_BUDGET_FRAMES: u32 = 600;

/// Bytes copied per pick — one G-buffer `vec4<u32>` element.
pub const PICK_READBACK_BYTES: u64 = 16;

// ---------------------------------------------------------------------------
// Main-world resources
// ---------------------------------------------------------------------------

/// Main-world resource — the pixel the bounded pick readback should resolve.
///
/// Set by the editor (`apply_edit_tool`) to the current cursor pixel, or by
/// the e2e mouse-pick gate to the framebuffer-centre pixel. The render-world
/// readback system reads this each cycle and copies that one G-buffer pixel.
///
/// `generation` bumps every time the request changes; `GpuPickResult` carries
/// the `generation` it was resolved against so a consumer can tell a fresh
/// result from a stale one.
#[derive(Resource, Debug, Clone, Copy, Default)]
pub struct GpuPickRequest {
    /// Cursor pixel in framebuffer coordinates (x, y). The G-buffer index is
    /// `y * screen_width + x`.
    pub pixel: UVec2,
    /// Bumped every time `pixel` changes — lets a consumer detect staleness.
    pub generation: u64,
}

impl GpuPickRequest {
    /// Update the requested pixel, bumping `generation` iff it changed.
    pub fn set_pixel(&mut self, pixel: UVec2) {
        if self.pixel != pixel {
            self.pixel = pixel;
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

/// Main-world resource — the most-recent bounded pick readback result.
///
/// Published by the render-world readback system once a `map_async` cycle
/// completes. `hit` is `None` when the read-back G-buffer pixel carried no
/// terrain hit (the primary ray missed).
#[derive(Resource, Debug, Clone, Copy, Default)]
pub struct GpuPickResult {
    /// The resolved hit, or `None` if the read-back pixel was a sky/miss.
    pub hit: Option<GpuPickHit>,
    /// The `GpuPickRequest::generation` this result was resolved against.
    pub generation: u64,
    /// The pixel this result was resolved for.
    pub pixel: UVec2,
}

/// A single bounded-pick hit decoded from one G-buffer pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuPickHit {
    /// Hit distance in voxels along the primary ray (decoded `f16`).
    pub distance: f32,
    /// Resolved voxel type id (`first_hit_data.z & 0x7FFF`).
    pub voxel_type_raw: u16,
}

// ---------------------------------------------------------------------------
// G-buffer element decode
// ---------------------------------------------------------------------------

/// Decode a 15-bit non-negative `f16` bit pattern to `f32`.
///
/// The first-hit shader stores distance as `pack2x16float(vec2(dist,0)) &
/// 0x7FFF` — a standard IEEE-754 half-float with the sign bit masked off
/// (`distanceRay` is always ≥ 0). This is the inverse of
/// `render_pipeline_common.wgsl`'s pack; mirrors the structure of
/// `gpu_types.rs::f16_bits` run backwards.
pub fn f16_bits_to_f32(bits: u16) -> f32 {
    let bits = bits & 0x7FFF; // sign always 0 here.
    let exp = (bits >> 10) & 0x1F;
    let mant = bits & 0x3FF;
    let value = if exp == 0 {
        // Subnormal (or zero): no implicit leading 1.
        (mant as f32) * 2.0_f32.powi(-24)
    } else if exp == 0x1F {
        // Inf (mantissa 0) or NaN — distance is never these; clamp to 0.
        return 0.0;
    } else {
        // Normal: (1 + mant/1024) * 2^(exp-15).
        (1.0 + (mant as f32) / 1024.0) * 2.0_f32.powi(exp as i32 - 15)
    };
    value
}

/// Decode one G-buffer `vec4<u32>` element into a [`GpuPickHit`].
///
/// Returns `None` when the element carries no terrain hit — the first-hit
/// shader encodes a miss as `distanceRay = -1`, which `compress_first_hit_data`
/// stores as `pack2x16float(vec2(-1,0)) & 0x7FFF`. A negative f16 has the
/// sign bit set; masking `& 0x7FFF` yields the *magnitude* (`f16(1.0)` =
/// `0x3C00`). A cleanly-zeroed G-buffer pixel (the `prepare_frame_gpu`
/// `clear_buffer`, or a pixel the first-hit pass left at its `distance_ray =
/// -1` initial value when it never ran) decodes `.w = 0`.
///
/// To distinguish a genuine hit from both encodings, the decode treats the
/// pixel as a hit iff `voxelTypeRaw != 0` (`VoxelTypeId::EMPTY` is `0`; a
/// real surface voxel is ≥ 1) AND the decoded distance is finite and > 0.
pub fn decode_pick_gbuffer(word: [u32; 4]) -> Option<GpuPickHit> {
    let voxel_type_raw = (word[2] & 0x7FFF) as u16;
    let dist_bits = (word[3] & 0x7FFF) as u16;
    let distance = f16_bits_to_f32(dist_bits);
    if voxel_type_raw == 0 || !(distance.is_finite() && distance > 0.0) {
        return None;
    }
    Some(GpuPickHit {
        distance,
        voxel_type_raw,
    })
}

/// Reconstruct the world-space hit point + hit voxel cell from a decoded
/// [`GpuPickHit`] and the cursor ray used to request the pick.
///
/// `camera_pos` is the camera world position (the renderer's primary-ray
/// origin — `camPosInt + camPosFrac`); `ray_dir` is the unit cursor-ray
/// direction. The renderer's `distanceRay` is measured from exactly this
/// origin along this direction, so `world_pos = camera_pos + ray_dir *
/// distance` reproduces the renderer's hit point (modulo f16 quantisation).
pub fn pick_world_pos(camera_pos: Vec3, ray_dir: Vec3, hit: &GpuPickHit) -> (Vec3, IVec3) {
    let world_pos = camera_pos + ray_dir * hit.distance;
    let voxel_pos = world_pos.floor().as_ivec3();
    (world_pos, voxel_pos)
}

// ---------------------------------------------------------------------------
// Render-world readback state machine
// ---------------------------------------------------------------------------

/// Readback cycle stage.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PickReadbackStage {
    /// No copy in flight — a new cycle may be armed.
    #[default]
    Idle,
    /// A 16-byte copy + `map_async` is in flight; waiting for the callback.
    Pending,
}

/// Render-world resource — the cross-frame bounded pick readback state.
#[derive(Resource)]
pub struct GpuPickReadback {
    /// Current cycle stage.
    pub stage: PickReadbackStage,
    /// 16-byte staging buffer (`COPY_DST | MAP_READ`).
    pub staging: Option<Buffer>,
    /// `AtomicBool` flipped by the `map_async` callback.
    pub done: Arc<AtomicBool>,
    /// The request generation the in-flight cycle was armed for.
    pub generation: u64,
    /// The pixel the in-flight cycle is reading.
    pub pixel: UVec2,
    /// Frames spent in `Pending`. Reset when the cycle completes; if it
    /// exceeds the budget the cycle is force-reset to `Idle`.
    pub stall_frames: u32,
}

impl Default for GpuPickReadback {
    fn default() -> Self {
        Self {
            stage: PickReadbackStage::Idle,
            staging: None,
            done: Arc::new(AtomicBool::new(false)),
            generation: 0,
            pixel: UVec2::ZERO,
            stall_frames: 0,
        }
    }
}

/// `ExtractSchedule` system — ticks the bounded pick readback state machine.
///
/// Runs every frame in the render world. Reads the main-world
/// [`GpuPickRequest`] and the render-world [`FrameGpu`]; on an idle stage
/// it copies the 16-byte G-buffer pixel `GpuPickRequest::pixel` into a
/// staging buffer and issues a `map_async`. On a completed `Pending` stage
/// it decodes the pixel and publishes the result into the main-world
/// [`GpuPickResult`].
///
/// **Why `ExtractSchedule`.** Like `populate_cpu_mirror_from_gpu_producer`,
/// this system needs `ResMut<MainWorld>` (Bevy's `Extract<>` is read-only),
/// so it runs in `ExtractSchedule`. The `FrameGpu` it reads is the *previous*
/// frame's — fully rendered — which is exactly the G-buffer state a pick
/// wants to read back.
///
/// **Budget.** One fixed 16-byte `copy_buffer_to_buffer` + one `map_async`
/// per cycle; a cycle spans 2-3 frames. Per-frame work on an idle frame is
/// a `device.poll` + a boolean check. No GiB-class transfer, no per-frame
/// world-buffer copy.
pub fn tick_pick_readback(
    mut main_world: ResMut<bevy::render::MainWorld>,
    mut readback: ResMut<GpuPickReadback>,
    frame_gpu: Option<Res<crate::render::prepare::FrameGpu>>,
    // `ExtractedCameraData` is a render-world resource (`NaadfRenderPlugin`
    // init's it, `extract_camera` populates it). It carries `viewport_size`
    // — needed to turn the requested pixel into a G-buffer flat index. On
    // the first frame before `extract_camera` runs it is the `Default`
    // (`valid = false`); the system bails until `valid`.
    extracted_camera: Option<Res<crate::render::extract::ExtractedCameraData>>,
    render_device: Res<RenderDevice>,
    render_queue: Res<RenderQueue>,
) {
    let device = render_device.as_ref();
    let queue = render_queue.as_ref();

    // Drain the device callback queue without blocking — drives `map_async`
    // resolutions on native; a no-op on WebGPU (the JS event loop drives it).
    if let Err(e) = device.poll(PollType::Poll) {
        bevy::log::error!(
            "streaming-v2 pick readback: device.poll(Poll) returned Err — {e:?}"
        );
    }

    let Some(frame_gpu) = frame_gpu else {
        return;
    };

    match readback.stage {
        PickReadbackStage::Idle => {
            // Read the requested pick pixel from the main world.
            let Some(request) = main_world.get_resource::<GpuPickRequest>().copied() else {
                return;
            };
            // The G-buffer is `pixel_count` `vec4<u32>` elements. Derive the
            // screen width the same way the first-hit shader indexes it:
            // `pixel_index = y * screen_width + x`. `FrameGpu` does not carry
            // the viewport dimensions, only `pixel_count`; the screen width
            // comes from the extracted camera.
            let Some(extracted_camera) = extracted_camera else {
                return;
            };
            if !extracted_camera.valid {
                return;
            }
            let viewport = extracted_camera.viewport_size.max(UVec2::ONE);
            let screen_width = viewport.x;
            let screen_height = viewport.y;
            // Clamp the requested pixel into the viewport.
            let px = request.pixel.x.min(screen_width.saturating_sub(1));
            let py = request.pixel.y.min(screen_height.saturating_sub(1));
            let pixel_index = (py as u64) * (screen_width as u64) + (px as u64);
            let byte_offset = pixel_index * PICK_READBACK_BYTES;
            // The G-buffer must actually cover this pixel — it is sized to
            // `pixel_count` from `prepare_frame_gpu`. If the viewport just
            // resized, `FrameGpu` may lag a frame; bail and retry.
            if pixel_index >= frame_gpu.pixel_count as u64 {
                return;
            }

            let staging = device.create_buffer(&BufferDescriptor {
                label: Some("streaming_pick_readback_staging"),
                size: PICK_READBACK_BYTES,
                usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut enc = device.create_command_encoder(&CommandEncoderDescriptor {
                label: Some("streaming_pick_readback_enc"),
            });
            enc.copy_buffer_to_buffer(
                &frame_gpu.first_hit_data,
                byte_offset,
                &staging,
                0,
                PICK_READBACK_BYTES,
            );
            queue.submit([enc.finish()]);

            readback.done.store(false, Ordering::Release);
            let done_for_cb = readback.done.clone();
            staging.slice(..).map_async(MapMode::Read, move |r| {
                if r.is_err() {
                    bevy::log::error!(
                        "streaming-v2 pick readback: map_async callback received Err"
                    );
                }
                done_for_cb.store(true, Ordering::Release);
            });

            readback.staging = Some(staging);
            readback.generation = request.generation;
            readback.pixel = UVec2::new(px, py);
            readback.stage = PickReadbackStage::Pending;
            readback.stall_frames = 0;
        }
        PickReadbackStage::Pending => {
            if !readback.done.load(Ordering::Acquire) {
                readback.stall_frames += 1;
                if readback.stall_frames >= PICK_READBACK_STALL_BUDGET_FRAMES {
                    bevy::log::error!(
                        "streaming-v2 pick readback: STALLED at Pending after {} \
                         frames — map_async callback never fired. Resetting to Idle.",
                        PICK_READBACK_STALL_BUDGET_FRAMES,
                    );
                    readback.staging = None;
                    readback.stage = PickReadbackStage::Idle;
                    readback.stall_frames = 0;
                }
                return;
            }
            // Mapped — read the 16 bytes, decode, publish.
            let word: [u32; 4] = {
                let Some(staging) = readback.staging.as_ref() else {
                    readback.stage = PickReadbackStage::Idle;
                    return;
                };
                let staging = staging.clone();
                let slice = staging.slice(..);
                let data = slice.get_mapped_range();
                let v: Vec<u32> = bytemuck::cast_slice(&data).to_vec();
                drop(data);
                staging.unmap();
                if v.len() < 4 {
                    bevy::log::warn!(
                        "streaming-v2 pick readback: staging read returned {} u32s \
                         (expected 4)",
                        v.len(),
                    );
                    readback.staging = None;
                    readback.stage = PickReadbackStage::Idle;
                    return;
                }
                [v[0], v[1], v[2], v[3]]
            };
            let hit = decode_pick_gbuffer(word);
            let generation = readback.generation;
            let pixel = readback.pixel;
            if let Some(mut result) = main_world.get_resource_mut::<GpuPickResult>() {
                result.hit = hit;
                result.generation = generation;
                result.pixel = pixel;
            }
            readback.staging = None;
            readback.stage = PickReadbackStage::Idle;
            readback.stall_frames = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `f16_bits_to_f32` inverts the `f16` bit pattern. Spot-check the
    /// canonical encodings the first-hit shader produces.
    #[test]
    fn f16_decode_known_values() {
        // 1.0 = 0x3C00.
        assert!((f16_bits_to_f32(0x3C00) - 1.0).abs() < 1e-6);
        // 2.0 = 0x4000.
        assert!((f16_bits_to_f32(0x4000) - 2.0).abs() < 1e-6);
        // 0.5 = 0x3800.
        assert!((f16_bits_to_f32(0x3800) - 0.5).abs() < 1e-6);
        // 0.0 = 0x0000.
        assert_eq!(f16_bits_to_f32(0x0000), 0.0);
        // 256.0 = 0x5C00 — the e2e-pose distance ballpark.
        assert!((f16_bits_to_f32(0x5C00) - 256.0).abs() < 1e-3);
        // 200.0 ≈ 0x5A40 (nearest f16) — within one ulp (0.125).
        assert!((f16_bits_to_f32(0x5A40) - 200.0).abs() < 0.2);
    }

    /// `f16_bits_to_f32` round-trips a value through `gpu_types::f16_bits`'
    /// inverse range — quantisation error must stay under one f16 ulp.
    #[test]
    fn f16_decode_quantisation_within_ulp() {
        // For a distance ~200 the binade is [128,256): ulp = 2^(7-10) = 0.125.
        // 0x5A40 is the f16 for 200.0; decoding then re-checking the value is
        // within the ulp confirms the pick error is sub-voxel.
        let d = f16_bits_to_f32(0x5A40);
        assert!(
            (d - 200.0).abs() <= 0.125,
            "f16 decode of ~200 voxels off by {} (> 0.125 ulp)",
            (d - 200.0).abs(),
        );
    }

    /// A G-buffer pixel with a real voxel type + a positive distance decodes
    /// as a hit.
    #[test]
    fn decode_gbuffer_real_hit() {
        // .z low 15 bits = voxelTypeRaw = 1; .w low 15 bits = f16(256) = 0x5C00.
        let word = [0u32, 0u32, 1u32, 0x5C00u32];
        let hit = decode_pick_gbuffer(word).expect("expected a hit");
        assert_eq!(hit.voxel_type_raw, 1);
        assert!((hit.distance - 256.0).abs() < 1e-3);
    }

    /// A cleanly-zeroed G-buffer pixel (sky / un-rendered) decodes as a miss.
    #[test]
    fn decode_gbuffer_zeroed_is_miss() {
        assert!(decode_pick_gbuffer([0, 0, 0, 0]).is_none());
    }

    /// The first-hit shader's miss encoding — `distanceRay = -1` →
    /// `pack2x16float(vec2(-1,0)) & 0x7FFF` = `f16(1.0)` magnitude = `0x3C00`,
    /// and `voxelTypeRaw` stays `0` on a miss. Must decode as a miss because
    /// `voxel_type_raw == 0`.
    #[test]
    fn decode_gbuffer_miss_encoding_is_miss() {
        let word = [0u32, 0u32, 0u32, 0x3C00u32];
        assert!(decode_pick_gbuffer(word).is_none());
    }

    /// The normal-tang plane code occupies the high 17 bits of every
    /// G-buffer channel — the decode must mask it off and not let a populated
    /// `.z >> 15` masquerade as a voxel type.
    #[test]
    fn decode_gbuffer_masks_normtang_bits() {
        // .z = voxelTypeRaw 5 | (normTang 0x1FFFF << 15); .w = f16(100)=0x5640
        // | (normTang << 15).
        let norm_tang = 0x1FFFFu32;
        let word = [
            norm_tang << 15,
            norm_tang << 15,
            5u32 | (norm_tang << 15),
            0x5640u32 | (norm_tang << 15),
        ];
        let hit = decode_pick_gbuffer(word).expect("expected a hit");
        assert_eq!(hit.voxel_type_raw, 5);
        assert!((hit.distance - 100.0).abs() < 0.2);
    }

    /// `pick_world_pos` reconstructs the renderer's hit point: `camera_pos +
    /// ray_dir * distance`, and floors to the voxel cell.
    #[test]
    fn pick_world_pos_reconstruction() {
        let cam = Vec3::new(2048.0, 264.0, 2048.0);
        let dir = Vec3::new(0.0, -1.0, 0.0); // straight down.
        let hit = GpuPickHit {
            distance: 200.0,
            voxel_type_raw: 1,
        };
        let (world_pos, voxel_pos) = pick_world_pos(cam, dir, &hit);
        assert!((world_pos.y - 64.0).abs() < 1e-3);
        assert_eq!(voxel_pos, IVec3::new(2048, 64, 2048));
    }

    /// `GpuPickRequest::set_pixel` bumps `generation` iff the pixel changed.
    #[test]
    fn pick_request_generation_bumps_on_change() {
        let mut req = GpuPickRequest::default();
        assert_eq!(req.generation, 0);
        req.set_pixel(UVec2::new(128, 128));
        assert_eq!(req.generation, 1);
        // Same pixel — no bump.
        req.set_pixel(UVec2::new(128, 128));
        assert_eq!(req.generation, 1);
        // Different pixel — bump.
        req.set_pixel(UVec2::new(129, 128));
        assert_eq!(req.generation, 2);
    }
}
