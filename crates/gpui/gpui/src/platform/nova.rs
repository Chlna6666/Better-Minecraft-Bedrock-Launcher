#![cfg_attr(
    not(any(
        all(
            feature = "nova-gfx-opengl",
            any(target_os = "windows", target_os = "linux")
        ),
        all(feature = "nova-gfx-dx11", target_os = "windows"),
        all(feature = "nova-gfx-dx12", target_os = "windows"),
        all(feature = "nova-gfx-metal", target_os = "macos"),
        all(
            feature = "nova-gfx-vulkan",
            any(target_os = "windows", target_os = "linux", target_os = "freebsd")
        )
    )),
    allow(
        dead_code,
        unreachable_code,
        unused_assignments,
        unused_imports,
        unused_variables
    )
)]

mod atlas;
mod atlas_resources;
mod backend;
mod blur_damage;
mod composite_target;
mod device;
mod diagnostics;
mod draw;
mod frame_upload;
mod limits;
mod pipeline;
mod prelude;
mod renderer;
mod rendering_parameters;
mod resource_bindings;
mod resource_layouts;
mod resources;
mod shader;
mod shader_artifacts;
mod surface;
mod surface_plan;
mod swapchain;
mod targets;
mod upload_metrics;
mod upload_packing;

use crate::{DirtyRegion, ImageId};
use atlas::*;
use atlas_resources::*;
use backend::*;
use blur_damage::*;
use device::*;
use diagnostics::*;
use draw::*;
use frame_upload::*;
use limits::*;
use pipeline::*;
use prelude::*;
use renderer::DrawableSize;
#[cfg(test)]
use renderer::backend_present_mode;
#[doc(hidden)]
pub use renderer::{NovaRenderer, NovaRendererAtlas};
pub(crate) use renderer::PresentReadiness;
use rendering_parameters::*;
use resource_bindings::*;
use resource_layouts::*;
use resources::*;
use shader::*;
use shader_artifacts::*;
use surface::*;
use surface_plan::*;
use swapchain::*;
use targets::*;
use upload_metrics::*;
use upload_packing::*;

#[cfg(feature = "bench-support")]
pub(crate) use frame_upload::{
    atlas_encoding::AtlasPixelEncodingBenchmarkCore, queue::AtlasUploadBenchmarkCore,
};

#[cfg(feature = "bench-support")]
pub(crate) struct FrameUploadBenchmarkCore {
    scene: crate::Scene,
    upload: FrameUpload,
    quad_chunks: RetainedChunkCache,
    rendering_parameters: RenderingParameters,
}

#[cfg(feature = "bench-support")]
impl FrameUploadBenchmarkCore {
    pub(crate) fn new(scene: crate::Scene) -> Self {
        Self {
            scene,
            upload: FrameUpload::default(),
            quad_chunks: RetainedChunkCache::default(),
            rendering_parameters: RenderingParameters::system(),
        }
    }

    pub(crate) fn next_frame(&mut self) -> (usize, usize, usize, usize, usize) {
        let size = DrawableSize {
            width: 1_920,
            height: 1_080,
        };
        let summary = self.upload.encode(
            &mut self.quad_chunks,
            &self.scene,
            #[cfg(test)]
            &crate::window::retained::RetainedPaint::default(),
            &[],
            size,
            size,
            &self.rendering_parameters,
            true,
            BackdropBlurQuality::Full,
        );
        (
            usize::try_from(summary.quad_count)
                .unwrap_or(usize::MAX)
                .saturating_add(usize::try_from(summary.backdrop_blur_count).unwrap_or(usize::MAX)),
            self.upload.batches.len(),
            [
                self.upload.globals.len(),
                self.upload.text_raster_params.len(),
                self.upload.quads.len(),
                self.upload.shadows.len(),
                self.upload.path_rasterization_vertices.len(),
                self.upload.path_sprites.len(),
                self.upload.mono_sprites.len(),
                self.upload.poly_sprites.len(),
                self.upload.underlines.len(),
                self.upload.backdrop_blur_passes.len(),
                self.upload.backdrop_blurs.len(),
                self.upload.animation_values.len(),
            ]
            .into_iter()
            .fold(0usize, usize::saturating_add),
            self.upload.retained_byte_capacity(&self.quad_chunks),
            self.upload.backdrop_blur_configs().len(),
        )
    }
}

#[cfg(feature = "bench-support")]
pub(crate) struct PathPackingBenchmarkCore {
    scene: crate::Scene,
    upload: FrameUpload,
    quad_chunks: RetainedChunkCache,
    rendering_parameters: RenderingParameters,
}

#[cfg(feature = "bench-support")]
impl PathPackingBenchmarkCore {
    pub(crate) fn new(scene: crate::Scene) -> Self {
        Self {
            scene,
            upload: FrameUpload::default(),
            quad_chunks: RetainedChunkCache::default(),
            rendering_parameters: RenderingParameters::system(),
        }
    }

    pub(crate) fn encode_cache_miss(&mut self) -> usize {
        self.upload.path_rasterization_cache.clear();
        self.upload.path_geometry_hash_memo.clear();
        let size = DrawableSize {
            width: 1_920,
            height: 1_080,
        };
        let summary = self.upload.encode(
            &mut self.quad_chunks,
            &self.scene,
            #[cfg(test)]
            &crate::window::retained::RetainedPaint::default(),
            &[],
            size,
            size,
            &self.rendering_parameters,
            true,
            BackdropBlurQuality::Full,
        );
        std::hint::black_box(self.upload.path_rasterization_vertices.as_slice());
        summary.path_vertex_count as usize
    }
}

#[cfg(test)]
mod tests;

#[cfg(all(
    test,
    target_os = "windows",
    any(
        feature = "nova-gfx-dx11",
        feature = "nova-gfx-dx12",
        feature = "nova-gfx-vulkan",
        feature = "nova-gfx-opengl"
    )
))]
pub(super) use tests::sprite_gpu::native_window;
