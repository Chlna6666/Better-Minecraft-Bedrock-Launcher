use super::*;

pub(super) fn verify_pixels<D>(
    device: &mut D,
    resources: &RendererResources,
    target: TextureId,
    view: TextureViewId,
) where
    D: ResourceDevice + PipelineDevice + PresentationDevice + TextureTransferDevice,
{
    let frame = resources.frame_resources[0];
    let mask = create_path_mask_target(
        device,
        "path pixel gate",
        PathMaskTargetDescriptor {
            size: Extent2d::new(16, 16).expect("extent"),
            format: Format::Bgra8Unorm,
            bind_group_layout: resources.path_bind_group_layout,
            frame_buffers: vec![frame.buffers],
            sampler: resources.atlas_sampler,
        },
    )
    .expect("path mask");
    let bounds = bounds(point(px(0.0), px(0.0)), size(px(16.0), px(16.0))).scale(1.0);
    let content_mask = crate::ContentMask {
        bounds,
        corner_bounds: bounds,
        ..Default::default()
    };
    let vertices = [(2.0, 2.0), (14.0, 2.0), (2.0, 14.0)].map(|(x, y)| {
        crate::PathVertex_ScaledPixels {
            xy_position: point(crate::ScaledPixels(x), crate::ScaledPixels(y)),
            st_position: point(0.0, 0.0),
        }
    });
    let mut bytes = Vec::new();
    let mut paint = Vec::new();
    for color in [0x00ff00, 0xff0000] {
        paint.clear();
        write_path_rasterization_paint(&mut paint, &crate::rgb(color).into(), &content_mask);
        write_path_rasterization_vertices(&mut bytes, &vertices, &paint);
    }
    device
        .write_buffer(frame.buffers.path_rasterization_vertex_buffer, 0, &bytes)
        .expect("path vertices");
    draw(
        device,
        resources,
        mask.texture_view,
        DrawCommand {
            pipeline: resources.pipelines.path_rasterization,
            bind_groups: bind_group_list([frame.bind_groups.path_rasterization_bind_group]),
            vertex_count: 3,
            instance_count: 1,
            first_vertex: 3,
            first_instance: 0,
            scissor: None,
        },
        0.0,
    );
    bytes.clear();
    write_path_sprite(&mut bytes, &bounds);
    device
        .write_buffer(frame.buffers.path_sprite_buffer, 0, &bytes)
        .expect("path sprite");
    draw(
        device,
        resources,
        view,
        DrawCommand {
            pipeline: resources.pipelines.paths,
            bind_groups: bind_group_list([mask.bind_groups[0]]),
            vertex_count: 4,
            instance_count: 1,
            first_vertex: 0,
            first_instance: 0,
            scissor: None,
        },
        1.0,
    );
    let pixels = device.read_texture(target).expect("path readback");
    assert_eq!(
        primitives::pixel(&pixels, 4, 4),
        [0, 0, 255, 255],
        "path fill"
    );
    assert_eq!(
        primitives::pixel(&pixels, 12, 12),
        [0, 0, 0, 255],
        "path exterior"
    );
    println!("production path rasterization and composition: native pixels verified");
}

fn draw<D: PresentationDevice>(
    device: &mut D,
    resources: &RendererResources,
    view: TextureViewId,
    step: DrawCommand,
    alpha: f32,
) {
    device
        .render_to_textures(&[RenderPassCommands {
            color_attachments: std::slice::from_ref(&view),
            render_pass: resources.render_pass,
            commands: &[RenderCommand::Draw(step)],
            color_load_op: LoadOp::Clear(ClearColor {
                red: 0.0,
                green: 0.0,
                blue: 0.0,
                alpha,
            }),
            clear_region: None,
            depth_attachment: None,
            viewport: None,
            resolve_target: None,
        }])
        .expect("path draw");
}
