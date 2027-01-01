use super::*;

#[test]
#[ignore = "requires Windows hardware D3D11 feature level 11.0"]
fn sampled_mip_upload_and_fixed_sampler_reach_native_pixels() {
    let mut device = Dx11Device::new(&DeviceDescriptor::default()).expect("hardware DX11 device");
    let (target, view) = texture(
        &mut device,
        Format::Rgba8Unorm,
        TextureUsage::COLOR_ATTACHMENT | TextureUsage::COPY_SRC,
        1,
    );
    let (image, _) = texture(
        &mut device,
        Format::Rgba8Unorm,
        TextureUsage::SAMPLED | TextureUsage::COPY_DST,
        2,
    );
    let image_view = device
        .create_texture_view(&TextureViewDescriptor {
            label: None,
            texture: image,
            format: Format::Rgba8Unorm,
            base_mip_level: 0,
            mip_level_count: 2,
        })
        .expect("mip SRV");
    let mut pixels = vec![0; 8];
    pixels.extend([32u8, 64, 192, 255].repeat(8 * 8));
    let upload = TextureWriteDescriptor {
        texture: image,
        mip_level: 1,
        origin: Origin2d::default(),
        size: Extent2d::new(8, 8).expect("mip extent"),
        layout: TextureDataLayout::new(8, 32, 8).expect("pitch"),
    };
    device
        .write_texture(upload, &pixels)
        .expect("offset mip upload");
    let sampler = device
        .create_sampler(&SamplerDescriptor::default())
        .expect("sampler");
    let layout = device
        .create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: vec![
                BindGroupLayoutEntry {
                    binding: 3,
                    binding_type: BindingType::SampledTexture,
                    stages: ShaderStages::FRAGMENT,
                },
                BindGroupLayoutEntry {
                    binding: 4,
                    binding_type: BindingType::Sampler,
                    stages: ShaderStages::FRAGMENT,
                },
            ],
        })
        .expect("sample layout");
    let set = device
        .create_bind_group(&BindGroupDescriptor {
            label: None,
            layout,
            entries: vec![
                BindGroupEntry {
                    binding: 3,
                    resource: BindingResource::Texture(TextureBinding {
                        texture_view: image_view,
                    }),
                },
                BindGroupEntry {
                    binding: 4,
                    resource: BindingResource::Sampler(SamplerBinding { sampler }),
                },
            ],
        })
        .expect("sample set");
    let layout = device
        .create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: vec![layout],
        })
        .expect("pipeline layout");
    let source = "@group(0) @binding(3) var image: texture_2d<f32>; @group(0) @binding(4) var image_sampler: sampler; @vertex fn vs(@builtin(vertex_index) v: u32) -> @builtin(position) vec4<f32> { let points = array<vec2<f32>,3>(vec2<f32>(-1.0,-1.0),vec2<f32>(3.0,-1.0),vec2<f32>(-1.0,3.0)); return vec4<f32>(points[v],0.0,1.0); } @fragment fn fs() -> @location(0) vec4<f32> { return textureSampleLevel(image, image_sampler, vec2<f32>(0.5),1.0); }";
    let pass = pass(&mut device, false);
    let pipeline = pipeline(
        &mut device,
        source,
        pass,
        layout,
        gfx_core::BlendMode::Replace,
        false,
    );
    device
        .render_to_textures(&[RenderPassCommands {
            color_attachments: std::slice::from_ref(&view),
            render_pass: pass,
            commands: &[RenderCommand::Draw(DrawCommand {
                pipeline,
                bind_groups: bind_group_list([set]),
                vertex_count: 3,
                first_vertex: 0,
                instance_count: 1,
                first_instance: 0,
                scissor: None,
            })],
            color_load_op: LoadOp::Clear(CLEAR),
            clear_region: None,
            depth_attachment: None,
            viewport: None,
            resolve_target: None,

        }])
        .expect("sample draw");
    let result = device.read_texture(target).expect("sample readback");
    assert!(
        result
            .bytes
            .chunks_exact(4)
            .all(|pixel| pixel == [32, 64, 192, 255]),
        "sample output: {:?}",
        &result.bytes[..16]
    );
}
/// Hardware-only regression: verify that a D2Array owns independent
/// layer/mip storage while exposing one sampled texture view.
#[test]
#[ignore = "requires native graphics hardware; D2Array layer upload and view"]
fn sampled_texture_array_uses_distinct_native_subresources() {
    use gfx_core::{TextureArrayLayerUpload, TextureArrayLayerWriteDescriptor};
    let mut device = Dx11Device::new(&DeviceDescriptor::default()).expect("D3D11");
    let caps = device.texture_array_capabilities();
    assert!(caps.array_resources && caps.layer_uploads);
    let desc = TextureDescriptor {
        label: Some("native layered texture test".into()),
        size: Extent2d::new(8, 8).unwrap(),
        mip_level_count: 2,
        format: Format::Rgba8Unorm,
        usage: TextureUsage::SAMPLED | TextureUsage::COPY_DST,
        memory_location: MemoryLocation::GpuOnly,
        dimension: TextureDimension::D2Array { layers: 3 },
            sample_count: 1,
        };
    let texture = device.create_texture(&desc).unwrap();
    let view = device
        .create_texture_view(&TextureViewDescriptor {
            label: None,
            texture,
            base_mip_level: 0,
            mip_level_count: 2,
            format: Format::Rgba8Unorm,
        })
        .unwrap();
    let image = [10, 45, 180, 255].repeat(4 * 4);
    let layer_write = TextureArrayLayerWriteDescriptor {
        texture,
        upload: TextureArrayLayerUpload {
            layer: 2,
            mip_level: 1,
            origin: Origin2d::ZERO,
            extent: Extent2d::new(4, 4).unwrap(),
            layout: TextureDataLayout::new(0, 16, 4).unwrap(),
        },
    };
    device
        .write_texture_array_layer(layer_write, &image)
        .unwrap();
    assert!(
        device
            .write_texture(
                TextureWriteDescriptor {
                    texture,
                    mip_level: 1,
                    origin: Origin2d::ZERO,
                    size: Extent2d::new(4, 4).unwrap(),
                    layout: TextureDataLayout::new(0, 16, 4).unwrap(),
                },
                &image,
            )
            .is_err(),
        "2D uploads must not alias layer zero of a D2Array"
    );
    assert_eq!(layer_write.subresource_index(2).unwrap(), 5);
    device.destroy_texture_view(view).unwrap();
    device.destroy_texture(texture).unwrap();
}

