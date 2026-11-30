//! Segmented sources exercise dirty complements and first-fill COW on native buffers.
use super::*;

fn quad(renderer: &NovaRenderer, right: bool, color: u32) -> Quad {
    let width = renderer.current_size.width as f32 / 2.0;
    let bounds = crate::bounds(
        crate::point(crate::px(if right { width } else { 0.0 }), crate::px(0.0)),
        crate::size(
            crate::px(width),
            crate::px(renderer.current_size.height as f32),
        ),
    )
    .scale(1.0);
    Quad {
        bounds,
        content_mask: crate::ContentMask {
            bounds,
            corner_bounds: bounds,
            ..Default::default()
        },
        background: crate::rgb(color).into(),
        ..Default::default()
    }
}

fn base_scene(renderer: &NovaRenderer) -> crate::scene::Painter {
    let mut scene = crate::scene::Painter::default();
    for (right, color) in [(false, 0xff0000), (true, 0x0000ff)] {
        let quad = quad(renderer, right, color);
        let mut child = crate::scene::Painter::default();
        for _ in 0..32 { child.insert_primitive(quad); }
        child.finish();
        scene.insert_primitive(crate::PaintBlur {
            order: 0, animation_id: None, layer_id: None,
            bounds: quad.bounds, content_mask: quad.content_mask,
            radius: crate::ScaledPixels(0.), opacity: 1.,
            content: Arc::new(child.into_scene()),
        });
    }
    scene.finish();
    scene
}

fn replay_with_gap(
    renderer: &NovaRenderer,
    base: &crate::scene::Painter,
    color: u32,
) -> crate::scene::Painter {
    let mut scene = crate::scene::Painter::default();
    for blur in base.blurs.iter() {
        scene.insert_primitive(blur.clone());
    }
    scene.insert_primitive(quad(renderer, false, color));
    scene.finish();
    for (current, old) in scene.blurs.iter().zip(base.blurs.iter()) {
        assert!(Arc::ptr_eq(&current.content, &old.content));
        assert!(std::ptr::eq(&current.content.quads[0], &old.content.quads[0]));
    }
    scene
}

fn draw_all(renderer: &NovaRenderer, view: TextureViewId, slot: usize) {
    let steps = [RenderCommand::Draw(DrawCommand {
        instance_count: (renderer.frame_upload.quads.len() / PACKED_QUAD_BYTES) as u32,
        bind_groups: bind_group_list([renderer.frame_resources[slot].bind_groups.quad_bind_group]),
        ..quad_step(renderer)
    })];
    device!(renderer, device, {
        device
            .render_to_textures(&[RenderPassCommands {
                color_attachments: std::slice::from_ref(&view),
                render_pass: renderer.render_pass,
                commands: &steps,
                color_load_op: LoadOp::Clear(clear_color()),
                clear_region: None,
                depth_attachment: Some(DepthAttachment {
                    target: renderer.depth_texture_view,
                    depth_load_op: LoadOp::Clear(1.0),
                    stencil_load_op: None,
                }),
                viewport: None,
                resolve_target: None,
            }])
            .expect("segmented draw");
    });
}

fn assert_halves(renderer: &NovaRenderer, texture: TextureId, left: [u8; 4]) {
    device!(renderer, device, {
        let readback = device.read_texture(texture).expect("segmented readback");
        let y = renderer.current_size.height as usize / 2;
        for (x, expected) in [
            (renderer.current_size.width as usize / 4, left),
            (
                renderer.current_size.width as usize * 3 / 4,
                [255, 0, 0, 255],
            ),
        ] {
            let offset = y * readback.bytes_per_row as usize + x * 4;
            assert_eq!(&readback.bytes[offset..offset + 4], &expected);
        }
    });
}

fn submit_old_slot(renderer: &mut NovaRenderer) {
    let steps = vec![RenderCommand::Draw(quad_step(renderer)); 512];
    let submission = device!(renderer, device, {
        device
            .render_and_present(&PresentFrameDescriptor {
                swapchain: renderer.swapchain,
                render_pass: renderer.render_pass,
                commands: &steps,
                color_load_op: LoadOp::Clear(clear_color()),
                depth_attachment: Some(DepthAttachment {
                    target: renderer.depth_texture_view,
                    depth_load_op: LoadOp::Clear(1.0),
                    stencil_load_op: None,
                }),
                present_region: None,
            })
            .expect("old chunk submission")
            .and_then(|frame: gfx_core::PresentedFrame| frame.submission)
            .expect("old chunk submission id")
    });
    renderer.pending_submissions.push(PendingSubmission {
        predecessors: SmallVec::new(),
        submission,
        frame_resource_index: 0,
        publication: None,
    });
}

