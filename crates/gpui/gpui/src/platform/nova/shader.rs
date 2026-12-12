use super::*;

#[cfg(test)]
#[allow(dead_code)]
pub(super) const NOVA_MONO_SPRITE_SHADER_SOURCE: &str = concat!(
    include_str!("shaders/core.wgsl"),
    include_str!("shaders/animation.wgsl"),
    include_str!("shaders/text.wgsl"),
    include_str!("shaders/sprite_common.wgsl"),
    include_str!("shaders/mono_sprite.wgsl"),
);

#[cfg(test)]
#[allow(dead_code)]
pub(super) const NOVA_POLY_SPRITE_SHADER_SOURCE: &str = concat!(
    include_str!("shaders/core.wgsl"),
    include_str!("shaders/animation.wgsl"),
    include_str!("shaders/shape.wgsl"),
    include_str!("shaders/poly_sprite.wgsl"),
);

#[cfg(test)]
#[allow(dead_code)]
pub(super) const NOVA_SURFACE_SHADER_SOURCE: &str = concat!(
    include_str!("shaders/core.wgsl"),
    include_str!("shaders/surface.wgsl"),
);

#[derive(Clone)]
pub(super) struct ShaderBinaries {
    pub(super) solid_vertex: gfx_core::ShaderBinary,
    pub(super) solid_fragment: gfx_core::ShaderBinary,
    pub(super) quad_vertex: gfx_core::ShaderBinary,
    pub(super) quad_fragment: gfx_core::ShaderBinary,
    pub(super) shadow_vertex: gfx_core::ShaderBinary,
    pub(super) shadow_fragment: gfx_core::ShaderBinary,
    pub(super) path_rasterization_vertex: gfx_core::ShaderBinary,
    pub(super) path_rasterization_fragment: gfx_core::ShaderBinary,
    pub(super) path_vertex: gfx_core::ShaderBinary,
    pub(super) path_fragment: gfx_core::ShaderBinary,
    pub(super) mono_vertex: gfx_core::ShaderBinary,
    pub(super) mono_fragment: gfx_core::ShaderBinary,
    #[cfg(target_os = "windows")]
    pub(super) subpixel_vertex: gfx_core::ShaderBinary,
    #[cfg(target_os = "windows")]
    pub(super) subpixel_fragment: gfx_core::ShaderBinary,
    #[cfg(target_os = "windows")]
    pub(super) subpixel_grayscale_fragment: gfx_core::ShaderBinary,
    pub(super) poly_vertex: gfx_core::ShaderBinary,
    pub(super) poly_fragment: gfx_core::ShaderBinary,
    pub(super) poly_color_fragment: gfx_core::ShaderBinary,
    pub(super) underline_vertex: gfx_core::ShaderBinary,
    pub(super) underline_fragment: gfx_core::ShaderBinary,
    pub(super) backdrop_blur_pass_vertex: gfx_core::ShaderBinary,
    pub(super) backdrop_blur_downsample_fragment: gfx_core::ShaderBinary,
    pub(super) backdrop_blur_upsample_fragment: gfx_core::ShaderBinary,
    pub(super) backdrop_blur_vertex: gfx_core::ShaderBinary,
    pub(super) backdrop_blur_fragment: gfx_core::ShaderBinary,
}

type ShaderCacheEntry = std::result::Result<ShaderBinaries, Arc<str>>;

fn cached_shader_binaries(
    cache: &'static std::sync::OnceLock<ShaderCacheEntry>,
    resolve: fn(&str) -> Option<gfx_core::EmbeddedShader>,
) -> Result<ShaderBinaries> {
    match cache.get_or_init(|| {
        generated_nova_shader_binaries(resolve).map_err(|error| format!("{error:#}").into())
    }) {
        Ok(binaries) => Ok(binaries.clone()),
        Err(error) => Err(anyhow::anyhow!(error.to_string())),
    }
}

/// Resolves one build-generated artifact into the backend binary uploaded to the device.
fn generated_shader_binary(
    resolve: fn(&str) -> Option<gfx_core::EmbeddedShader>,
    stage: ShaderStage,
    entry_point: &str,
) -> Result<gfx_core::ShaderBinary> {
    let generated = resolve(entry_point).ok_or_else(|| {
        anyhow::anyhow!("missing build-generated Nova shader artifact {entry_point}")
    })?;
    generated
        .to_binary(stage, entry_point)
        .with_context(|| format!("decoding build-generated Nova shader {entry_point}"))
}