#[test]
#[ignore = "requires Windows D3D11 hardware"]
fn ordered_offscreen_batch_returns_native_completion() {
    let mut device = Dx11Device::new(&DeviceDescriptor::default()).expect("D3D11 device");
    use gfx_core::{OffscreenQueuePreference, SubmissionStatus};
    let (target, view) = texture(&mut device, Format::Rgba8Unorm,
        TextureUsage::COLOR_ATTACHMENT | TextureUsage::COPY_SRC, 1);
    let pass = pass(&mut device, false);
    let clear = |color| RenderPassCommands {
        color_attachments: std::slice::from_ref(&view), render_pass: pass,
        commands: &[], color_load_op: LoadOp::Clear(color), clear_region: None,
        depth_attachment: None, viewport: None, resolve_target: None,
    };
    let preference = OffscreenQueuePreference::OrderedGraphics;
    assert!(device.render_to_textures_on_queue(&[], &[], preference).unwrap().is_none());
    let first = clear(CLEAR);
    assert!(device.render_to_textures_on_queue(std::slice::from_ref(&first), &[], preference).is_err());
    let second = clear(ClearColor { red: 0., green: 1., blue: 0., alpha: 1. });
    let writer = device.render_to_textures_on_queue(&[first, second], &[None, None], preference)
        .expect("ordered raster batch").expect("nonempty batch must publish a writer");
    // Submit the next ordered writer without waiting for the previous one.
    let reader = device.render_to_textures_on_queue(&[clear(ClearColor {
        red: 0., green: 0., blue: 1., alpha: 1.,
    })], &[None], preference).unwrap().expect("next native submission");
    assert_ne!(writer, reader);
    assert_eq!(writer.generation(), reader.generation());
    assert!(writer.index() < reader.index());
    device.wait_submission(reader).expect("test-only completion wait");
    assert_eq!(device.poll_submission(writer).unwrap(), SubmissionStatus::Complete);
    assert_eq!(device.poll_submission(reader).unwrap(), SubmissionStatus::Complete);
    let pixels = device.read_texture(target).expect("native ordered pixel readback");
    assert!(pixels.bytes.chunks_exact(4).all(|pixel| pixel == [0, 0, 255, 255]));
    device.destroy_texture_view(view).unwrap();
    device.destroy_texture(target).unwrap();
}

