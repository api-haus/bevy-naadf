//! Render-graph nodes — the Phase-A first-hit + final-blit nodes + the
//! Phase-A-2/B TAA nodes (`03-design.md` §5.1, `06-design-a2.md` §8,
//! `09-design-b.md` §4.2 / §5.8).
//!
//! This file holds the four nodes that are *shared structure* across phases:
//! [`NaadfFirstHitNode`] (the Phase-B 4-plane-bounce first-hit compute
//! pass), [`NaadfTaaReprojectNode`] (the `base/` `ReprojectOld` compute
//! pass), [`NaadfCalcNewTaaSampleNode`] (the `base/` `CalcNewTaaSample`
//! compute pass), and [`NaadfFinalBlitNode`] (the `base/renderFinal`
//! fullscreen fragment pass). The other ~9 Phase-B GI nodes live in
//! `graph_b.rs`.
//!
//! **Bevy 0.18 form** — render-graph nodes are `Node`-trait implementations
//! on unit structs, registered with `render_app.add_render_graph_node::<X>`
//! and ordered with `add_render_graph_edges`. The final-blit node is a
//! `ViewNode` (per-view target format / `ViewTarget` access); the other
//! three are plain `Node`s. Each node wraps its work in a `time_span` so the
//! HUD can show per-pass GPU timings.

use bevy::ecs::query::QueryItem;
use bevy::prelude::*;
use bevy::render::diagnostic::RecordDiagnostics;
use bevy::render::render_graph::{Node, NodeRunError, RenderGraphContext, RenderLabel, ViewNode};
use bevy::render::render_resource::{
    ComputePassDescriptor, Operations, PipelineCache, RenderPassColorAttachment,
    RenderPassDescriptor,
};
use bevy::render::renderer::RenderContext;
use bevy::render::view::ViewTarget;

use crate::render::extract::ExtractedTaaConfig;
use crate::render::pipelines::{NaadfPipelines, FIRST_HIT_WORKGROUP_SIZE};
use crate::render::prepare::{FrameGpu, WorldGpu};
use crate::render::taa::TaaGpu;

/// Timing-span name for the first-hit pass — surfaces in the HUD as
/// `render/naadf_first_hit/elapsed_gpu`.
pub const FIRST_HIT_SPAN: &str = "naadf_first_hit";
/// Timing-span name for the TAA reproject pass — surfaces in the HUD as
/// `render/naadf_taa_reproject/elapsed_gpu`.
pub const TAA_REPROJECT_SPAN: &str = "naadf_taa_reproject";
/// Timing-span name for the `base/` `CalcNewTaaSample` pass (`09-design-b.md`
/// §4.10) — surfaces in the HUD as `render/naadf_calc_new_taa_sample/elapsed_gpu`.
pub const CALC_NEW_TAA_SAMPLE_SPAN: &str = "naadf_calc_new_taa_sample";
/// Timing-span name for the final-blit pass — surfaces in the HUD as
/// `render/naadf_final_blit/elapsed_gpu`.
pub const FINAL_BLIT_SPAN: &str = "naadf_final_blit";

// ─── Render-graph labels ──────────────────────────────────────────────────────

#[derive(Debug, Hash, PartialEq, Eq, Clone, RenderLabel)]
pub struct NaadfFirstHitLabel;

#[derive(Debug, Hash, PartialEq, Eq, Clone, RenderLabel)]
pub struct NaadfTaaReprojectLabel;

#[derive(Debug, Hash, PartialEq, Eq, Clone, RenderLabel)]
pub struct NaadfCalcNewTaaSampleLabel;

#[derive(Debug, Hash, PartialEq, Eq, Clone, RenderLabel)]
pub struct NaadfFinalBlitLabel;

// ─── First-hit ────────────────────────────────────────────────────────────────

/// The NAADF 4-plane-bounce first-hit compute pass (`09-design-b.md` §6 —
/// the Phase-B `base/renderFirstHit.fx` port).
///
/// Faithful port of the C# `WorldRenderBase` first-hit dispatch: one compute
/// pass running `naadf_first_hit.wgsl`'s `calc_first_hit` over
/// `ceil(pixel_count / 64)` workgroups, binding `@group(0)` (world) +
/// `@group(1)` (frame — now including `first_hit_absorption` + `final_color`) +
/// `@group(2)` (the read-only precomputed atmosphere). Writes `first_hit_data`
/// + `first_hit_absorption` + `final_color`.
///
/// Skips silently until the world + frame GPU resources exist and the compute
/// pipeline has finished compiling.
#[derive(Default)]
pub struct NaadfFirstHitNode;

