use super::super::{
    SceneView, SceneViewId,
    resources::{PassKind, RendererResources, SampledTierCache},
};
use super::{
    ScreenEffects,
    compositor::{Compositor, Inputs},
    froxel::{FroxelGrid, FroxelInputs, FroxelProgram, FroxelVolume},
    scene::{EffectScene, SHADOW_MAP_SIZE},
};

use anyhow::Context as _;
use gfx_core::*;
use gpui::{
    ExtensionDevice, RendererExtension, RendererExtensionComputePass,
    RendererExtensionContext, RendererExtensionPass, RendererExtensionRenderer,
};
use std::{collections::HashMap, sync::Arc, time::Instant};
#[cfg(test)]
mod tests;

pub(in crate::scene_view) struct EffectsRenderer {
    last_frame: Option<Instant>,
    pass: RenderPassId,
    attributes_pass: RenderPassId,
    /// Single-sampled pass for the light-aligned shadow map.
    shadow_pass: RenderPassId,
    hdr: RendererResources,
    attributes: RendererResources,
    shadow_resources: RendererResources,
    sampled_tiers: SampledTierCache,
    compositor: Compositor,
    shader: Option<super::ScreenProgram>,
    froxel_program: Option<FroxelProgram>,
    scenes: HashMap<SceneViewId, EffectScene>,
    passes: Vec<RendererExtensionPass>,
    gpu_samples: Vec<gfx_core::GpuTimestampSample>,
    // Mixed work is drained by GPUI's GPU owner between shadow raster and
    // the screen composite, never dispatched early from render_scene.
    compute_passes: Vec<RendererExtensionComputePass>,
    epoch: Instant,
    textures: Option<super::textures::Textures>,
    completed: bool,
    msaa_sample_count: u32,
}
impl EffectsRenderer {
    pub(in crate::scene_view) fn new(
        device: &mut dyn ExtensionDevice,
        context: RendererExtensionContext,
        settings: ScreenEffects,
    ) -> gpui::Result<Self> {
        Self::new_with_sampled_limit(device, context, settings, u32::MAX)
    }

