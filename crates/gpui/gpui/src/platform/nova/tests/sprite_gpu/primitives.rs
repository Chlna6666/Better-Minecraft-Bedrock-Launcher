use super::*;

pub(super) fn verify_pixels<D>(
    device: &mut D,
    resources: &RendererResources,
    target: TextureId,
    view: TextureViewId,
) where
    D: ResourceDevice + PresentationDevice + TextureTransferDevice,
{
    let bounds = bounds(point(px(2.0), px(2.0)), size(px(12.0), px(12.0))).scale(1.0);
    let content_mask = crate::ContentMask {
        bounds,
        corner_bounds: bounds,
        ..Default::default()
    };
    let frame = resources.frame_resources[0];
    let pipelines = resources.pipelines.opaque;
    let mut bytes = Vec::new();
    write_quad(
        &mut bytes,
        &Quad {
            bounds,
            content_mask,
            background: crate::rgb(0xff0000).into(),
            corner_radii: crate::Corners::all(crate::ScaledPixels(4.0)),
            ..Default::default()
        },
    );
    device
        .write_buffer(frame.buffers.quad_buffer, 0, &bytes)
        .expect("rounded quad upload");
    draw(
        device,
        resources,
        view,
        pipelines.quads,
        frame.bind_groups.quad_bind_group,
    );
    let pixels = device.read_texture(target).expect("quad readback");
    assert_eq!(pixel(&pixels, 8, 8), [0, 0, 255, 255], "quad interior");
    assert_eq!(pixel(&pixels, 2, 2), [0, 0, 0, 255], "rounded corner");
    bytes.clear();
    write_shadow(
        &mut bytes,
        &Shadow {
            order: 0,
            blur_radius: crate::ScaledPixels(2.0),
            animation_id: None,
            bounds,
            content_mask,
            corner_radii: Default::default(),
            color: crate::rgb(0xff0000).into(),
        },
    );
    device
        .write_buffer(frame.buffers.shadow_buffer, 0, &bytes)
        .expect("shadow upload");
    draw(
        device,
        resources,
        view,
        pipelines.shadows,
        frame.bind_groups.shadow_bind_group,
    );
    let pixels = device.read_texture(target).expect("shadow readback");
    assert!(pixel(&pixels, 8, 8)[2] > 200, "shadow center");
    assert_eq!(pixel(&pixels, 0, 0), [0, 0, 0, 255], "shadow content mask");
    bytes.clear();
    write_underline(
        &mut bytes,
        &Underline {
            order: 0,
            pad: 0,
            animation_id: None,
            bounds,
            content_mask,
            color: crate::rgb(0xff0000).into(),
            thickness: crate::ScaledPixels(12.0),
            wavy: 0,
        },
    );
    device
        .write_buffer(frame.buffers.underline_buffer, 0, &bytes)
        .expect("underline upload");
    draw(
        device,
        resources,
        view,
        pipelines.underlines,
        frame.bind_groups.underline_bind_group,
    );
    let pixels = device.read_texture(target).expect("underline readback");
    assert_eq!(pixel(&pixels, 8, 8), [0, 0, 255, 255], "underline interior");
    assert_eq!(pixel(&pixels, 0, 0), [0, 0, 0, 255], "underline clipping");
    println!("production rounded quad, shadow, underline and clipping: native pixels verified");
}

/// Exercise the clipped vertex path through both production quad pipelines on every backend.
pub(super) fn verify_quad_clipping<D>(
    device: &mut D,
    resources: &RendererResources,
    target: TextureId,
    view: TextureViewId,
) where
    D: ResourceDevice + PresentationDevice + TextureTransferDevice,
{
    let frame = resources.frame_resources[0];
    let pipelines = resources.pipelines.opaque;
    let quad_bounds = bounds(point(px(0.), px(0.)), size(px(16.), px(16.))).scale(1.);
    for pipeline in [pipelines.solid_quads, pipelines.quads] {
        for (mask_x, color, interior) in [
            (4.25, crate::rgb(0xff0000), [0, 0, 255, 255]),
            (4.25, crate::rgba(0xff000080), [0, 0, 128, 255]),
            (20., crate::rgb(0xff0000), [0, 0, 255, 255]),
        ] {
            let mask = bounds(point(px(mask_x), px(4.25)), size(px(7.5), px(7.5))).scale(1.);
            let mut bytes = Vec::new();
            write_quad(
                &mut bytes,
                &Quad {
                    bounds: quad_bounds,
                    content_mask: crate::ContentMask::new(mask),
                    background: color.into(),
                    ..Default::default()
                },
            );
            device
                .write_buffer(frame.buffers.quad_buffer, 0, &bytes)
                .expect("clipped quad upload");
            draw(
                device,
                resources,
                view,
                pipeline,
                frame.bind_groups.quad_bind_group,
            );
            let pixels = device.read_texture(target).expect("clipped quad readback");
            for y in 0..16 {
                for x in 0..16 {
                    let visible = mask_x < 16. && (4..12).contains(&x) && (4..12).contains(&y);
                    assert_eq!(
                        pixel(&pixels, x, y),
                        if visible { interior } else { [0, 0, 0, 255] },
                        "quad mask at ({x}, {y})"
                    );
                }
            }
        }
    }
}

pub(super) fn draw<D: PresentationDevice>(
    device: &mut D,
    resources: &RendererResources,
    view: TextureViewId,
    pipeline: RenderPipelineId,
    set: BindGroupId,
) {
    device
        .render_to_textures(&[RenderPassCommands {
            color_attachments: std::slice::from_ref(&view),
            render_pass: resources.render_pass,
            commands: &[RenderCommand::Draw(DrawCommand {
                pipeline,
                bind_groups: bind_group_list([set]),
                vertex_count: 4,
                instance_count: 1,
                first_vertex: 0,
                first_instance: 0,
                scissor: None,
            })],
            color_load_op: LoadOp::Clear(ClearColor {
                red: 0.0,
                green: 0.0,
                blue: 0.0,
                alpha: 1.0,
            }),
            clear_region: None,
            depth_attachment: Some(DepthAttachment {
                target: resources.depth_texture_view,
                depth_load_op: LoadOp::Clear(1.0),
                stencil_load_op: None,
            }),
            viewport: None,
            resolve_target: None,
        }])
        .expect("production primitive draw");
}

pub(super) fn pixel(pixels: &gfx_core::TextureReadback, x: usize, y: usize) -> [u8; 4] {
    pixels.bytes
        [y * pixels.bytes_per_row as usize + x * 4..y * pixels.bytes_per_row as usize + x * 4 + 4]
        .try_into()
        .expect("BGRA pixel")
}
