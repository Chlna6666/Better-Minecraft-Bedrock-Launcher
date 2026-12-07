//! Destruction of window-owned IDs. Device/format-shared pipelines and layouts stay in the core.
use super::*;

struct WindowResources {
    frames: Vec<FrameResources>,
    atlas: FxHashMap<AtlasTextureId, NovaGpuAtlasTexture>,
    path: PathMaskTarget,
    blur: Option<BackdropBlurTargets>,
    root: Option<RootColorTarget>,
    pending_offscreen: Option<pending_offscreen::PendingOffscreenTargets>,
    pending_surface: Option<pending_surface::PendingSurfaceAttachments>,
    retired_offscreen: Vec<pending_offscreen::RetiredOffscreenTargets>,
    depth: RenderTarget,
    sampler: SamplerId,
    swapchain: SwapchainId,
    surface: SurfaceId,
}

impl NovaRenderer {
    pub(super) fn destroy_window_resources(&mut self) {
        let window_resources = WindowResources {
            path: self.current_path_mask_target(),
            blur: self.filters.targets.take(),
            root: self.root_color.take_target(),
            pending_offscreen: self.pending_offscreen_targets.take(),
            pending_surface: self.pending_surface_attachments.take(),
            retired_offscreen: std::mem::take(&mut self.retired_offscreen_targets),
            frames: std::mem::take(&mut self.frame_resources),
            atlas: std::mem::take(&mut self.gpu_atlas_textures),
            depth: RenderTarget {
                byte_size: u64::from(self.current_size.width)
                    * u64::from(self.current_size.height)
                    * 4,
                texture: self.depth_texture,
                texture_view: self.depth_texture_view,
            },
            sampler: self.atlas_sampler,
            swapchain: self.swapchain,
            surface: self.surface,
        };
        match &mut *lock_backend(&self.backend) {
            #[cfg(all(
                feature = "nova-gfx-opengl",
                any(target_os = "windows", target_os = "linux", target_os = "android")
            ))]
            NovaBackend::OpenGl(device) => resources(device, window_resources, "OpenGL"),
            #[cfg(all(feature = "nova-gfx-dx11", target_os = "windows"))]
            NovaBackend::Dx11(device) => resources(device, window_resources, "DX11"),
            #[cfg(all(feature = "nova-gfx-dx12", target_os = "windows"))]
            NovaBackend::Dx12(device) => resources(device, window_resources, "DX12"),
            #[cfg(all(feature = "nova-gfx-metal", target_os = "macos"))]
            NovaBackend::Metal(device) => resources(device, window_resources, "Metal"),
            #[cfg(all(
                feature = "nova-gfx-vulkan",
                any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
            ))]
            NovaBackend::Vulkan(device) => resources(device, window_resources, "Vulkan"),
            #[cfg(not(any(
                all(
                    feature = "nova-gfx-opengl",
                    any(target_os = "windows", target_os = "linux", target_os = "android")
                ),
                all(feature = "nova-gfx-dx11", target_os = "windows"),
                all(feature = "nova-gfx-dx12", target_os = "windows"),
                all(feature = "nova-gfx-metal", target_os = "macos"),
                all(
                    feature = "nova-gfx-vulkan",
                    any(target_os = "windows", target_os = "linux", target_os = "freebsd", target_os = "android")
                )
            )))]
            NovaBackend::Unavailable => {}
        }
    }
}

fn resources<D: ResourceDevice + SurfaceDevice + PipelineDevice>(
    device: &mut D,
    resources: WindowResources,
    backend: &str,
) {
    log::debug!(target: "gpui_gpu_shutdown", "window resources destroy backend={backend} phase=path");
    destroy_path_mask_target(device, resources.path, backend);
    log::debug!(target: "gpui_gpu_shutdown", "window resources destroy backend={backend} phase=filters");
    if let Some(blur) = resources.blur {
        destroy_backdrop_blur_target_chain(device, blur, backend);
    }
    if let Some(root) = resources.root {
        root_color::destroy_target(device, root);
    }
    // Old physical targets may be referenced by GPU work from a different
    // frame slot. Renderer::destroy drains all window fences first.
    for retired in resources.retired_offscreen {
        pending_offscreen::destroy(device, backend, retired.targets);
    }
    // The prepared bundle was never submitted. Drop it independently of
    // Active and before releasing the frame buffers referenced by its sets.
    if let Some(pending) = resources.pending_offscreen {
        pending_offscreen::destroy(device, backend, pending);
    }
    if let Some(pending) = resources.pending_surface {
        pending_surface::destroy(device, backend, pending);
    }
    log::debug!(target: "gpui_gpu_shutdown", "window resources destroy backend={backend} phase=atlas");
    for (atlas_id, texture) in resources.atlas {
        destroy_gpu_atlas_texture(device, texture, backend, atlas_id);
    }
    log::debug!(target: "gpui_gpu_shutdown", "window resources destroy backend={backend} phase=frames");
    let buffers: FxHashSet<_> = resources
        .frames
        .iter()
        .flat_map(|frame| frame.buffers.ids())
        .collect();
    for frame_resources in resources.frames {
        frame(device, frame_resources);
    }
    for buffer in buffers {
        release(device.destroy_buffer(buffer), "frame buffer");
    }
    log::debug!(target: "gpui_gpu_shutdown", "window resources destroy backend={backend} phase=depth");
    release(
        device.destroy_texture_view(resources.depth.texture_view),
        "depth view",
    );
    release(
        device.destroy_texture(resources.depth.texture),
        "depth texture",
    );
    release(device.destroy_sampler(resources.sampler), "atlas sampler");
    log::debug!(target: "gpui_gpu_shutdown", "window resources destroy backend={backend} phase=swapchain");
    release(
        SurfaceDevice::destroy_swapchain(device, resources.swapchain),
        "swapchain",
    );
    log::debug!(target: "gpui_gpu_shutdown", "window resources destroy backend={backend} phase=surface");
    release(
        SurfaceDevice::destroy_surface(device, resources.surface),
        "surface",
    );
}

fn frame<D: ResourceDevice>(device: &mut D, frame: FrameResources) {
    let sets = frame.bind_groups;
    for bind_group in [
        sets.quad_bind_group,
        sets.shadow_bind_group,
        sets.path_rasterization_bind_group,
        sets.underline_bind_group,
    ] {
        release(device.destroy_bind_group(bind_group), "frame bind group");
    }
    // Path and sprite sets are owned by the path/atlas targets, not duplicated here.
}

fn release(result: gfx_core::Result<()>, resource: &str) {
    if let Err(error) = result {
        log::debug!("failed to destroy Nova window {resource}: {error}");
    }
}