    fn new_with_sampled_limit(
        device: &mut dyn ExtensionDevice,
        context: RendererExtensionContext,
        settings: ScreenEffects,
        max_sampled_capacity: u32,
    ) -> gpui::Result<Self> {
        let caps = device.compute_capabilities();
        if !caps.indirect_draw || caps.max_workgroups.contains(&0) {
            anyhow::bail!("screen effects require ordered compute and indirect drawing");
        }
        let target_extent = scaled_extent(&context, settings)?;
        let mut cleanup = super::construction::Construction::default();
        let mut renderers = Vec::<RendererResources>::new();
        let mut compositor = None;
        let result = (|| {
            // One unified capability query, plus the shader-side ability to read
            // multisampled depth. Both decide the geometry sample count; the kernel of
            // 4x MSAA is that every attachment of the pass shares it.
            // The MSAA shader variants consume exactly four samples; any other
            // sample count requires a corresponding shader variant.
            let compositor_resources = Compositor::new(device, &context, settings.shader)?;
            // A multisampled depth load cannot be unprojected at the pixel
            // center. All native backends must provide an actual fixed sample
            // location; unknown patterns retain the correct single-sample path.
            let known_pattern = device.sample_zero_position(4).is_some();
            let msaa_sample_count = if device.multisample_capabilities().max_sample_count >= 4
                && compositor_resources.supports_multisampled_depth()
                && known_pattern
            {
                4
            } else {
                1
            };
            let froxel_program =
                if compositor_resources.supports_froxel(msaa_sample_count > 1)
                    && device.texture_volume_capabilities().sampled
                    && device.texture_volume_capabilities().storage
                    && device.compute_bind_group_capabilities().storage_textures
                    && device.compute_bind_group_capabilities().sampled_textures
                {
                    match FroxelProgram::new(device, &context, settings.shader) {
                        Ok(program) => Some(cleanup.record(program, |d, program| {
                            let _ = program.destroy(d);
                        })),
                        Err(error) => {
                            eprintln!("gpui_3d: native Froxel disabled: {error}");
                            None
                        },
                    }
                } else { None };
            compositor = Some(compositor_resources);
            // Independent blend masks preserve the opaque G-buffer while the
            // ordered transparent suffix composites into HDR only.
            let deferred = settings.transparency == crate::ScreenTransparency::AlphaBlend
                && matches!(context.backend_kind(), BackendKind::Dx11 | BackendKind::Dx12);
            let pass = cleanup.record(
                device.create_render_pass(&RenderPassDescriptor {
                    label: Some("gpui_3d scene attachments".into()),
                    color_attachments: vec![ColorAttachmentDescriptor {
                        format: Format::Rgba16Float,
                    }; if deferred { 3 } else { 1 }],
                    depth_attachment: Some(DepthAttachmentDescriptor {
                        format: Format::Depth32Float,

                        stencil_format: None,
                    }),
                    sample_count: msaa_sample_count,
                    resolve_target: None,
                })?,
                |d, id| {
                    let _ = d.destroy_render_pass(id);
                },
            );
            // Capture both material attributes in one native MRT pass.
            let attributes_pass = cleanup.record(
                device.create_render_pass(&RenderPassDescriptor {
                    label: Some("gpui_3d surface+albedo MRT".into()),
                    color_attachments: vec![
                        ColorAttachmentDescriptor { format: Format::Rgba16Float },
                        ColorAttachmentDescriptor { format: Format::Rgba16Float },
                    ],
                    depth_attachment: Some(DepthAttachmentDescriptor {
                        format: Format::Depth32Float,
                        stencil_format: None,
                    }),
                    sample_count: msaa_sample_count,
                    resolve_target: None,
                })?,
                |d, id| { let _ = d.destroy_render_pass(id); },
            );
            let shadow_pass = cleanup.record(
                device.create_render_pass(&RenderPassDescriptor {
                    label: Some("gpui_3d shadow attachments".into()),
                    // The shadow material shader populates depth only; native
                    // backends currently require a color target. This unused
                    // attachment is R8 instead of 8-byte RGBA16F.
                    color_attachments: vec![ColorAttachmentDescriptor {
                        format: Format::R8Unorm,
                    }],
                    depth_attachment: Some(DepthAttachmentDescriptor {
                        format: Format::Depth32Float,
                        stencil_format: None,
                    }),
                    sample_count: 1,
                    resolve_target: None,
                })?,
                |d, id| {
                    let _ = d.destroy_render_pass(id);
                },
            );
            let local = context.offscreen(pass, Format::Rgba16Float, target_extent);
            let capture = if deferred { PassKind::Deferred } else { PassKind::Hdr };
            for kind in [capture, PassKind::AttributesMrt, PassKind::Shadow] {
                let context = match kind {
                    PassKind::Shadow => local.offscreen(
                        shadow_pass,
                        Format::R8Unorm,
                        Extent2d::new(SHADOW_MAP_SIZE, SHADOW_MAP_SIZE)?,
                    ),
                    PassKind::AttributesMrt =>
                        local.offscreen(attributes_pass, Format::Rgba16Float, target_extent),
                    _ => local.clone(),
                };
                let resource =
                    RendererResources::new_pass_inner(device, &context, renderers.first(), kind, max_sampled_capacity)?;
                renderers.push(resource);
            }
            // The same batches and DrawParams are read by all three passes.
            // If any sampled variant fails, disable the entire family before
            // the first SceneResources is created. Child layouts are borrowed.
            while renderers.iter().any(|renderer| renderer.sampled_table_layout().is_none()) {
                let failed_capacity = renderers[0].sampled_table_capacity();
                // Retire children before the layout owner. This happens
                // during construction, before any submitted scene exists.
                for renderer in renderers.iter_mut().rev() {
                    renderer.disable_sampled(device)?;
                }
                let Some(capacity) = failed_capacity else { break; };
                let (hdr, children) = renderers.split_first_mut().expect("HDR pipeline");
                hdr.try_enable_sampled(device, &local, capacity - 1, None)?;
                if hdr.sampled_table_layout().is_none() { break; }
                let attributes_context = local.offscreen(attributes_pass, Format::Rgba16Float, target_extent);
                let shadow_context = local.offscreen(
                    shadow_pass, Format::R8Unorm,
                    Extent2d::new(SHADOW_MAP_SIZE, SHADOW_MAP_SIZE)?,
                );
                for (child, context) in children.iter_mut().zip([attributes_context, shadow_context]) {
                    child.try_enable_sampled(device, &context, capacity - 1, Some(hdr))?;
                }
            }
            let textures = super::textures::Textures::new(device)?;
            let [hdr, attributes, shadow_resources]: [RendererResources; 3] =
                std::mem::take(&mut renderers)
                    .try_into()
                    .unwrap_or_else(|_| unreachable!("three passes were constructed"));
            Ok(Self {
                last_frame: None,
                shader: settings.shader,
                pass,
                attributes_pass,
                shadow_pass,
                hdr,
                attributes,
                shadow_resources,
                sampled_tiers: SampledTierCache::default(),
                compositor: compositor
                    .take()
                    .unwrap_or_else(|| unreachable!("compositor was constructed")),
                froxel_program,
                scenes: HashMap::new(),
                passes: Vec::new(),
                gpu_samples: Vec::new(),
                compute_passes: Vec::new(),
                epoch: context.frame_time(),
                textures: Some(textures),
                completed: false,
                msaa_sample_count,
            })
        })();
        if result.is_err() {
            if let Some(mut compositor) = compositor {
                let _ = compositor.destroy(device);
            }
            for mut renderer in renderers.into_iter().rev() {
                let _ = renderer.destroy(device);
            }
        }
        cleanup.finish(device, result)
    }
    fn render_scene(
        &mut self,
        device: &mut dyn ExtensionDevice,
        view: &SceneView,
        context: &RendererExtensionContext,
        steps: &mut Vec<RenderCommand>,
    ) -> gpui::Result<()> {
        if crate::gpu_submission_trace::enabled() && device.gpu_work_timestamps_supported() {
            self.gpu_samples.clear();
            device.drain_gpu_work_timestamps(&mut self.gpu_samples)?;
            crate::gpu_submission_trace::report_gpu_samples(context.backend_kind(), &self.gpu_samples);
        }
        let settings = view
            .screen_effects
            .ok_or_else(|| anyhow::anyhow!("screen settings missing"))?;
        anyhow::ensure!(settings.shader.map(|s| s.id) == self.shader.map(|s| s.id), "screen program changed under renderer");
        anyhow::ensure!(!self.hdr.deferred() || settings.transparency == crate::ScreenTransparency::AlphaBlend,
            "transmission requires separate surface depth");
        self.retire_inactive_scenes(
            device,
            view.id,
            context.frame_time(),
            settings.texture_ids(),
        )?;
        let extent = scaled_extent(context, settings)?;
        if !self.scenes.contains_key(&view.id) {
            self.scenes.insert(
                view.id,
                EffectScene::new(
                    device,
                    context.backend_kind(),
                    extent,
                    self.msaa_sample_count,
                    self.hdr.deferred(),
                )?,
            );
        }
        let completed = std::mem::take(&mut self.completed);
        for state in self.scenes.values_mut() {
            // Keep logical IDs until their plans have been submitted. The backend
            // then retires native resources behind its queue fence, including compute.
            let submitted = std::mem::take(&mut state.submitted_retirements);
            for retired in state.retired.drain(..submitted) {
                retired.destroy(device)?;
            }
            if completed {
                state.scene.reclaim_arena_after_gpu_idle();
            }
        }
        let local = context.offscreen(self.pass, Format::Rgba16Float, extent);
        // The material render passes and formats are fixed; native viewport
        // and scissor state is supplied at recording time on every backend.
        // Resizing only reallocates attachments, never recompiles material PSOs.
        self.hdr.release_completed(device)?;
        self.attributes.release_completed(device)?;
        self.shadow_resources.release_completed(device)?;
        self.sampled_tiers.release_completed(device, |layout| self.scenes.values()
            .any(|state| state.scene.references_sampled_layout(layout)))?;
        // All material passes switch as one family. The cache retains old
        // PSOs/layouts for already queued captures and migrated scene tables.
        if let Some(current) = self.hdr.sampled_table_capacity()
            && self.sampled_tiers.begin_frame(context.frame_time())
        {
            let demand = self.scenes.values().map(|state| state.scene.sampled_capacity_demand()).max().unwrap_or(1);
            if let Some(target) = self.sampled_tiers.suggest(current, demand, context.frame_time())
                && let Some(target) = SampledTierCache::feasible_target(current, target,
                    |tier| self.scenes.values().all(|state| state.scene.sampled_can_migrate(tier)))
                && self.sampled_tiers.switch(device, &mut [&mut self.hdr, &mut self.attributes, &mut self.shadow_resources],
                    &[local.clone(), local.offscreen(self.attributes_pass, Format::Rgba16Float, extent),
                      local.offscreen(self.shadow_pass, Format::R8Unorm, Extent2d::new(SHADOW_MAP_SIZE, SHADOW_MAP_SIZE)?)],
                    target)?
            {
                for state in self.scenes.values_mut() {
                    state.targets_valid = false;
                    state.shadow_valid.fill(false);
                }
            }
        }
        let state = self.scenes.get_mut(&view.id)
            .ok_or_else(|| anyhow::anyhow!("effect scene missing"))?;
        state.last_seen = context.frame_time();
        state.resize(device, context.backend_kind(), extent)?;
        // Sun visibility is resolved once from the real material-aware shadow map below.
        state.capture_geometry(
            device,
            [&mut self.hdr, &mut self.attributes],
            view,
            &local,
            self.attributes_pass,
            &mut self.passes,
        )?;
        state.record_ssr_hiz(device, &local, settings, &mut self.passes);
        let [cloud, water, water_flow] = self
            .textures
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("effect textures missing"))?
            .views(device, view, settings)?;
        state
            .shadow_pass(
                device,
                &self.shadow_resources,
                view,
                &local,
                self.shadow_pass,
                &mut self.passes,
            )
            .context("material shadow pass")?;
        let light = state.scene.light_resources();
        state.write_frames(
            device,
            view,
            settings,
            &local,
            context,
            context
                .frame_time()
                .saturating_duration_since(self.epoch)
                .as_secs_f32(),
            light.2,
            state.ssr_hiz_levels(),
        )?;
        let tile_key = (view.camera, state.scene.light_revision());
        let tile_updated = light.2 != 0 && state.tile_key != Some(tile_key);
        if light.2 == 0 {
            state.tile_key = None;
        } else if tile_updated {
            // A failed dispatch may already have cleared the old tile lists.
            state.tile_key = None;
            state
                .tiles
                .update(device, state.frame, light)
                .context("screen light binning")?;
            state.tile_key = Some(tile_key);
        }
        // GPU-owner ordered sequence: native shadow/geometry producers have
        // already been queued as Graphics passes. Insert injection and
        // integration at the same interior boundary, immediately before the
        // final screen composite Graphics pass. Never dispatch from the UI
        // preparation phase (CSM textures are still unrendered there).
        let multisampled = self.msaa_sample_count > 1 && state.targets.msaa.is_some();
        let mut froxel_view = None;
        // Until cloud-material shadow injection uses the same cloud-volume
        // model as screen.wgsl, preserve the original cloud-occluded fog
        // shader whenever a cloud material is active.
        if settings.volumetric_fog && settings.fog_density > 0.0
            && !(settings.clouds && settings.cloud_texture.is_some())
            && !state.froxel_unavailable
            && self.compositor.supports_froxel(multisampled)
        {
            if let Some(program) = &self.froxel_program {
                if state.froxel.is_none() {
                    if let Some(grid) = FroxelGrid::plan(
                        extent, device.compute_capabilities(),
                        device.texture_volume_capabilities(),
                    ) {
                        match FroxelVolume::new(device, program, grid) {
                            Ok(volume) => state.froxel = Some(volume),
                            Err(error) => {
                                state.froxel_unavailable = true;
                                eprintln!("gpui_3d: Froxel allocation unavailable: {error}");
                            }
                        }
                    } else {
                        state.froxel_unavailable = true;
                    }
                }
                if let Some(volume) = state.froxel.as_mut() {
                    let inputs = FroxelInputs::new(
                        view, settings, (tile_key.1, light.2), state.shadow_revision,
                    );
                    let reusable = volume.is_reusable(inputs);
                    if !reusable {
                        let batch_id = crate::gpu_submission_trace::next_section_batch();
                        let profiled = device.gpu_work_timestamps_supported()
                            && crate::gpu_submission_trace::enabled();
                        let result = volume.queue(
                            device, program, state.frame, light,
                            (state.tiles.buffer, state.tiles.bytes),
                            std::array::from_fn(|cascade| state.shadow[cascade].view),
                            self.passes.len(), &mut self.compute_passes,
                            batch_id, profiled, inputs,
                        );
                        if let Err(error) = result {
                            volume.invalidate();
                            state.froxel_unavailable = true;
                            eprintln!("gpui_3d: Froxel compute disabled: {error}");
                        }
                    }
                    if reusable || !state.froxel_unavailable {
                        froxel_view = Some(volume.integrated.view);
                    }
                }
            }
        }
        let hiz_view = state.ssr_hiz.as_ref().map(|hiz| hiz.sampled_views()[0]);
        let key = (light.0, settings.texture_ids(), hiz_view, froxel_view);
        // The screen shader reads whatever depth the geometry passes wrote: the
        // multisampled copies when MSAA is on, matching its `_ms` shader variant.
        if state.groups.is_none() || state.group_key != Some(key) {
            let inputs = |frame, color| Inputs {
                targets: &state.targets,
                uniform: frame,
                lights: (light.0, light.1),
                tiles: (state.tiles.buffer, state.tiles.bytes),
                shadows: std::array::from_fn(|cascade| state.shadow[cascade].view),
                // When SSR is disabled or unsupported, bind the existing
                // near-cascade depth view; frame.work.z==0 guarantees no
                // depth-hierarchy sampling on the linear fallback path.
                ssr_hiz: state.ssr_hiz.as_ref().map_or(
                    [state.shadow[0].view; super::ssr_hiz::SSR_HIZ_LEVELS],
                    |hiz| hiz.sampled_views(),
                ),
                cloud,
                water,
                water_flow,
                color,
                froxel: froxel_view,
            };
            let a = self.compositor.bind(device, inputs(state.frame, None))?;
            let b = match self.compositor.bind(
                device,
                inputs(state.composite_frame, Some(state.targets.resolved.view)),
            ) {
                Ok(group) => group,
                Err(error) => {
                    let _ = device.destroy_bind_group(a);
                    return Err(error);
                }
            };
            if let Some(groups) = state.groups.replace([a, b]) {
                for group in groups {
                    device.destroy_bind_group(group)?;
                }
            }
            state.group_key = Some(key);
        }
        let groups = state
            .groups
            .ok_or_else(|| anyhow::anyhow!("screen bindings missing"))?;
        // Validate the actual GPU allocation dependencies before enqueueing
        // the final graphics consumer. No CPU fence or host-side pixel work:
        // the compiled graph only verifies producer order and alias hazards.
        // Native mixed Graphics/Compute submission remains an explicit future
        // capability; do not pre-dispatch Froxel compute against queued CSM.
        let _transitions = state.validate_gpu_work_graph(
            settings.reflections,
            view.voxel_shading.shadow_strength > 0.0,
            tile_updated,
            froxel_view.is_some(),
            light.0,
        )?;
        self.passes.push(RendererExtensionPass {
            target: state.targets.resolved.view,
            color_attachments: Arc::from([]),
            gpu_work_tag: None,
            run_plan: None,
            sampled_table: None,
            render_pass: self.compositor.post_pass,
            commands: vec![quad(
                self.compositor.post_pipeline(multisampled, froxel_view.is_some()), groups[0]
            )].into(),
            color_load_op: LoadOp::Clear(ClearColor::default()),
            depth_attachment: None,
            resolve_target: None,
        });
        steps.push(quad(
            self.compositor.pipeline(device, context, multisampled)?,
            groups[1],
        ));
        Ok(())
    }
}

