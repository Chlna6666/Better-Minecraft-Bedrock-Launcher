//! Exercise production shader artifacts, packing, atlas encoding and resource layouts together.
#![expect(
    unsafe_code,
    reason = "the OpenGL hardware test owns a temporary native HWND"
)]

use super::*;
use gfx_core::TextureTransferDevice;
use gfx_core::*;

#[test]
#[cfg(feature = "nova-gfx-dx11")]
#[ignore = "requires Windows hardware D3D11"]
fn dx11_production_glyphs_and_images_reach_native_pixels() {
    let mut device = Dx11Device::new(&DeviceDescriptor::default()).expect("DX11 device");
    println!("GPUI DX11 sprite adapter: {}", device.adapter_name());
    verify_sprite_pixels(
        &mut device,
        cached_dx11_shader_binaries().expect("DX11 artifacts"),
    );
}

#[test]
#[cfg(feature = "nova-gfx-dx12")]
#[ignore = "requires Windows hardware D3D12"]
fn dx12_production_glyphs_and_images_reach_native_pixels() {
    let mut device = Dx12Device::new(&DeviceDescriptor::default()).expect("DX12 device");
    println!("GPUI DX12 sprite adapter: {}", device.adapter_name());
    verify_sprite_pixels(
        &mut device,
        cached_dx12_shader_binaries().expect("DX12 artifacts"),
    );
}

#[test]
#[cfg(feature = "nova-gfx-vulkan")]
#[ignore = "requires Windows hardware Vulkan"]
fn vulkan_production_glyphs_and_images_reach_native_pixels() {
    let mut device = VulkanDevice::new(&DeviceDescriptor::default()).expect("Vulkan device");
    println!("GPUI Vulkan sprite adapter: {}", device.adapter_name());
    verify_sprite_pixels(
        &mut device,
        cached_vulkan_shader_binaries().expect("Vulkan artifacts"),
    );
}

#[test]
#[cfg(feature = "nova-gfx-opengl")]
#[ignore = "requires Windows hardware OpenGL 4.5"]
fn opengl_production_glyphs_and_images_reach_native_pixels() {
    let window = native_window::Window::new();
    // SAFETY: the HWND lives throughout initialization; the device owns its WGL bootstrap.
    let mut device = unsafe {
        OpenGlDevice::new(
            &DeviceDescriptor::default(),
            window.display(),
            window.handle(),
        )
    }
    .expect("OpenGL 4.5 device");
    verify_sprite_pixels(
        &mut device,
        cached_opengl_shader_binaries().expect("GLSL artifacts"),
    );
}