fn verify_replay(
    renderer: &mut NovaRenderer,
    base: &crate::scene::Painter,
) -> (usize, usize) {
    let (_, first) = upload_with_quad_bytes(renderer, 0, base, &crate::window::retained::RetainedPaint::default());
    assert_eq!(renderer.frame_upload.resident_quad_spans.len(), 2);
    // First encode owns staging bytes while publishing native resident ranges.
    assert_eq!(first, 64 * PACKED_QUAD_BYTES);
    let payloads: Vec<_> = base.blurs.iter().map(|blur|
        Arc::clone(renderer.retained_upload.retained_chunks.layer_scene_encodings[&blur.content.revision].quads.as_ref().unwrap())
    ).collect();
    let green = replay_with_gap(renderer, base, 0x00ff00);
    let (_, delta) = upload_with_quad_bytes(renderer, 0, &green, &crate::window::retained::RetainedPaint::default());
    assert_eq!(delta, PACKED_QUAD_BYTES, "only the new gap uploads");
    assert_eq!(renderer.frame_upload.quads.owned_len(), PACKED_QUAD_BYTES);
    assert_eq!(
        renderer.buffer_memory_profile()[2].cpu.used_bytes,
        PACKED_QUAD_BYTES as u64
    );
    for (current, cached) in renderer.frame_upload.quads.shared_bytes().zip(&payloads) {
        assert!(
            Arc::ptr_eq(current, cached),
            "replay must borrow the cached backing"
        );
    }
    assert_eq!(
        renderer
            .frame_upload
            .retained_chunk_memory(&renderer.retained_upload.retained_chunks)
            .used_bytes,
        (64 * PACKED_QUAD_BYTES) as u64
    );
    assert_eq!(
        upload_with_quad_bytes(renderer, 1, &green, &crate::window::retained::RetainedPaint::default()).1,
        0,
        "second slot adopts identical segments"
    );
    (first, delta)
}

fn verify_cow(renderer: &mut NovaRenderer, base: &crate::scene::Painter) -> usize {
    renderer
        .activate_frame_resources(0)
        .expect("old chunk slot");
    let old = renderer.quad_buffer;
    let old_target = target(renderer);
    let new_target = target(renderer);
    draw_all(renderer, old_target.1, 0);
    assert_halves(renderer, old_target.0, [0, 255, 0, 255]);
    submit_old_slot(renderer);
    let yellow = replay_with_gap(renderer, base, 0xffff00);
    let (_, fresh) = upload_with_quad_bytes(renderer, 1, &yellow, &crate::window::retained::RetainedPaint::default());
    assert_ne!(renderer.quad_buffer, old);
    assert_eq!(
        fresh,
        65 * PACKED_QUAD_BYTES,
        "new COW buffer fills every segment and gap"
    );
    draw_all(renderer, new_target.1, 1);
    draw_all(renderer, old_target.1, 0);
    assert_halves(renderer, new_target.0, [0, 255, 255, 255]);
    assert_halves(renderer, old_target.0, [0, 255, 0, 255]);
    renderer.wait_pending_submissions().expect("chunk fence");
    renderer
        .coalesce_idle_static_buffers()
        .expect("merge chunk versions");
    assert_eq!(
        renderer.frame_resources[0].buffers.quad_buffer,
        renderer.quad_buffer
    );
    device!(renderer, device, {
        for (texture, view) in [old_target, new_target] {
            device
                .destroy_texture_view(view)
                .expect("chunk view cleanup");
            device
                .destroy_texture(texture)
                .expect("chunk texture cleanup");
        }
    });
    fresh
}

pub(super) fn verify(renderer: &mut NovaRenderer) {
    let base = base_scene(renderer);
    let (first, delta) = verify_replay(renderer, &base);
    let fresh = verify_cow(renderer, &base);
    println!(
        "native layer residency {}: stable child quads=64 owned_capacity={} B quad_upload={first}->{delta} B cow_full={fresh} B; layer backing, dirty upload, old/new pixels and COW full refill verified",
        renderer.backend_info.label(),
        renderer.frame_upload.quads.capacity()
    );
}