impl EffectsRenderer {
    fn retire_inactive_scenes(
        &mut self,
        device: &mut dyn ExtensionDevice,
        current: SceneViewId,
        now: Instant,
        texture_ids: [Option<crate::TextureAssetId>; 3],
    ) -> gpui::Result<()> {
        if let Some(previous) = self.last_frame.replace(now)
            && previous != now
        {
            self.compositor.release_retired(device)?;
            let expired = self
                .scenes
                .iter()
                .filter(|(id, state)| **id != current && state.last_seen != previous)
                .map(|(id, _)| *id)
                .collect::<Vec<_>>();
            for id in expired {
                if let Some(scene) = self.scenes.remove(&id) {
                    scene.destroy(device)?;
                }
            }
            let used = self
                .scenes
                .values()
                .flat_map(|scene| {
                    scene
                        .group_key
                        .into_iter()
                        .flat_map(|(_, ids, _, _)| ids.into_iter().flatten())
                })
                .chain(texture_ids.into_iter().flatten())
                .collect::<std::collections::HashSet<_>>();
            if let Some(textures) = &mut self.textures {
                textures.retain(device, &used)?;
            }
        }
        Ok(())
    }
}
pub(super) fn pass(
    render_pass: RenderPassId,
    target: TextureViewId,
    depth: TextureViewId,
    resolve_target: Option<TextureViewId>,
    commands: impl Into<Arc<[RenderCommand]>>,
    clear: bool,
) -> RendererExtensionPass {
    RendererExtensionPass {
        target,
        color_attachments: Arc::from([]),
        gpu_work_tag: None,
        run_plan: None,
        sampled_table: None,
        render_pass,
        commands: commands.into(),
        color_load_op: LoadOp::Clear(ClearColor::default()),
        depth_attachment: Some(DepthAttachment {
            target: depth,
            depth_load_op: if clear {
                LoadOp::Clear(1.)
            } else {
                LoadOp::Load
            },
            stencil_load_op: None,
        }),
        resolve_target,
    }
}
fn quad(pipeline: RenderPipelineId, group: BindGroupId) -> RenderCommand {
    RenderCommand::Draw(DrawCommand {
        pipeline,
        bind_groups: bind_group_list([group]),
        vertex_count: 3,
        first_vertex: 0,
        instance_count: 1,
        first_instance: 0,
        scissor: None,
    })
}
fn scaled_extent(
    context: &RendererExtensionContext,
    settings: ScreenEffects,
) -> gpui::Result<Extent2d> {
    let bounds = context.bounds();
    let width = f64::from(bounds.size.width) as f32;
    let height = f64::from(bounds.size.height) as f32;
    let scale = settings.resolution_scale
        * (4_194_304. / (width * height * settings.resolution_scale.powi(2)))
            .sqrt()
            .min(1.);
    Ok(Extent2d::new(
        (width * scale).ceil().max(1.) as u32,
        (height * scale).ceil().max(1.) as u32,
    )?)
}
pub(super) fn same_animation(a: &SceneView, b: &SceneView) -> bool {
    // with_scene replaces an empty track list on every streamed publication.
    (a.animation.is_empty() && b.animation.is_empty())
        || (Arc::ptr_eq(&a.animation, &b.animation) && a.animation_time == b.animation_time)
}