fn verify_sprite_pixels<D>(device: &mut D, shaders: ShaderBinaries)
where
    D: gfx_core::Device
        + ResourceDevice
        + PipelineDevice
        + PresentationDevice
        + TextureTransferDevice,
{
    verify_r8_transfers(device);
    relocation::verify_texture_copies(device);
    let config = SurfaceConfig::new(16, 16, Format::Bgra8Unorm).expect("config");
    let pipeline_count = device.resource_stats().render_pipelines;
    let core = create_renderer_core(device, config, "sprite hardware gate", shaders.clone())
        .expect("production core");
    assert_eq!(
        device.resource_stats().render_pipelines - pipeline_count,
        15,
        "the Windows core shares its eight ordinary blend pipelines and keeps both LCD variants"
    );
    let resources = create_renderer_resources(device, config, "sprite hardware gate", &core)
        .expect("production resources");
    let (target, view) = color_target(device, config.size);
    upload_globals(device, resources.frame_resources[0].buffers, config.size);
    primitives::verify_quad_clipping(device, &resources, target, view);
    relocation::verify_atlas_compaction(device, &resources, target, view);
    // Preserve the existing DX11/GL gates; the added backends validate atlas formats here.
    if matches!(
        D::BACKEND_KIND,
        gfx_core::BackendKind::Dx11 | gfx_core::BackendKind::OpenGl
    ) {
        primitives::verify_pixels(device, &resources, target, view);
        paths::verify_pixels(device, &resources, target, view);
    }
    filters::verify_pixels(device, &resources);
    for kind in [
        AtlasTextureKind::Monochrome,
        AtlasTextureKind::Subpixel,
        AtlasTextureKind::Bgra,
        AtlasTextureKind::Rgba,
    ] {
        let fragmented = if kind == AtlasTextureKind::Monochrome {
            relocation::fragment_heap(device)
        } else {
            None
        };
        let atlas = atlas_texture(device, &resources, kind);
        relocation::compact_heap(device, fragmented);
        let samplings: &[u32] = if kind == AtlasTextureKind::Subpixel { &[0, 1] } else { &[0, 1, 3] };
        for &sampling in samplings {
            let (pipeline, set) = upload_sprite(
                device,
                &resources,
                &atlas,
                (kind, crate::white().into()),
                sampling,
            );
            let step = RenderCommand::Draw(DrawCommand {
                pipeline,
                bind_groups: bind_group_list([set]),
                vertex_count: 4,
                instance_count: 1,
                first_vertex: 0,
                first_instance: 0,
                scissor: None,
            });
            device
                .render_to_textures(&[RenderPassCommands {
                    color_attachments: std::slice::from_ref(&view),
                    render_pass: resources.render_pass,
                    commands: std::slice::from_ref(&step),
                    color_load_op: LoadOp::Clear(ClearColor {
                        red: 0.0,
                        green: 0.0,
                        blue: 0.0,
                        alpha: 1.0,
                    }),
                    clear_region: None,
                    depth_attachment: Some(gfx_core::DepthAttachment {
                        target: resources.depth_texture_view,
                        depth_load_op: LoadOp::Clear(1.0),
                        stencil_load_op: None,
                    }),
                    viewport: None,
                    resolve_target: None,
                }])
                .expect("production sprite draw");
            let pixels = device.read_texture(target).expect("GPU sprite readback");
            let expected = if matches!(
                kind,
                AtlasTextureKind::Monochrome | AtlasTextureKind::Subpixel
            ) {
                [255, 255, 255, 255]
            } else {
                [0, 0, 255, 255]
            };
            // A rotated, half-size glyph covers [4, 12) on each axis, then the clip
            // removes its first two columns. Both paths sample the original atlas tile.
            let domain = if sampling == 3 { 0..16 } else { 4..12 };
            for y in domain.clone() {
                for x in domain.clone() {
                    let pixel = if sampling == 3 && !((6..12).contains(&x) && (4..12).contains(&y)) {
                        [0, 0, 0, 255]
                    } else {
                        expected
                    };
                    let offset = y * pixels.bytes_per_row as usize + x * 4;
                    assert_eq!(
                        &pixels.bytes[offset..offset + 4],
                        &pixel,
                        "{kind:?} sampling={sampling} at ({x},{y})"
                    );
                }
            }
            println!("production {kind:?} sampling={sampling}: native pixels verified");
        }
        if kind == AtlasTextureKind::Monochrome {
            verify_mono_tint(device, &resources, &atlas, target, view);
            bounds::verify(device, &resources, &atlas, target, view);
        }
    }
    shadows::verify(device, shaders.clone());
    underlines::verify(device, shaders.clone());
    images::verify(device, shaders);
}

fn verify_r8_transfers<D: ResourceDevice + TextureTransferDevice>(device: &mut D) {
    let texture = device
        .create_texture(&TextureDescriptor {
            label: Some("odd-pitch R8 coverage".into()),
            size: Extent2d::new(7, 5).expect("extent"),
            mip_level_count: 1,
            format: Format::R8Unorm,
            usage: TextureUsage::COPY_DST | TextureUsage::COPY_SRC | TextureUsage::SAMPLED,
            memory_location: MemoryLocation::GpuOnly,
            dimension: TextureDimension::D2,
            sample_count: 1,
        })
        .expect("R8 texture");
    let source = (0..49).map(|index| (index * 5) as u8).collect::<Vec<_>>();
    let replacement = vec![193; 19];
    let full = TextureWriteDescriptor {
        texture,
        mip_level: 0,
        origin: Origin2d::ZERO,
        size: Extent2d::new(7, 5).expect("extent"),
        layout: TextureDataLayout::new(4, 9, 5).expect("odd pitch"),
    };
    let partial = TextureWriteDescriptor {
        texture,
        mip_level: 0,
        origin: Origin2d { x: 2, y: 1 },
        size: Extent2d::new(3, 3).expect("extent"),
        layout: TextureDataLayout::new(4, 5, 3).expect("odd pitch"),
    };
    ResourceDevice::write_texture_batch(
        device,
        [
            TextureWrite {
                descriptor: full,
                data: &source,
            },
            TextureWrite {
                descriptor: partial,
                data: &replacement,
            },
        ],
    )
    .expect("batched R8 upload");
    let pixels = device.read_texture(texture).expect("R8 readback");
    for y in 0..5 {
        for x in 0..7 {
            let expected = if (1..4).contains(&y) && (2..5).contains(&x) {
                193
            } else {
                source[4 + y * 9 + x]
            };
            assert_eq!(
                pixels.bytes[y * pixels.bytes_per_row as usize + x],
                expected,
                "R8 odd-pitch partial update at ({x},{y})"
            );
        }
    }
    device.destroy_texture(texture).expect("R8 cleanup");
}