#[test]
#[ignore = "requires Windows D3D11 hardware; byte-range transfer and untouched texels"]
fn texture_buffer_regions_preserve_native_pixels_and_constant_fallback() {
    use gfx_core::{CopyDirection, TextureBufferCopy};
    let mut device = Dx11Device::new(&DeviceDescriptor::default()).expect("hardware DX11");
    gfx_core::conformance::texture_buffer_roundtrip(&mut device).expect("both-way roundtrip");

    for (usage, size, offset, format) in [
        (
            BufferUsage::COPY_SRC | BufferUsage::COPY_DST,
            4 * 1024 * 1024,
            13,
            Format::R8Unorm,
        ),
        (
            BufferUsage::COPY_SRC
                | BufferUsage::COPY_DST
                | BufferUsage::STORAGE
                | BufferUsage::STORAGE_WRITE,
            4 * 1024 * 1024,
            513,
            Format::Rgba8Unorm,
        ),
        (
            BufferUsage::COPY_SRC | BufferUsage::COPY_DST | BufferUsage::UNIFORM,
            1024,
            13,
            Format::R8Unorm,
        ),
    ] {
        let buffer = device
            .create_buffer(&BufferDescriptor {
                label: None,
                size,
                usage,
                memory_location: MemoryLocation::GpuOnly,
            })
            .unwrap();
        let data: Vec<u8> = (0..size as usize)
            .map(|i| (i.wrapping_mul(71) ^ (i >> 5)) as u8)
            .collect();
        device.write_buffer(buffer, 0, &data).unwrap();
        let extent = Extent2d::new(17, 15).unwrap();
        let region = Extent2d::new(7, 9).unwrap();
        let bpp = format.bytes_per_pixel() as usize;
        let stride = extent.width() as usize * bpp;
        let texture = device
            .create_texture(&TextureDescriptor {
                label: None,
                size: extent,
                format,
                mip_level_count: 1,
                usage: TextureUsage::COPY_DST | TextureUsage::COPY_SRC,
                memory_location: MemoryLocation::GpuOnly,
                dimension: TextureDimension::D2,
                sample_count: 1,
            })
            .unwrap();
        let mut expected = vec![0x5a; stride * extent.height() as usize];
        device
            .write_texture(
                TextureWriteDescriptor {
                    texture,
                    mip_level: 0,
                    origin: Origin2d::ZERO,
                    size: extent,
                    layout: TextureDataLayout::new(0, stride as u32, extent.height()).unwrap(),
                },
                &expected,
            )
            .unwrap();
        device
            .copy_texture_buffer_batch(&[TextureBufferCopy {
                direction: CopyDirection::BufferToTexture,
                texture,
                buffer,
                buffer_offset: offset,
                texture_origin: Origin2d { x: 3, y: 2 },
                size: region,
            }])
            .unwrap();
        let row = region.width() as usize * bpp;
        for y in 0..region.height() as usize {
            let from = offset as usize + y * row;
            let to = (y + 2) * stride + 3 * bpp;
            expected[to..to + row].copy_from_slice(&data[from..from + row]);
        }
        assert_eq!(device.read_texture(texture).unwrap().bytes, expected);
        device.destroy_texture(texture).unwrap();
        device.destroy_buffer(buffer).unwrap();
    }
}

#[test]
#[ignore = "requires Windows D3D11 hardware; texture row pitch and buffer guards"]
fn texture_to_buffer_regions_preserve_offset_and_row_padding() {
    use gfx_core::{CopyDirection, TextureBufferCopy};
    let mut device = Dx11Device::new(&DeviceDescriptor::default()).expect("hardware DX11");
    for (format, width) in [(Format::R8Unorm, 7), (Format::Rgba8Unorm, 64)] {
        let region = Extent2d::new(width, 9).unwrap();
        let extent = Extent2d::new(width + 7, 15).unwrap();
        let usage = TextureUsage::COPY_SRC | TextureUsage::COPY_DST;
        let create = |device: &mut Dx11Device, size, format| {
            device
                .create_texture(&TextureDescriptor {
                    label: None,
                    size,
                    format,
                    usage,
                    mip_level_count: 1,
                    memory_location: MemoryLocation::GpuOnly,
                    dimension: TextureDimension::D2,
                    sample_count: 1,
                })
                .unwrap()
        };
        let texture = create(&mut device, extent, format);
        let bpp = format.bytes_per_pixel() as usize;
        let stride = extent.width() as usize * bpp;
        let source: Vec<_> = (0..stride * extent.height() as usize)
            .map(|i| ((i * 51) ^ (i >> 3)) as u8)
            .collect();
        device
            .write_texture(
                TextureWriteDescriptor {
                    texture,
                    mip_level: 0,
                    origin: Origin2d::ZERO,
                    size: extent,
                    layout: TextureDataLayout::new(0, stride as u32, extent.height()).unwrap(),
                },
                &source,
            )
            .unwrap();
        let buffer = device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 4096,
                usage: BufferUsage::COPY_SRC | BufferUsage::COPY_DST | BufferUsage::STORAGE,
                memory_location: MemoryLocation::GpuOnly,
            })
            .unwrap();
        let mut expected = vec![0xA5; 4096];
        device.write_buffer(buffer, 0, &expected).unwrap();
        let offset = 13;
        device
            .copy_texture_buffer_batch(&[TextureBufferCopy {
                direction: CopyDirection::TextureToBuffer,
                texture,
                buffer,
                buffer_offset: offset,
                texture_origin: Origin2d { x: 3, y: 2 },
                size: region,
            }])
            .unwrap();
        let row = width as usize * bpp;
        for y in 0..region.height() as usize {
            let from = (y + 2) * stride + 3 * bpp;
            let to = offset as usize + y * row;
            expected[to..to + row].copy_from_slice(&source[from..from + row]);
        }
        let check_extent = Extent2d::new(64, 64).unwrap();
        let check = create(&mut device, check_extent, Format::R8Unorm);
        device
            .copy_texture_buffer_batch(&[TextureBufferCopy {
                direction: CopyDirection::BufferToTexture,
                texture: check,
                buffer,
                buffer_offset: 0,
                texture_origin: Origin2d::ZERO,
                size: check_extent,
            }])
            .unwrap();
        assert_eq!(device.read_texture(check).unwrap().bytes, expected);
        device.destroy_texture(texture).unwrap();
        device.destroy_texture(check).unwrap();
        device.destroy_buffer(buffer).unwrap();
    }
}