pub(super) fn same_capture(a: &SceneView, b: &SceneView) -> bool {
    Arc::ptr_eq(&a.scene, &b.scene)
        && Arc::ptr_eq(&a.textures, &b.textures)
        && same_animation(a, b)
        && a.camera == b.camera
        && a.scene_transform == b.scene_transform
        && a.voxel_shading == b.voxel_shading
        && a.sampling == b.sampling
        && a.anisotropy_enabled == b.anisotropy_enabled
        && a.blend_edge_feather == b.blend_edge_feather
        && a.fog == b.fog
        && a.culling_bounds == b.culling_bounds
        && a.culling_disabled == b.culling_disabled
        && a.hidden_nodes == b.hidden_nodes
        && a.projection_region == b.projection_region
        && a.inset_max_pixels == b.inset_max_pixels
        && a.inset_fraction == b.inset_fraction
        && a.screen_effects.map(|s| s.transparency) == b.screen_effects.map(|s| s.transparency)
        && a.screen_effects.is_some_and(|s| s.has_water_animation())
            == b.screen_effects.is_some_and(|s| s.has_water_animation())
}

impl RendererExtensionRenderer for EffectsRenderer {
    fn render_passes_submitted(&mut self) {
        self.render_passes_submitted_with_submission(None);
    }