fn color_target<D: ResourceDevice>(device: &mut D, size: Extent2d) -> (TextureId, TextureViewId) {
    let texture = device
        .create_texture(&TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            format: Format::Bgra8Unorm,
            usage: TextureUsage::COLOR_ATTACHMENT
                | TextureUsage::COPY_SRC
                | TextureUsage::COPY_DST
                | TextureUsage::SAMPLED,
            memory_location: MemoryLocation::GpuOnly,
            dimension: TextureDimension::D2,
            sample_count: 1,
        })
        .expect("readback target");
    let view = device
        .create_texture_view(&TextureViewDescriptor {
            label: None,
            texture,
            format: Format::Bgra8Unorm,
            base_mip_level: 0,
            mip_level_count: 1,
        })
        .expect("target view");
    (texture, view)
}

fn upload_globals<D: ResourceDevice>(
    device: &mut D,
    buffers: resources::FrameResourceBuffers,
    extent: Extent2d,
) {
    let mut chunk_cache = RetainedChunkCache::default();
    let mut upload = FrameUpload::default();
    upload.encode(
        &mut chunk_cache,
        &crate::scene::Painter::default(),
        &[],
        DrawableSize {
            width: extent.width(),
            height: extent.height(),
        },
        DrawableSize {
            width: extent.width(),
            height: extent.height(),
        },
        &RenderingParameters::system(),
        false,
        BackdropBlurQuality::Full,
    );
    device
        .write_buffer(buffers.global_buffer, 0, &upload.globals)
        .expect("globals");
    device
        .write_buffer(buffers.text_raster_buffer, 0, &upload.text_raster_params)
        .expect("text parameters");
}

fn atlas_texture<D: ResourceDevice>(
    device: &mut D,
    resources: &RendererResources,
    kind: AtlasTextureKind,
) -> NovaGpuAtlasTexture {
    let atlas = create_atlas_texture_resources(
        device,
        "sprite hardware gate",
        AtlasTextureId { index: 1, kind },
        size(DevicePixels(16), DevicePixels(16)),
        &AtlasResourceDescriptor {
            mono_sprite_bind_group_layout: resources.mono_sprite_bind_group_layout,
            poly_sprite_bind_group_layout: resources.poly_sprite_bind_group_layout,
            frame_buffers: vec![resources.frame_resources[0].buffers],
            sampler: resources.atlas_sampler,
        },
        NovaAtlasBindGroupMode::UsedByTextureKind,
    )
    .expect("production atlas");
    let source = match kind {
        AtlasTextureKind::Monochrome => vec![255; 64],
        AtlasTextureKind::Subpixel => vec![255; 256],
        AtlasTextureKind::Bgra => [0, 0, 255, 255].repeat(64),
        AtlasTextureKind::Rgba => [255, 0, 0, 255].repeat(64),
    };
    let bytes_per_pixel = atlas_bytes_per_pixel(kind);
    let mut tile = vec![0; 64 * bytes_per_pixel];
    frame_upload::atlas_encoding::encode_atlas_upload(
        &mut tile,
        size(DevicePixels(8), DevicePixels(8)),
        &source,
        kind,
    )
    .expect("production pixel encoder");
    let row_bytes = 16 * bytes_per_pixel;
    let tile_row_bytes = 8 * bytes_per_pixel;
    let mut pixels = vec![0; 16 * row_bytes];
    for y in 0..8 {
        let start = (y + 4) * row_bytes + 4 * bytes_per_pixel;
        pixels[start..start + tile_row_bytes]
            .copy_from_slice(&tile[y * tile_row_bytes..(y + 1) * tile_row_bytes]);
    }
    device
        .write_texture(
            TextureWriteDescriptor {
                texture: atlas.texture,
                mip_level: 0,
                origin: Origin2d { x: 0, y: 0 },
                size: Extent2d::new(16, 16).expect("atlas extent"),
                layout: TextureDataLayout {
                    offset: 0,
                    bytes_per_row: std::num::NonZeroU32::new(row_bytes as u32).expect("row pitch"),
                    rows_per_image: std::num::NonZeroU32::new(16).expect("row count"),
                },
            },
            &pixels,
        )
        .expect("atlas upload");
    atlas
}

