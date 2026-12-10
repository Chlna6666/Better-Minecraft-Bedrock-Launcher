use super::*;

pub(super) fn verify_pixels<D>(device: &mut D, resources: &RendererResources)
where
    D: ResourceDevice + PipelineDevice + PresentationDevice + TextureTransferDevice,
{
    let extent = Extent2d::new(16, 16).expect("extent");
    let (source, source_view) = color_target(device, extent);
    // Match production downsampling: window-sized depth cannot accompany these color targets.
    let (_, horizontal_view) = color_target(device, Extent2d::new(8, 16).expect("X extent"));
    let (target, view) = color_target(device, Extent2d::new(8, 8).expect("Y extent"));
    let mut pixels = [0_u8; 16 * 16 * 4];
    for y in 0..16 {
        for x in 0..16 {
            pixels[(y * 16 + x) * 4 + 3] = 255;
            if (6..10).contains(&x) && (6..10).contains(&y) {
                pixels[(y * 16 + x) * 4 + 2] = 255;
            }
        }
    }
    device
        .write_texture(
            TextureWriteDescriptor {
                texture: source,
                mip_level: 0,
                origin: Origin2d { x: 0, y: 0 },
                size: extent,
                layout: TextureDataLayout {
                    offset: 0,
                    bytes_per_row: std::num::NonZeroU32::new(64).expect("row pitch"),
                    rows_per_image: std::num::NonZeroU32::new(16).expect("row count"),
                },
            },
            &pixels,
        )
        .expect("blur source upload");
    let buffers = resources.frame_resources[0].buffers;
    let mut kernel = Vec::new();
    write_backdrop_blur_pass(&mut kernel, 2.0);
    write_backdrop_blur_pass(&mut kernel, 2.0);
    device
        .write_buffer(buffers.backdrop_blur_pass_buffer, 0, &kernel)
        .expect("Gaussian kernel upload");
    for (index, input, output, pipeline) in [
        (
            0,
            source_view,
            horizontal_view,
            resources.pipelines.backdrop_blur_downsample,
        ),
        (
            1,
            horizontal_view,
            view,
            resources.pipelines.backdrop_blur_upsample,
        ),
    ] {
        let set = device
            .create_bind_group(&BindGroupDescriptor {
                label: None,
                layout: resources.backdrop_blur_pass_bind_group_layout,
                entries: backdrop_blur_pass_resource_bindings(
                    &buffers,
                    input,
                    resources.atlas_sampler,
                ),
            })
            .expect("blur pass bindings");
        device
            .render_to_textures(&[RenderPassCommands {
                color_attachments: std::slice::from_ref(&output),
                render_pass: resources.pipelines.filter_render_pass,
                commands: &[RenderCommand::Draw(DrawCommand {
                    pipeline,
                    bind_groups: bind_group_list([set]),
                    vertex_count: 4,
                    instance_count: 1,
                    first_vertex: 0,
                    first_instance: index,
                    scissor: None,
                })],
                color_load_op: LoadOp::Clear(ClearColor {
                    red: 0.0,
                    green: 0.0,
                    blue: 0.0,
                    alpha: 1.0,
                }),
                clear_region: None,
                depth_attachment: None,
                viewport: None,
                resolve_target: None,
            }])
            .expect("Gaussian pass");
    }
    let pixels = device.read_texture(target).expect("blur readback");
    let center = primitives::pixel(&pixels, 3, 3)[2];
    assert!(
        center > 0 && center < 255,
        "Gaussian center is filtered: {center}"
    );
    let horizontal = primitives::pixel(&pixels, 2, 3)[2];
    let vertical = primitives::pixel(&pixels, 3, 2)[2];
    assert!(horizontal > 0 && vertical > 0, "both axes spread color");
    assert!(
        horizontal.abs_diff(vertical) <= 1,
        "symmetric Gaussian axes"
    );
    assert!(
        primitives::pixel(&pixels, 0, 0)[2] <= 1,
        "distant pixels retain the background"
    );
    println!("production horizontal and vertical Gaussian blur: native pixels verified");
    verify_lens_pixels(device, resources, source_view, extent);
}

fn verify_lens_pixels<D>(
    device: &mut D,
    resources: &RendererResources,
    source: TextureViewId,
    extent: Extent2d,
) where
    D: ResourceDevice + PresentationDevice + TextureTransferDevice,
{
    let (target, view) = color_target(device, extent);
    let buffers = resources.frame_resources[0].buffers;
    let set = device
        .create_bind_group(&BindGroupDescriptor {
            label: Some("backdrop lens pixel test".into()),
            layout: resources.backdrop_blur_bind_group_layout,
            entries: backdrop_blur_resource_bindings(&buffers, source, resources.atlas_sampler),
        })
        .expect("lens composite bindings");
    let mut blur = test_backdrop_blur(None, 1.0);
    blur.bounds = bounds(point(px(4.0), px(4.0)), size(px(8.0), px(8.0))).scale(1.0);
    blur.content_mask = crate::ContentMask::new(blur.bounds);
    blur.corner_radii = crate::Corners::all(crate::ScaledPixels(1.0));
    blur.radius = crate::ScaledPixels(0.0);
    let target_size = DrawableSize {
        width: 16,
        height: 16,
    };
    let mut render = |lens| {
        blur.lens = lens;
        let mut bytes = Vec::new();
        write_backdrop_blur(&mut bytes, &blur, target_size);
        device
            .write_buffer(buffers.backdrop_blur_buffer, 0, &bytes)
            .expect("lens record upload");
        primitives::draw(
            device,
            resources,
            view,
            resources.pipelines.opaque.backdrop_blurs,
            set,
        );
        device.read_texture(target).expect("lens readback")
    };
    let plain = render([0.0; 4]);
    let lens = render([4.0, 0.5, 0.0, 0.0]);
    let hovered = render([4.0, 0.5, 0.0, 1.0]);
    let pixel = primitives::pixel;
    assert_eq!(pixel(&plain, 4, 8)[2], 0);
    assert!(
        pixel(&lens, 4, 8)[2] > 100,
        "the left edge refracts the red patch"
    );
    assert!(
        pixel(&lens, 4, 8)[0] <= 1,
        "the side is not a specular highlight"
    );
    assert!(pixel(&hovered, 8, 4)[0] > pixel(&lens, 8, 4)[0] + 15);
    assert_eq!(pixel(&hovered, 8, 8), pixel(&plain, 8, 8));
    assert_eq!(pixel(&hovered, 0, 0), pixel(&plain, 0, 0));
    println!("production backdrop lens: refraction, pointer highlight and clipping verified");
}