/// Builds the fixed Nova shader table without carrying WGSL source through production startup.
fn generated_nova_shader_binaries(
    resolve: fn(&str) -> Option<gfx_core::EmbeddedShader>,
) -> Result<ShaderBinaries> {
    Ok(ShaderBinaries {
        solid_vertex: generated_shader_binary(resolve, ShaderStage::Vertex, "vs_solid_quad")?,
        solid_fragment: generated_shader_binary(resolve, ShaderStage::Fragment, "fs_solid_quad")?,
        quad_vertex: generated_shader_binary(resolve, ShaderStage::Vertex, "vs_quad")?,
        quad_fragment: generated_shader_binary(resolve, ShaderStage::Fragment, "fs_quad")?,
        shadow_vertex: generated_shader_binary(resolve, ShaderStage::Vertex, "vs_shadow")?,
        shadow_fragment: generated_shader_binary(resolve, ShaderStage::Fragment, "fs_shadow")?,
        path_rasterization_vertex: generated_shader_binary(
            resolve,
            ShaderStage::Vertex,
            "vs_path_rasterization",
        )?,
        path_rasterization_fragment: generated_shader_binary(
            resolve,
            ShaderStage::Fragment,
            "fs_path_rasterization",
        )?,
        path_vertex: generated_shader_binary(resolve, ShaderStage::Vertex, "vs_path")?,
        path_fragment: generated_shader_binary(resolve, ShaderStage::Fragment, "fs_path")?,
        mono_vertex: generated_shader_binary(resolve, ShaderStage::Vertex, "vs_mono_sprite")?,
        mono_fragment: generated_shader_binary(resolve, ShaderStage::Fragment, "fs_mono_sprite")?,
        #[cfg(target_os = "windows")]
        subpixel_vertex: generated_shader_binary(
            resolve,
            ShaderStage::Vertex,
            "vs_subpixel_sprite",
        )?,
        #[cfg(target_os = "windows")]
        subpixel_fragment: generated_shader_binary(
            resolve,
            ShaderStage::Fragment,
            "fs_subpixel_sprite",
        )?,
        #[cfg(target_os = "windows")]
        subpixel_grayscale_fragment: generated_shader_binary(
            resolve,
            ShaderStage::Fragment,
            "fs_subpixel_sprite_grayscale",
        )?,
        poly_vertex: generated_shader_binary(resolve, ShaderStage::Vertex, "vs_poly_sprite")?,
        poly_fragment: generated_shader_binary(resolve, ShaderStage::Fragment, "fs_poly_sprite")?,
        poly_color_fragment: generated_shader_binary(
            resolve,
            ShaderStage::Fragment,
            "fs_poly_sprite_color",
        )?,
        underline_vertex: generated_shader_binary(resolve, ShaderStage::Vertex, "vs_underline")?,
        underline_fragment: generated_shader_binary(
            resolve,
            ShaderStage::Fragment,
            "fs_underline",
        )?,
        backdrop_blur_pass_vertex: generated_shader_binary(
            resolve,
            ShaderStage::Vertex,
            "vs_backdrop_blur_pass",
        )?,
        backdrop_blur_downsample_fragment: generated_shader_binary(
            resolve,
            ShaderStage::Fragment,
            "fs_backdrop_blur_downsample",
        )?,
        backdrop_blur_upsample_fragment: generated_shader_binary(
            resolve,
            ShaderStage::Fragment,
            "fs_backdrop_blur_upsample",
        )?,
        backdrop_blur_vertex: generated_shader_binary(
            resolve,
            ShaderStage::Vertex,
            "vs_backdrop_blur",
        )?,
        backdrop_blur_fragment: generated_shader_binary(
            resolve,
            ShaderStage::Fragment,
            "fs_backdrop_blur",
        )?,
    })
}