fn upload_sprite<D: ResourceDevice>(
    device: &mut D,
    resources: &RendererResources,
    atlas: &NovaGpuAtlasTexture,
    appearance: (AtlasTextureKind, crate::Rgba),
    sampling: u32,
) -> (RenderPipelineId, BindGroupId) {
    let (kind, color) = appearance;
    let bounds = bounds(point(px(0.0), px(0.0)), size(px(16.0), px(16.0))).scale(1.0);
    let clip = if sampling == 3 {
        Bounds::new(point(px(6.0), px(0.0)), size(px(10.0), px(16.0))).scale(1.0)
    } else {
        bounds
    };
    let mask = crate::ContentMask::new(clip);
    let transformation = if sampling == 3 {
        crate::TransformationMatrix {
            rotation_scale: [[0.0, -0.5], [0.5, 0.0]],
            translation: [0.75, 0.25],
        }
    } else {
        Default::default()
    };
    let tile = AtlasTile {
        texture_id: AtlasTextureId { index: 1, kind },
        bounds: bounds_device_pixels(),
        ..test_atlas_tile()
    };
    let buffers = resources.frame_resources[0].buffers;
    let pipelines = resources.pipelines.opaque;
    let mut bytes = Vec::new();
    if matches!(
        kind,
        AtlasTextureKind::Monochrome | AtlasTextureKind::Subpixel
    ) {
        write_monochrome_sprite(
            &mut bytes,
            &MonochromeSprite {
                order: 0,
                pad: if sampling == 3 { crate::MonochromeSpriteSampling::TransformedGlyph as u32 } else { 0 },
                animation_id: None,
                bounds,
                content_mask: mask,
                color,
                tile,
                transformation,
            },
        );
        device
            .write_buffer(buffers.mono_sprite_buffer, 0, &bytes)
            .expect("glyph packer upload");
        (
            if kind == AtlasTextureKind::Subpixel {
                pipelines.subpixel_sprites
            } else {
                pipelines.mono_sprites
            },
            atlas.mono_bind_groups[0],
        )
    } else {
        write_polychrome_sprite(
            &mut bytes,
            &PolychromeSprite {
                transformation,
                order: 0,
                sampling,
                grayscale: false,
                opacity: 1.0,
                animation_id: None,
                bounds,
                content_mask: mask,
                corner_radii: Default::default(),
                tile,
            },
        );
        device
            .write_buffer(buffers.poly_sprite_buffer, 0, &bytes)
            .expect("image packer upload");
        (pipelines.poly_sprites, atlas.poly_bind_groups[0])
    }
}