    fn render_passes_submitted_with_submission(&mut self, submission: Option<gfx_core::SubmissionId>) {
        self.sampled_tiers.submitted(submission);
        for state in self.scenes.values_mut() {
            state.submitted_retirements = state.retired.len();
            if state.queued_capture || state.queued_shadow.iter().any(|&queued| queued) {
                state.scene.draw_producer_submitted(submission);
                if let Some(submission) = submission {
                    state.scene.draw_submission_accepted(submission);
                }
            }
            if std::mem::take(&mut state.queued_capture) {
                state.targets_valid = true;
            }
            if let Some(volume) = state.froxel.as_mut() {
                volume.submitted();
            }
            if std::mem::take(&mut state.queued_ssr_hiz) {
                state.ssr_hiz_valid = true;
            }
            for (valid, queued) in state.shadow_valid.iter_mut()
                .zip(&mut state.queued_shadow)
            {
                if std::mem::take(queued) {
                    *valid = true;
                }
            }
        }
    }
    fn render_passes_abandoned(&mut self, may_have_submitted: bool) {
        self.sampled_tiers.abandon(may_have_submitted);
        self.passes.clear();
        self.compute_passes.clear();
        for state in self.scenes.values_mut() {
            // A partially accepted graphics/compute sequence is not a valid
            // capture. Do not publish its output, but keep possible readers.
            if may_have_submitted && (state.queued_capture || state.queued_shadow.iter().any(|&queued| queued)) {
                state.scene.draw_producer_submitted(None);
            }
            state.scene.abandon_sampled_capture(may_have_submitted);
            if std::mem::take(&mut state.queued_capture) { state.targets_valid = false; }
            if std::mem::take(&mut state.queued_ssr_hiz) { state.ssr_hiz_valid = false; }
            for (valid, queued) in state.shadow_valid.iter_mut().zip(&mut state.queued_shadow) {
                if std::mem::take(queued) { *valid = false; }
            }
            state.tile_key = None;
            if let Some(volume) = state.froxel.as_mut() { volume.invalidate(); }
        }
    }
    fn render(
        &mut self,
        input: &dyn RendererExtension,
        device: &mut dyn ExtensionDevice,
        context: RendererExtensionContext,
        steps: &mut Vec<RenderCommand>,
    ) -> gpui::Result<()> {
        let view = input
            .downcast_ref::<SceneView>()
            .ok_or_else(|| anyhow::anyhow!("invalid effects input"))?;
        let view = view.sample_camera(context.frame_time());
        let first_pass = self.passes.len();
        let result = self.render_scene(device, &view, &context, steps);
        if result.is_ok() && self.hdr.sampled_table_layout().is_some()
            && self.passes.get(first_pass..).is_some_and(|passes| passes.iter().any(|pass|
                [self.pass, self.attributes_pass, self.shadow_pass].contains(&pass.render_pass)
                    && !pass.commands.is_empty()))
        {
            self.sampled_tiers.queue_use();
        }
        if result.is_err() {
            self.sampled_tiers.abandon(false);
            self.passes.clear();
            self.compute_passes.clear();
            for state in self.scenes.values_mut() {
                state.tile_key = None;
                if let Some(volume) = state.froxel.as_mut() {
                    volume.invalidate();
                }
                state.queued_capture = false;
                state.queued_ssr_hiz = false;
                state.ssr_hiz_valid = false;
                state.queued_shadow.fill(false);
            }
        }
        result
    }
    fn drain_render_passes(&mut self, passes: &mut Vec<RendererExtensionPass>) {
        passes.append(&mut self.passes);
    }
    fn drain_compute_passes(&mut self, compute: &mut Vec<RendererExtensionComputePass>) {
        compute.append(&mut self.compute_passes);
    }
    fn gpu_submission_accepted(&mut self, submission: gfx_core::SubmissionId) {
        self.sampled_tiers.accepted(submission);
        for state in self.scenes.values_mut() {
            state.scene.draw_submission_accepted(submission);
        }
    }
    fn gpu_submission_completed(&mut self, submission: gfx_core::SubmissionId) {
        self.sampled_tiers.completed(submission);
        for state in self.scenes.values_mut() {
            state.scene.draw_submission_completed(submission);
        }
    }
    fn needs_gpu_completion(&self) -> bool {
        self.hdr.has_retired_pipelines() || self.attributes.has_retired_pipelines()
            || self.shadow_resources.has_retired_pipelines()
            || self.sampled_tiers.needs_completion() || self.scenes
            .values()
            .any(|scene| scene.scene.has_retired_arena_ranges())
    }
    fn gpu_work_completed(&mut self) {
        self.sampled_tiers.idle();
        self.hdr.gpu_work_completed();
        self.attributes.gpu_work_completed();
        self.shadow_resources.gpu_work_completed();
        self.completed = true;
    }
    fn trim_memory(
        &mut self,
        device: &mut dyn ExtensionDevice,
        level: MemoryTrimLevel,
    ) -> gpui::Result<()> {
        if level == MemoryTrimLevel::Aggressive {
            for (_, scene) in self.scenes.drain() {
                scene.destroy(device)?;
            }
        }
        Ok(())
    }
    fn destroy(&mut self, device: &mut dyn ExtensionDevice) -> gpui::Result<()> {
        for (_, scene) in self.scenes.drain() {
            scene.destroy(device)?;
        }
        self.sampled_tiers.destroy(device)?;
        self.shadow_resources.destroy(device)?;
        self.attributes.destroy(device)?;
        self.hdr.destroy(device)?;
        if let Some(textures) = self.textures.take() {
            textures.destroy(device)?;
        }
        self.compositor.destroy(device)?;
        if let Some(program) = self.froxel_program.take() {
            program.destroy(device)?;
        }
        device.destroy_render_pass(self.attributes_pass)?;
        device.destroy_render_pass(self.shadow_pass)?;
        device.destroy_render_pass(self.pass)?;
        Ok(())
    }
}
