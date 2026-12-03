use super::*;
use gfx_core::ShaderModuleId;

/// Render pipelines and the color-only filter pass for one device and color format.
///
/// Every field is a device-registry handle, so a value can be copied into each window's
/// renderer instead of recompiling the pipeline set per window.
#[derive(Clone, Copy)]
pub(super) struct Pipelines {
    pub(super) filter_render_pass: RenderPassId,
    pub(super) opaque: BlendPipelines,
    pub(super) transparent: BlendPipelines,
    pub(super) path_rasterization: RenderPipelineId,
    pub(super) retained_clear: RenderPipelineId,
    pub(super) paths: RenderPipelineId,
    pub(super) backdrop_blur_downsample: RenderPipelineId,
    pub(super) backdrop_blur_upsample: RenderPipelineId,
}

#[derive(Clone, Copy)]
pub(super) struct BlendPipelines {
    pub(super) solid_quads: RenderPipelineId,
    pub(super) quads: RenderPipelineId,
    pub(super) shadows: RenderPipelineId,
    pub(super) mono_sprites: RenderPipelineId,
    #[cfg(target_os = "windows")]
    pub(super) subpixel_sprites: RenderPipelineId,
    pub(super) poly_sprites: RenderPipelineId,
    pub(super) poly_sprites_color: RenderPipelineId,
    pub(super) underlines: RenderPipelineId,
    pub(super) backdrop_blurs: RenderPipelineId,
}

pub(super) fn create_blend_pipelines<D>(
    device: &mut D,
    descriptor: &BlendPipelineDescriptor<'_>,
) -> Result<BlendPipelines>
where
    D: ResourceDevice + PipelineDevice,
{
    let solid_quads = device
        .create_render_pipeline(
            &RenderPipelineDescriptor {
                label: Some(format!("{} solid quad pipeline", descriptor.label)),
                vertex_shader: descriptor.solid_vertex,
                vertex_entry_point: "vs_solid_quad".to_string(),
                fragment_shader: descriptor.solid_fragment,
                fragment_entry_point: "fs_solid_quad".to_string(),
                vertex_buffers: Vec::new(),
                render_pass: descriptor.render_pass,
                pipeline_layout: Some(descriptor.quad_pipeline_layout),
                color_targets: vec![gfx_core::ColorTargetState::new(
                    descriptor.color_format,
                    BlendMode::PremultipliedAlpha,
                )],
                primitive_topology: PrimitiveTopology::TriangleStrip,
                raster: Default::default(),
                depth_state: None,
            },
            descriptor.size,
        )
        .context("creating nova solid quad render pipeline")?;
    let quads = device
        .create_render_pipeline(
            &RenderPipelineDescriptor {
                label: Some(format!("{} quad pipeline", descriptor.label)),
                vertex_shader: descriptor.quad_vertex,
                vertex_entry_point: "vs_quad".to_string(),
                fragment_shader: descriptor.quad_fragment,
                fragment_entry_point: "fs_quad".to_string(),
                vertex_buffers: Vec::new(),
                render_pass: descriptor.render_pass,
                pipeline_layout: Some(descriptor.quad_pipeline_layout),
                color_targets: vec![gfx_core::ColorTargetState::new(
                    descriptor.color_format,
                    BlendMode::PremultipliedAlpha,
                )],
                primitive_topology: PrimitiveTopology::TriangleStrip,
                raster: Default::default(),
                depth_state: None,
            },
            descriptor.size,
        )
        .context("creating nova quad render pipeline")?;
    let shadows = device
        .create_render_pipeline(
            &RenderPipelineDescriptor {
                label: Some(format!("{} shadow pipeline", descriptor.label)),
                vertex_shader: descriptor.shadow_vertex,
                vertex_entry_point: "vs_shadow".to_string(),
                fragment_shader: descriptor.shadow_fragment,
                fragment_entry_point: "fs_shadow".to_string(),
                vertex_buffers: Vec::new(),
                render_pass: descriptor.render_pass,
                pipeline_layout: Some(descriptor.shadow_pipeline_layout),
                color_targets: vec![gfx_core::ColorTargetState::new(
                    descriptor.color_format,
                    BlendMode::PremultipliedAlpha,
                )],
                primitive_topology: PrimitiveTopology::TriangleStrip,
                raster: Default::default(),
                depth_state: None,
            },
            descriptor.size,
        )
        .context("creating nova shadow render pipeline")?;
    let mono_sprites = device
        .create_render_pipeline(
            &RenderPipelineDescriptor {
                label: Some(format!("{} mono sprite pipeline", descriptor.label)),
                vertex_shader: descriptor.mono_vertex,
                vertex_entry_point: "vs_mono_sprite".to_string(),
                fragment_shader: descriptor.mono_fragment,
                fragment_entry_point: "fs_mono_sprite".to_string(),
                vertex_buffers: Vec::new(),
                render_pass: descriptor.render_pass,
                pipeline_layout: Some(descriptor.mono_pipeline_layout),
                color_targets: vec![gfx_core::ColorTargetState::new(
                    descriptor.color_format,
                    BlendMode::PremultipliedAlpha,
                )],
                primitive_topology: PrimitiveTopology::TriangleStrip,
                raster: Default::default(),
                depth_state: None,
            },
            descriptor.size,
        )
        .context("creating nova mono sprite render pipeline")?;
    #[cfg(target_os = "windows")]
    let subpixel_sprites =
        create_subpixel_pipeline(device, descriptor, BlendMode::PremultipliedAlpha)?;
    let poly_sprites = create_poly_pipeline(
        device,
        descriptor,
        descriptor.poly_fragment,
        "fs_poly_sprite",
    )?;
    let poly_sprites_color = create_poly_pipeline(
        device,
        descriptor,
        descriptor.poly_color_fragment,
        "fs_poly_sprite_color",
    )?;
    let underlines = device
        .create_render_pipeline(
            &RenderPipelineDescriptor {
                label: Some(format!("{} underline pipeline", descriptor.label)),
                vertex_shader: descriptor.underline_vertex,
                vertex_entry_point: "vs_underline".to_string(),
                fragment_shader: descriptor.underline_fragment,
                fragment_entry_point: "fs_underline".to_string(),
                vertex_buffers: Vec::new(),
                render_pass: descriptor.render_pass,
                pipeline_layout: Some(descriptor.underline_pipeline_layout),
                color_targets: vec![gfx_core::ColorTargetState::new(
                    descriptor.color_format,
                    BlendMode::PremultipliedAlpha,
                )],
                primitive_topology: PrimitiveTopology::TriangleStrip,
                raster: Default::default(),
                depth_state: None,
            },
            descriptor.size,
        )
        .context("creating nova underline render pipeline")?;
    let backdrop_blurs = device
        .create_render_pipeline(
            &RenderPipelineDescriptor {
                label: Some(format!("{} backdrop blur pipeline", descriptor.label)),
                vertex_shader: descriptor.backdrop_blur_vertex,
                vertex_entry_point: "vs_backdrop_blur".to_string(),
                fragment_shader: descriptor.backdrop_blur_fragment,
                fragment_entry_point: "fs_backdrop_blur".to_string(),
                vertex_buffers: Vec::new(),
                render_pass: descriptor.render_pass,
                pipeline_layout: Some(descriptor.backdrop_blur_pipeline_layout),
                color_targets: vec![gfx_core::ColorTargetState::new(
                    descriptor.color_format,
                    BlendMode::PremultipliedAlpha,
                )],
                primitive_topology: PrimitiveTopology::TriangleStrip,
                raster: Default::default(),
                depth_state: None,
            },
            descriptor.size,
        )
        .context("creating nova backdrop blur render pipeline")?;

    Ok(BlendPipelines {
        solid_quads,
        quads,
        shadows,
        mono_sprites,
        #[cfg(target_os = "windows")]
        subpixel_sprites,
        poly_sprites,
        poly_sprites_color,
        underlines,
        backdrop_blurs,
    })
}