fn verify_mono_tint<D>(
    device: &mut D,
    resources: &RendererResources,
    atlas: &NovaGpuAtlasTexture,
    target: TextureId,
    view: TextureViewId,
) where
    D: ResourceDevice + PresentationDevice + TextureTransferDevice,
{
    // Reuse the uploaded R8 coverage. Only sprite color/alpha buffers change.
    for (color, expected) in [
        (0xff0000ff, [0, 0, 255, 255]),
        (0x00ff0080, [0, 128, 0, 255]),
        (0x0000ff00, [0, 0, 0, 255]),
    ] {
        let (pipeline, set) = upload_sprite(
            device,
            resources,
            atlas,
            (AtlasTextureKind::Monochrome, crate::rgba(color).into()),
            0,
        );
        let step = RenderCommand::Draw(DrawCommand {
            pipeline,
            bind_groups: bind_group_list([set]),
            vertex_count: 4,
            instance_count: 1,
            first_vertex: 0,
            first_instance: 0,
            scissor: None,
        });
        device
            .render_to_textures(&[RenderPassCommands {
                color_attachments: std::slice::from_ref(&view),
                render_pass: resources.render_pass,
                commands: std::slice::from_ref(&step),
                color_load_op: LoadOp::Clear(ClearColor {
                    red: 0.0,
                    green: 0.0,
                    blue: 0.0,
                    alpha: 1.0,
                }),
                clear_region: None,
                depth_attachment: Some(gfx_core::DepthAttachment {
                    target: resources.depth_texture_view,
                    depth_load_op: LoadOp::Clear(1.0),
                    stencil_load_op: None,
                }),
                viewport: None,
                resolve_target: None,
            }])
            .expect("same R8 atlas with changed text color/alpha");
        let pixels = device.read_texture(target).expect("tint readback");
        let offset = 8 * pixels.bytes_per_row as usize + 8 * 4;
        assert_eq!(
            &pixels.bytes[offset..offset + 4],
            &expected,
            "R8 tint {color:08x}"
        );
    }
}

fn bounds_device_pixels() -> Bounds<DevicePixels> {
    bounds(
        point(DevicePixels(4), DevicePixels(4)),
        size(DevicePixels(8), DevicePixels(8)),
    )
}

mod bounds;
mod comparison;
mod filters;
mod images;
mod paths;
mod primitives;
mod relocation;
mod shadows;
mod underlines;

pub(in crate::platform) mod native_window {
    use windows::{
        Win32::{
            Foundation::{HINSTANCE, HWND},
            System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::*,
        },
        core::w,
    };
    use raw_window_handle::{
        RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowsDisplayHandle,
    };

    pub(in crate::platform) struct Window(HWND);
    impl Window {
        pub(in crate::platform::nova) fn new() -> Self {
            Self::create(WS_OVERLAPPEDWINDOW, 32)
        }
        pub(in crate::platform) fn renderer_fixture() -> Self {
            Self::create(WS_POPUP, 512)
        }
        pub(in crate::platform) fn resize(&self, width: u32, height: u32) {
            // SAFETY: the fixture owns this HWND on the test thread; only its size changes.
            unsafe {
                SetWindowPos(
                    self.0,
                    None,
                    0,
                    0,
                    width as i32,
                    height as i32,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
            }
            .expect("resize fixture HWND");
        }
        fn create(style: WINDOW_STYLE, size: i32) -> Self {
            // SAFETY: built-in STATIC class; a hidden HWND is owned and destroyed on this thread.
            let handle = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    w!("GPUI sprite GPU test"),
                    style,
                    0,
                    0,
                    size,
                    size,
                    None,
                    None,
                    Some(HINSTANCE(GetModuleHandleW(None).expect("module").0)),
                    None,
                )
            }
            .expect("test HWND");
            Self(handle)
        }
        pub(super) fn display(&self) -> RawDisplayHandle {
            RawDisplayHandle::Windows(WindowsDisplayHandle::new())
        }
        pub(super) fn handle(&self) -> RawWindowHandle {
            let mut handle = Win32WindowHandle::new(
                std::num::NonZeroIsize::new(self.0.0 as isize).expect("non-null HWND"),
            );
            // SAFETY: the process module exists for the whole test.
            handle.hinstance = std::num::NonZeroIsize::new(
                unsafe { GetModuleHandleW(None).expect("module") }.0 as isize,
            );
            RawWindowHandle::Win32(handle)
        }
    }
    impl raw_window_handle::HasDisplayHandle for Window {
        fn display_handle(
            &self,
        ) -> Result<
            raw_window_handle::DisplayHandle<'_>,
            raw_window_handle::HandleError,
        > {
            Ok(raw_window_handle::DisplayHandle::windows())
        }
    }
    impl raw_window_handle::HasWindowHandle for Window {
        fn window_handle(
            &self,
        ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError>
        {
            // SAFETY: the HWND is owned by self and remains live throughout this borrow.
            Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(self.handle()) })
        }
    }
    impl Drop for Window {
        fn drop(&mut self) {
            // SAFETY: this test still owns the HWND on its creating thread.
            unsafe { DestroyWindow(self.0) }.expect("destroy test HWND");
        }
    }
}