impl Node for NaadfFirstHitNode {
    fn run<'w>(
        &self,
        _graph: &mut RenderGraphContext,
        render_context: &mut RenderContext<'w>,
        world: &'w World,
    ) -> Result<(), NodeRunError> {
        let pipeline_cache = world.resource::<PipelineCache>();
        let pipelines = world.resource::<NaadfPipelines>();
        let Some(world_gpu) = world.get_resource::<WorldGpu>() else { return Ok(()); };
        let Some(frame_gpu) = world.get_resource::<FrameGpu>() else { return Ok(()); };
        let Some(pipeline) =
            pipeline_cache.get_compute_pipeline(pipelines.first_hit_pipeline)
        else {
            return Ok(());
        };

        let workgroups =
            frame_gpu.pixel_count.div_ceil(FIRST_HIT_WORKGROUP_SIZE).max(1);

        let diagnostics = render_context.diagnostic_recorder();
        let encoder = render_context.command_encoder();
        let time_span = diagnostics.time_span(encoder, FIRST_HIT_SPAN);
        {
            let mut pass = encoder.begin_compute_pass(&ComputePassDescriptor {
                label: Some("naadf_first_hit_pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &world_gpu.bind_group, &[]);
            pass.set_bind_group(1, &frame_gpu.bind_group, &[]);
            // `@group(2)` — the read-only precomputed atmosphere (Phase B Batch 2,
            // replaces the A-2 `taa_samples` ring group — `09-design-b.md` §6.3).
            pass.set_bind_group(2, &frame_gpu.first_hit_atmosphere_bind_group, &[]);
            pass.dispatch_workgroups(workgroups, 1, 1);
        }
        time_span.end(render_context.command_encoder());
        Ok(())
    }
}

// ─── TAA reproject ────────────────────────────────────────────────────────────

/// The NAADF `base/` TAA `ReprojectOld` compute pass (`06-design-a2.md` §8.1,
/// `09-design-b.md` §5.8.1).
///
/// Faithful port of the C# `WorldRenderBase` `ReprojectOld` dispatch: one
/// compute pass running `taa.wgsl`'s `reproject_old_samples` over
/// `ceil(pixel_count / 64)` workgroups, binding the single
/// `taa_reproject_bind_group`. Reads `first_hit_data` + `taa_samples` +
/// `camera_history` + `taa_params`; writes `taa_dist_min_max` and OVERWRITES
/// `taa_sample_accum` with the reprojected-history sum.
///
/// Gated on `ExtractedTaaConfig.enabled` (mirrors `AppArgs.taa`).
#[derive(Default)]
pub struct NaadfTaaReprojectNode;

impl Node for NaadfTaaReprojectNode {
    fn run<'w>(
        &self,
        _graph: &mut RenderGraphContext,
        render_context: &mut RenderContext<'w>,
        world: &'w World,
    ) -> Result<(), NodeRunError> {
        let taa_config = world.resource::<ExtractedTaaConfig>();
        if !taa_config.enabled {
            return Ok(());
        }
        let Some(taa_gpu) = world.get_resource::<TaaGpu>() else { return Ok(()); };
        let Some(frame_gpu) = world.get_resource::<FrameGpu>() else { return Ok(()); };
        let _ = taa_gpu; // the bind group (in `FrameGpu`) carries the TAA buffers.
        let pipeline_cache = world.resource::<PipelineCache>();
        let pipelines = world.resource::<NaadfPipelines>();
        let Some(pipeline) =
            pipeline_cache.get_compute_pipeline(pipelines.taa_reproject_pipeline)
        else {
            return Ok(());
        };

        let workgroups =
            frame_gpu.pixel_count.div_ceil(FIRST_HIT_WORKGROUP_SIZE).max(1);

        let diagnostics = render_context.diagnostic_recorder();
        let encoder = render_context.command_encoder();
        let time_span = diagnostics.time_span(encoder, TAA_REPROJECT_SPAN);
        {
            let mut pass = encoder.begin_compute_pass(&ComputePassDescriptor {
                label: Some("naadf_taa_reproject_pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &frame_gpu.taa_reproject_bind_group, &[]);
            pass.dispatch_workgroups(workgroups, 1, 1);
        }
        time_span.end(render_context.command_encoder());
        Ok(())
    }
}

// ─── CalcNewTaaSample ─────────────────────────────────────────────────────────

/// The NAADF `base/` TAA `CalcNewTaaSample` compute pass (`09-design-b.md`
/// §4.10 / §5.8.2).
///
/// Faithful port: one compute pass running `taa.wgsl`'s `calc_new_taa_sample`
/// over `ceil(pixel_count / 64)` workgroups. Reconstructs the first-hit virtual
/// path, reads the denoised GI result from `final_color`, compresses it into
/// one slot of the `taa_samples` ring, and folds the light into
/// `taa_sample_accum`. This is the SOLE `taa_samples` writer in the `base/`
/// pipeline.
///
/// Gated on `ExtractedTaaConfig.enabled`.
#[derive(Default)]
pub struct NaadfCalcNewTaaSampleNode;

impl Node for NaadfCalcNewTaaSampleNode {
    fn run<'w>(
        &self,
        _graph: &mut RenderGraphContext,
        render_context: &mut RenderContext<'w>,
        world: &'w World,
    ) -> Result<(), NodeRunError> {
        let taa_config = world.resource::<ExtractedTaaConfig>();
        if !taa_config.enabled {
            return Ok(());
        }
        let Some(taa_gpu) = world.get_resource::<TaaGpu>() else { return Ok(()); };
        let Some(frame_gpu) = world.get_resource::<FrameGpu>() else { return Ok(()); };
        let _ = taa_gpu;
        let pipeline_cache = world.resource::<PipelineCache>();
        let pipelines = world.resource::<NaadfPipelines>();
        let Some(pipeline) =
            pipeline_cache.get_compute_pipeline(pipelines.calc_new_taa_sample_pipeline)
        else {
            return Ok(());
        };

        let workgroups =
            frame_gpu.pixel_count.div_ceil(FIRST_HIT_WORKGROUP_SIZE).max(1);

        let diagnostics = render_context.diagnostic_recorder();
        let encoder = render_context.command_encoder();
        let time_span = diagnostics.time_span(encoder, CALC_NEW_TAA_SAMPLE_SPAN);
        {
            let mut pass = encoder.begin_compute_pass(&ComputePassDescriptor {
                label: Some("naadf_calc_new_taa_sample_pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &frame_gpu.calc_new_taa_sample_bind_group, &[]);
            pass.dispatch_workgroups(workgroups, 1, 1);
        }
        time_span.end(render_context.command_encoder());
        Ok(())
    }
}

// ─── Final blit (view-aware) ──────────────────────────────────────────────────

/// The `base/renderFinal` fullscreen fragment pass.
///
/// Bevy 0.18 form: implemented as a `ViewNode` because it needs the active
/// view's `ViewTarget` (for the color attachment).
#[derive(Default)]
pub struct NaadfFinalBlitNode;

impl ViewNode for NaadfFinalBlitNode {
    type ViewQuery = &'static ViewTarget;

    fn run<'w>(
        &self,
        _graph: &mut RenderGraphContext,
        render_context: &mut RenderContext<'w>,
        view_target: QueryItem<'w, Self::ViewQuery>,
        world: &'w World,
    ) -> Result<(), NodeRunError> {
        let Some(frame_gpu) = world.get_resource::<FrameGpu>() else { return Ok(()); };
        let pipeline_cache = world.resource::<PipelineCache>();
        let pipelines = world.resource::<NaadfPipelines>();
        let Some(pipeline_id) =
            pipelines.blit_pipelines.get(&view_target.main_texture_format()).copied()
        else {
            return Ok(());
        };
        let Some(pipeline) = pipeline_cache.get_render_pipeline(pipeline_id) else {
            return Ok(());
        };

        let main_view = view_target.main_texture_view();

        let diagnostics = render_context.diagnostic_recorder();
        let encoder = render_context.command_encoder();
        let time_span = diagnostics.time_span(encoder, FINAL_BLIT_SPAN);
        {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("naadf_final_blit_pass"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: main_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations::default(),
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &frame_gpu.blit_bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        time_span.end(render_context.command_encoder());
        Ok(())
    }
}