#[cfg(all(
    feature = "nova-gfx-opengl",
    any(target_os = "windows", target_os = "linux", target_os = "android")
))]
pub(super) fn cached_opengl_shader_binaries() -> Result<ShaderBinaries> {
    static CACHE: std::sync::OnceLock<ShaderCacheEntry> = std::sync::OnceLock::new();
    static REPORTED: std::sync::Once = std::sync::Once::new();

    #[cfg(target_os = "android")]
    use super::shader_artifacts::{nova_opengl_es_shader as artifact, NOVA_OPENGL_ES_SHADER_ARTIFACT_KIND as KIND};
    #[cfg(not(target_os = "android"))]
    use super::shader_artifacts::{nova_opengl_shader as artifact, NOVA_OPENGL_SHADER_ARTIFACT_KIND as KIND};
    let binaries = cached_shader_binaries(&CACHE, artifact)?;
    REPORTED.call_once(|| {
        log::info!("nova OpenGL shader artifacts: {KIND}");
    });
    Ok(binaries)
}
#[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
pub(super) fn cached_dx11_shader_binaries() -> Result<ShaderBinaries> {
    static CACHE: std::sync::OnceLock<ShaderCacheEntry> = std::sync::OnceLock::new();
    static REPORTED: std::sync::Once = std::sync::Once::new();

    let binaries = cached_shader_binaries(&CACHE, nova_dx11_shader)?;
    REPORTED.call_once(|| {
        log::info!("nova DX11 shader artifacts: {NOVA_DX11_SHADER_ARTIFACT_KIND}");
    });
    Ok(binaries)
}
#[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
pub(super) fn cached_dx12_shader_binaries() -> Result<ShaderBinaries> {
    static CACHE: std::sync::OnceLock<ShaderCacheEntry> = std::sync::OnceLock::new();
    static REPORTED: std::sync::Once = std::sync::Once::new();

    let binaries = cached_shader_binaries(&CACHE, nova_dx12_shader)?;
    REPORTED.call_once(|| {
        log::info!("nova DX12 shader artifacts: {NOVA_DX12_SHADER_ARTIFACT_KIND}");
    });
    Ok(binaries)
}

#[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
pub(super) fn cached_metal_shader_binaries() -> Result<ShaderBinaries> {
    static CACHE: std::sync::OnceLock<ShaderCacheEntry> = std::sync::OnceLock::new();
    static REPORTED: std::sync::Once = std::sync::Once::new();

    let binaries = cached_shader_binaries(&CACHE, nova_metal_shader)?;
    REPORTED.call_once(|| {
        log::info!("nova Metal shader artifacts: {NOVA_METAL_SHADER_ARTIFACT_KIND}");
    });
    Ok(binaries)
}

#[cfg(all(
    feature = "nova-gfx-vulkan",
    any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
))]
pub(super) fn cached_vulkan_shader_binaries() -> Result<ShaderBinaries> {
    static CACHE: std::sync::OnceLock<ShaderCacheEntry> = std::sync::OnceLock::new();
    static REPORTED: std::sync::Once = std::sync::Once::new();

    let binaries = cached_shader_binaries(&CACHE, nova_vulkan_shader)?;
    REPORTED.call_once(|| {
        log::info!("nova Vulkan shader artifacts: {NOVA_VULKAN_SHADER_ARTIFACT_KIND}");
    });
    Ok(binaries)
}
pub(super) struct BlendPipelineDescriptor<'a> {
    pub(super) label: &'a str,
    pub(super) size: Extent2d,
    pub(super) color_format: Format,
    pub(super) render_pass: RenderPassId,
    pub(super) quad_pipeline_layout: PipelineLayoutId,
    pub(super) shadow_pipeline_layout: PipelineLayoutId,
    pub(super) mono_pipeline_layout: PipelineLayoutId,
    pub(super) poly_pipeline_layout: PipelineLayoutId,
    pub(super) underline_pipeline_layout: PipelineLayoutId,
    pub(super) backdrop_blur_pipeline_layout: PipelineLayoutId,
    pub(super) solid_vertex: gfx_core::ShaderModuleId,
    pub(super) solid_fragment: gfx_core::ShaderModuleId,
    pub(super) quad_vertex: gfx_core::ShaderModuleId,
    pub(super) quad_fragment: gfx_core::ShaderModuleId,
    pub(super) shadow_vertex: gfx_core::ShaderModuleId,
    pub(super) shadow_fragment: gfx_core::ShaderModuleId,
    pub(super) mono_vertex: gfx_core::ShaderModuleId,
    pub(super) mono_fragment: gfx_core::ShaderModuleId,
    #[cfg(target_os = "windows")]
    pub(super) subpixel_vertex: gfx_core::ShaderModuleId,
    #[cfg(target_os = "windows")]
    pub(super) subpixel_fragment: gfx_core::ShaderModuleId,
    #[cfg(target_os = "windows")]
    pub(super) subpixel_grayscale_fragment: gfx_core::ShaderModuleId,
    pub(super) poly_vertex: gfx_core::ShaderModuleId,
    pub(super) poly_fragment: gfx_core::ShaderModuleId,
    pub(super) poly_color_fragment: gfx_core::ShaderModuleId,
    pub(super) underline_vertex: gfx_core::ShaderModuleId,
    pub(super) underline_fragment: gfx_core::ShaderModuleId,
    pub(super) backdrop_blur_vertex: gfx_core::ShaderModuleId,
    pub(super) backdrop_blur_fragment: gfx_core::ShaderModuleId,
}