#[cfg(target_os = "windows")]
pub(super) fn create_subpixel_pipeline<D: PipelineDevice>(
    device: &mut D,
    descriptor: &BlendPipelineDescriptor<'_>,
    blend: BlendMode,
) -> Result<RenderPipelineId> {
    // ClearType needs an opaque destination. The transparent variant applies
    // grayscale coverage with the same premultiplied blend as other primitives.
    let (variant, fragment, entry) = if blend == BlendMode::SubpixelDualSource {
        ("RGB", descriptor.subpixel_fragment, "fs_subpixel_sprite")
    } else {
        (
            "grayscale",
            descriptor.subpixel_grayscale_fragment,
            "fs_subpixel_sprite_grayscale",
        )
    };
    device
        .create_render_pipeline(
            &RenderPipelineDescriptor {
                label: Some(format!(
                    "{} {variant} subpixel sprite pipeline",
                    descriptor.label
                )),
                vertex_shader: descriptor.subpixel_vertex,
                vertex_entry_point: "vs_subpixel_sprite".into(),
                fragment_shader: fragment,
                fragment_entry_point: entry.into(),
                vertex_buffers: Vec::new(),
                render_pass: descriptor.render_pass,
                pipeline_layout: Some(descriptor.mono_pipeline_layout),
                color_targets: vec![gfx_core::ColorTargetState::new(
                    descriptor.color_format,
                    blend,
                )],
                primitive_topology: PrimitiveTopology::TriangleStrip,
                raster: Default::default(),
                depth_state: None,
            },
            descriptor.size,
        )
        .with_context(|| format!("creating nova {variant} subpixel sprite render pipeline"))
}

fn create_poly_pipeline<D: ResourceDevice + PipelineDevice>(
    device: &mut D,
    descriptor: &BlendPipelineDescriptor<'_>,
    fragment: ShaderModuleId,
    entry: &str,
) -> Result<RenderPipelineId> {
    device
        .create_render_pipeline(
            &RenderPipelineDescriptor {
                label: Some(format!("{} poly sprite pipeline", descriptor.label)),
                vertex_shader: descriptor.poly_vertex,
                vertex_entry_point: "vs_poly_sprite".to_string(),
                fragment_shader: fragment,
                fragment_entry_point: entry.to_string(),
                vertex_buffers: Vec::new(),
                render_pass: descriptor.render_pass,
                pipeline_layout: Some(descriptor.poly_pipeline_layout),
                color_targets: vec![gfx_core::ColorTargetState::new(
                    descriptor.color_format,
                    BlendMode::PremultipliedAlpha,
                )],
                primitive_topology: PrimitiveTopology::TriangleStrip,
                raster: Default::default(),
                depth_state: None,
            },
            descriptor.size,
        )
        .context("creating nova poly sprite render pipeline")
}
