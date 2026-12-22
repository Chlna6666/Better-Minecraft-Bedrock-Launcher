//! Compare a real ordinary-view splice with a complete rebuild of the same view state.
use super::*;
use crate::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, TestAppContext,
};
use std::{cell::Cell, rc::Rc, sync::Arc};

struct Leaf {
    blue: bool,
}

impl Render for Leaf {
    fn render(&mut self, _: &mut crate::Window, _: &mut Context<Self>) -> impl IntoElement {
        crate::div()
            .absolute()
            .left(crate::px(8.))
            .top(crate::px(8.))
            .size(crate::px(16.))
            .bg(crate::rgb(if self.blue { 0x0000ff } else { 0xff0000 }))
    }
}

struct Root {
    leaf: Entity<Leaf>,
    renders: Rc<Cell<usize>>,
    backdrop: bool,
}

impl Render for Root {
    fn render(&mut self, _: &mut crate::Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        let blur = || {
            crate::div()
                .absolute()
                .left(crate::px(6.))
                .top(crate::px(6.))
                .size(crate::px(20.))
                .background_blur(crate::px(2.))
        };
        let mut root = crate::div().relative().size_full().bg(crate::rgb(0x00ff00));
        if self.backdrop {
            root = root.child(blur()).child(self.leaf.clone()).child(blur());
        } else {
            // Cross the production retained-root threshold with actual static siblings.
            for index in 0..384 {
                root = root.child(
                    crate::div()
                        .absolute()
                        .left(crate::px((index % 32) as f32))
                        .top(crate::px((index / 32) as f32))
                        .size(crate::px(1.))
                        .bg(crate::rgb(0x00ff00)),
                );
            }
            root = root.child(self.leaf.clone());
        }
        root.child(
            crate::div()
                .absolute()
                .size(crate::px(4.))
                .bg(crate::rgb(0xffff00)),
        )
    }
}

#[gpui::test]
#[cfg(feature = "nova-gfx-dx11")]
#[ignore = "requires Windows hardware D3D11"]
fn dx11_plain_leaf_splice_matches_full_rebuild(cx: &mut TestAppContext) {
    verify(cx, RendererBackend::NovaDx11);
}
#[gpui::test]
#[cfg(feature = "nova-gfx-dx12")]
#[ignore = "requires Windows hardware D3D12"]
fn dx12_plain_leaf_splice_matches_full_rebuild(cx: &mut TestAppContext) {
    verify(cx, RendererBackend::NovaDx12);
}
#[gpui::test]
#[cfg(feature = "nova-gfx-vulkan")]
#[ignore = "requires Windows hardware Vulkan"]
fn vulkan_plain_leaf_splice_matches_full_rebuild(cx: &mut TestAppContext) {
    verify(cx, RendererBackend::NovaVulkan);
}
#[gpui::test]
#[cfg(feature = "nova-gfx-opengl")]
#[ignore = "requires Windows hardware OpenGL 4.5"]
fn opengl_plain_leaf_splice_matches_full_rebuild(cx: &mut TestAppContext) {
    verify(cx, RendererBackend::NovaOpenGl);
}

fn pixels(
    renderer: &mut NovaRenderer,
    scene: Arc<crate::window::Paint>,
    target: (TextureId, TextureViewId),
    local_damage: Option<crate::Bounds<crate::ScaledPixels>>,
    blur_damage: crate::BackdropBlurDamagePlan,
) -> Vec<u8> {
    let mut damage = crate::DirtyRegion::empty();
    let extent = renderer.current_size;
    if let Some(bounds) = local_damage {
        damage.push(bounds);
    } else {
        damage.mark_full(crate::bounds(
            crate::point(crate::ScaledPixels(0.), crate::ScaledPixels(0.)),
            crate::size(crate::ScaledPixels(extent.width as f32), crate::ScaledPixels(extent.height as f32)),
        ));
    }
    let mut packet = crate::PresentationPacket::new(
        scene,
        [],
        [],
        std::time::Instant::now(),
        damage,
        blur_damage,
        crate::PartialPresentMode::FullRedraw,
    );
    packet.force_full_backdrop_blur_refresh = local_damage.is_none();
    assert!(
        renderer
            .present_framebuffer_only(packet)
            .expect("present real view scene")
    );
    device!(renderer, device, {
        device
            .render_to_textures(&[RenderPassCommands {
                color_attachments: std::slice::from_ref(&target.1),
                render_pass: renderer.render_pass,
                commands: renderer.command_scratch.commands(),
                color_load_op: LoadOp::Clear(clear_color()),
                clear_region: None,
                depth_attachment: Some(DepthAttachment {
                    target: renderer.depth_texture_view,
                    depth_load_op: LoadOp::Clear(1.),
                    stencil_load_op: None,
                }),
                viewport: None,
                resolve_target: None,
            }])
            .expect("draw real view scene");
        let readback = device.read_texture(target.0).expect("read real view scene");
        readback
            .bytes
            .chunks_exact(readback.bytes_per_row as usize)
            .take(extent.height as usize)
            .flat_map(|row| row[..extent.width as usize * 4].iter().copied())
            .collect()
    })
}

fn verify(cx: &mut TestAppContext, backend: RendererBackend) {
    verify_case(cx, backend, true);
    verify_case(cx, backend, false);
}

fn verify_case(cx: &mut TestAppContext, backend: RendererBackend, backdrop: bool) {
    let renders = Rc::new(Cell::new(0));
    let leaf = cx.new(|_| Leaf { blue: false });
    let (_, visual) = cx.add_window_view(|_, _| Root {
        leaf: leaf.clone(),
        renders: renders.clone(),
        backdrop,
    });
    visual.simulate_scale_factor_change(1.0);
    visual.simulate_resize(crate::size(crate::px(32.), crate::px(32.)));
    let before = visual.update(|window, cx| {
        window.draw(cx).clear();
        window.rendered_frame.published_paint()
    });
    let baseline = renders.get();
    leaf.update(visual, |leaf, cx| {
        leaf.blue = true;
        cx.notify();
    });
    let after = visual.update(|window, cx| {
        window.draw(cx).clear();
        window.rendered_frame.published_paint()
    });
    assert_eq!(
        renders.get(),
        baseline,
        "ordinary leaf update must skip root Render"
    );
    let reference = visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear();
        window.rendered_frame.published_paint()
    });
    assert_ne!(before.revision, after.revision);
    let leaf_bounds = after
        .quads
        .iter()
        .find(|quad| quad.background.solid == crate::rgb(0x0000ff))
        .expect("changed leaf quad")
        .bounds;
    let blur_damage = crate::paint::compute_backdrop_blur_damage(&after, &before, &[], &[]);
    if backdrop {
        assert!(blur_damage.refresh_required());
    }
    let window = native_window::Window::renderer_fixture();
    // Match the TestApp's committed physical extent before creating the swapchain.
    window.resize(32, 32);
    let mut renderer = NovaRenderer::with_atlas(
        &window,
        backend,
        &RendererOptions::default(),
        GpuSubmissionMode::Deferred,
        crate::size(DevicePixels(32), DevicePixels(32)),
        false,
        NovaRendererAtlas::new(),
    )
    .expect("native renderer");
    let target = super::target(&renderer);
    // Let rotating frame slots and the initial interactive-quality window settle.
    while renderer.swapchain_warmup_frames > 0 {
        pixels(
            &mut renderer,
            before.clone(),
            target,
            None,
            Default::default(),
        );
    }
    // The first steady-quality frame may replace filter targets.
    pixels(
        &mut renderer,
        before.clone(),
        target,
        None,
        Default::default(),
    );
    let before_pixels = pixels(&mut renderer, before, target, None, Default::default());
    let after_pixels = pixels(&mut renderer, after, target, Some(leaf_bounds), blur_damage);
    if !backdrop {
        let root = renderer
            .frame_upload
            .root_color
            .map(|root| root.index)
            .expect("retained root");
        let layers = renderer.prepare_color_layers(&[root], false);
        assert!(!layers.is_empty(), "local root source refresh must execute");
        for layer in layers {
            assert!(layer.preserve_retained_source);
            for step in layer
                .source_groups
                .iter()
                .flat_map(|group| &group.source_steps)
            {
                let scissor = step
                    .scissor()
                    .expect("retained root source must be clipped");
                assert!(scissor.width < 32 && scissor.height < 32);
            }
        }
    }
    let reference_pixels = pixels(&mut renderer, reference, target, None, Default::default());
    assert_ne!(
        before_pixels, after_pixels,
        "changed leaf must reach the GPU"
    );
    assert_eq!(
        after_pixels, reference_pixels,
        "splice must preserve blur barriers and retained static pixels"
    );
    assert_eq!(&before_pixels[..4], &after_pixels[..4]);
    renderer
        .wait_pending_submissions()
        .expect("complete presentation");
    device!(renderer, device, {
        device
            .destroy_texture_view(target.1)
            .expect("destroy readback view");
        device
            .destroy_texture(target.0)
            .expect("destroy readback texture");
    });
    renderer.destroy();
}

macro_rules! composite_backdrop_case {
    ($name:ident, $feature:literal, $backend:ident) => {
        #[test]
        #[cfg(feature = $feature)]
        #[ignore = "requires Windows native GPU"]
        fn $name() {
            verify_composite_backdrop(RendererBackend::$backend);
        }
    };
}
composite_backdrop_case!(dx11_composite_backdrop_reuses_own_filter, "nova-gfx-dx11", NovaDx11);
composite_backdrop_case!(dx12_composite_backdrop_reuses_own_filter, "nova-gfx-dx12", NovaDx12);
composite_backdrop_case!(vulkan_composite_backdrop_reuses_own_filter, "nova-gfx-vulkan", NovaVulkan);
composite_backdrop_case!(opengl_composite_backdrop_reuses_own_filter, "nova-gfx-opengl", NovaOpenGl);

fn composite_backdrop_bounds(x: f32, y: f32, width: f32, height: f32) -> crate::Bounds<crate::ScaledPixels> {
    use crate::ScaledPixels as P;
    crate::bounds(crate::point(P(x), P(y)), crate::size(P(width), P(height)))
}

fn composite_backdrop_scene(changed: Option<usize>, width: i32, height: i32, downsample: u8) -> Arc<crate::window::Paint> {
    use crate::{ContentMask, ScaledPixels as P};
    let viewport = composite_backdrop_bounds(0., 0., width as f32, height as f32);
    let mut painter = crate::scene::Painter::default();
    let solid = |rect: crate::Bounds<P>, color: u32| crate::Quad {
        bounds: rect,
        background: crate::rgb(color).into(),
        content_mask: ContentMask::new(viewport),
        ..Default::default()
    };
    painter.insert_primitive(solid(viewport, 0x315b91));
    painter.insert_primitive(solid(composite_backdrop_bounds(3., 2., 14., 23.), 0xe1b938));
    for index in 0..4 {
        let moved = changed == Some(index);
        painter.insert_primitive(crate::PaintBackdropBlur {
            order: 0,
            animation_id: None,
            bounds: composite_backdrop_bounds(3. + index as f32, 4., 23., 24.),
            content_mask: ContentMask::new(viewport),
            corner_radii: Default::default(),
            radius: P(2.5),
            downsample,
            levels: 2,
            saturation: if moved { 0.42 } else { 1. },
            opacity: if moved { 0.57 } else { 0.91 },
            tint: moved.then(|| crate::hsla(0.37, 0.65, 0.51, 0.55)),
            lens: if index == 3 { [2.4, 0.34, 0.63, 0.72] } else { [0.; 4] },
            recompute_overlap: true,
        });
        // Ensure a real painter barrier between layers, with a distinguishable pixel source.
        painter.insert_primitive(solid(composite_backdrop_bounds(8. + index as f32, 5., 5., 21.), 0x282338));
    }
    painter.insert_primitive(solid(
        composite_backdrop_bounds(12., 8., 7., 13.),
        if changed == Some(4) { 0x50fc84 } else { 0xf34cb1 },
    ));
    painter.finish();
    let mut scene = painter.into_scene();
    scene.revision = 1 + changed.map_or(0, |index| index as u64 + 1);
    Arc::new(crate::window::Paint::new(scene, Default::default()))
}

fn verify_composite_backdrop(backend: RendererBackend) {
    verify_composite_extent(backend, 32, 32, 2);
    verify_composite_extent(backend, 37, 35, 3);
}

fn verify_composite_extent(backend: RendererBackend, width: i32, height: i32, downsample: u8) {
    let window = native_window::Window::renderer_fixture();
    window.resize(width as u32, height as u32);
    let mut renderer = NovaRenderer::with_atlas(
        &window,
        backend,
        &RendererOptions::default(),
        GpuSubmissionMode::Deferred,
        crate::size(DevicePixels(width), DevicePixels(height)),
        false,
        NovaRendererAtlas::new(),
    ).expect("native filter renderer");
    let target = super::target(&renderer);
    let viewport = composite_backdrop_bounds(0., 0., width as f32, height as f32);
    let before = composite_backdrop_scene(None, width, height, downsample);
    while renderer.swapchain_warmup_frames > 0 {
        pixels(&mut renderer, before.clone(), target, None, Default::default());
    }
    let orders: Vec<_> = crate::paint::backdrop_blur_operations(before.scene.paint_operations.all())
        .map(|(_, blur)| blur.order)
        .collect();
    assert_eq!(orders.len(), 4);
    assert!(orders.windows(2).all(|pair| pair[0] < pair[1]));

    let tightened = pixels(&mut renderer, before.clone(), target, None, Default::default());
    let tightened_pixels = crate::snapshot().backdrop_blur_level_pixels;
    let legacy = crate::platform::nova::renderer::commands::with_filter_reference_full_output(|| {
        pixels(&mut renderer, before.clone(), target, None, Default::default())
    });
    let legacy_pixels = crate::snapshot().backdrop_blur_level_pixels;
    assert_eq!(tightened, legacy, "clipping unsampled pixels must preserve final RGBA");
    assert_eq!(tightened_pixels[0], legacy_pixels[0], "the horizontal input is retained");
    assert!(tightened_pixels[1] < legacy_pixels[1], "the vertical filter must sample fewer pixels");

    for (changed, must_resample_upper) in [(3, false), (0, true), (4, false)] {
        let initial = pixels(&mut renderer, before.clone(), target, None, Default::default());
        let initial_work = crate::snapshot().backdrop_blur_target_pixels;
        assert!(initial_work > 0);
        let physical_chain = |r: &NovaRenderer| {
            let targets = r.filters.targets.as_ref().unwrap();
            targets.horizontal.iter().map(|ping| ping.target.texture)
                .chain(targets.variants.iter().map(|variant| variant.output.texture))
                .collect::<Vec<_>>()
        };
        let old_chain = physical_chain(&renderer);
        let after = composite_backdrop_scene(Some(changed), width, height, downsample);
        let plan = crate::paint::compute_backdrop_blur_damage(&after, &before, &[], &[]);
        for (index, order) in orders.iter().copied().enumerate() {
            let (full, mut damage) = plan.order_source_damage(order, order);
            assert_eq!(full || damage.next().is_some(), must_resample_upper && index > 0);
        }
        let actual = pixels(&mut renderer, after.clone(), target, Some(viewport), plan);
        let filtered = crate::snapshot().backdrop_blur_target_pixels;
        assert_eq!(filtered > 0, must_resample_upper);
        assert!(filtered < initial_work, "unchanged lower samples must not run again");
        assert_eq!(physical_chain(&renderer), old_chain, "existing GPU textures must be reused");
        let expected = crate::platform::nova::renderer::commands::with_filter_reference_full_output(|| {
            pixels(&mut renderer, after, target, None, Default::default())
        });
        assert_ne!(actual, initial, "the visible composite must really change");
        assert_eq!(actual, expected, "retained Gaussian pixels must match full filtering");
        eprintln!("composite_backdrop backend={} size={width}x{height} downsample={downsample} changed={changed} filter_pixels={filtered}/{initial_work} vertical_pixels={}/{} pixels_equal=true", renderer.backend_info.label(), tightened_pixels[1], legacy_pixels[1]);
    }
    renderer.wait_pending_submissions().expect("retire native readbacks");
    device!(renderer, device, {
        device.destroy_texture_view(target.1).expect("destroy test view");
        device.destroy_texture(target.0).expect("destroy test texture");
    });
    renderer.destroy();
}

macro_rules! shared_ping_native_case {
    ($name:ident, $feature:literal, $backend:ident) => {
        #[test]
        #[cfg(feature = $feature)]
        #[ignore = "requires Windows native GPU"]
        fn $name() {
            verify_poisoned_shared_ping(RendererBackend::$backend);
        }
    };
}
shared_ping_native_case!(dx11_shared_ping_poison_and_partial, "nova-gfx-dx11", NovaDx11);
shared_ping_native_case!(dx12_shared_ping_poison_and_partial, "nova-gfx-dx12", NovaDx12);
shared_ping_native_case!(vulkan_shared_ping_poison_and_partial, "nova-gfx-vulkan", NovaVulkan);
shared_ping_native_case!(opengl_shared_ping_poison_and_partial, "nova-gfx-opengl", NovaOpenGl);

fn shared_ping_scene(
    extent: (i32, i32),
    factor: u8,
    phase: usize,
    dot: (f32, f32),
) -> Arc<crate::window::Paint> {
    use crate::{ContentMask, ScaledPixels as P};
    let viewport = composite_backdrop_bounds(0., 0., extent.0 as f32, extent.1 as f32);
    let mut painter = crate::scene::Painter::default();
    let solid = |rect: crate::Bounds<P>, color: u32| crate::Quad {
        bounds: rect,
        background: crate::rgb(color).into(),
        content_mask: ContentMask::new(viewport),
        ..Default::default()
    };
    painter.insert_primitive(solid(viewport, 0x6a6fb7));
    painter.insert_primitive(solid(composite_backdrop_bounds(17., 16., 46., 41.), 0xdce34b));
    painter.insert_primitive(solid(composite_backdrop_bounds(dot.0, dot.1, 3., 4.), 0xa72d31));
    for index in 0..4 {
        painter.insert_primitive(crate::PaintBackdropBlur {
            order: 0,
            animation_id: None,
            bounds: composite_backdrop_bounds(3. + 3. * index as f32, 5. + index as f32, 73., 56.),
            content_mask: ContentMask::new(viewport),
            corner_radii: Default::default(),
            radius: P(2. + index as f32 * 0.4),
            downsample: factor,
            levels: 2,
            saturation: 0.8 + index as f32 * 0.1,
            opacity: 0.84,
            tint: Some(crate::hsla(index as f32 * 0.21, 0.7, 0.42, 0.22)),
            lens: if index == 3 { [1.7, 0.33, 0.61, 0.5] } else { [0.; 4] },
            recompute_overlap: true,
        });
        painter.insert_primitive(solid(
            composite_backdrop_bounds(21. + index as f32 * 8., 11., 5., 53.),
            [0x9c233f, 0x60fae5, 0xd59f51, 0x282338][index],
        ));
    }
    painter.finish();
    let mut scene = painter.into_scene();
    scene.revision = phase as u64 + 1;
    Arc::new(crate::window::Paint::new(scene, Default::default()))
}

fn shared_ping_sequence(
    backend: RendererBackend,
    extent: (i32, i32),
    factor: u8,
    shared: bool,
) -> (u64, usize, Vec<Vec<u8>>) {
    use gfx_core::ClearColor;
    let window = native_window::Window::renderer_fixture();
    window.resize(extent.0 as u32, extent.1 as u32);
    let mut renderer = NovaRenderer::with_atlas(
        &window, backend, &RendererOptions::default(), GpuSubmissionMode::Deferred,
        crate::size(DevicePixels(extent.0), DevicePixels(extent.1)),
        false, NovaRendererAtlas::new(),
    ).expect("native multi-backdrop renderer");
    let target = super::target(&renderer);
    let dirty = composite_backdrop_bounds(0., 0., extent.0 as f32, extent.1 as f32);
    let points = [(35., 29.), (36., 29.), (35., 31.), (37., 32.), (14., 8.), (16., 10.), (37., 32.)];
    let mut scene = shared_ping_scene(extent, factor, 0, points[0]);
    while renderer.swapchain_warmup_frames > 0 {
        pixels(&mut renderer, scene.clone(), target, None, Default::default());
    }
    let mut frames = vec![pixels(&mut renderer, scene.clone(), target, None, Default::default())];
    let resident = renderer.filters.targets.as_ref().expect("resident targets");
    assert_eq!(resident.variants.len(), 4);
    assert_eq!(resident.horizontal.len(), if shared { 1 } else { 4 });
    let bytes = resident.byte_size();
    let h = resident.horizontal[0].target.texture_view;
    let full = crate::snapshot().backdrop_blur_target_pixels;
    let mut partial = 0;
    for (phase, point) in points.into_iter().enumerate().skip(1) {
        if shared {
            // Make any read of another filter's unwritten H pixels obvious.
            // The output/V textures are untouched, as they are in real frames.
            device!(renderer, device, {
                device.render_to_textures(&[RenderPassCommands {
                    color_attachments: std::slice::from_ref(&h),
                    render_pass: renderer.pipelines.filter_render_pass,
                    commands: &[],
                    color_load_op: LoadOp::Clear(ClearColor {
                        red: 1., green: 0., blue: 1., alpha: 1.,
                    }),
                    clear_region: None,
                    depth_attachment: None,
                    viewport: None,
                    resolve_target: None,
                }]).expect("poison shared H attachment");
            });
        }
        let next = shared_ping_scene(extent, factor, phase, point);
        let plan = crate::paint::compute_backdrop_blur_damage(&next, &scene, &[], &[]);
        frames.push(pixels(&mut renderer, next.clone(), target, Some(dirty), plan));
        let work = crate::snapshot().backdrop_blur_target_pixels;
        partial += usize::from(work > 0 && work < full);
        scene = next;
    }
    assert!(frames.windows(2).any(|pair| pair[0] != pair[1]));
    renderer.wait_pending_submissions().expect("retire ping test");
    device!(renderer, device, {
        device.destroy_texture_view(target.1).expect("destroy ping test readback view");
        device.destroy_texture(target.0).expect("destroy ping test readback texture");
    });
    renderer.destroy();
    (bytes, partial, frames)
}

fn verify_poisoned_shared_ping(backend: RendererBackend) {
    for (extent, factor) in [((96, 74), 2), ((97, 75), 3)] {
        let (old_bytes, _, expected) = crate::platform::nova::targets::with_filter_reference_dedicated_horizontal(|| {
            shared_ping_sequence(backend, extent, factor, false)
        });
        let (new_bytes, partial, actual) = shared_ping_sequence(backend, extent, factor, true);
        let saved = 3 * u64::from((extent.0 as u32).div_ceil(factor.into())) * extent.1 as u64 * 4;
        assert_eq!(old_bytes - new_bytes, saved);
        assert!(partial >= 2, "the ping reference must exercise true partial updates");
        for (phase, (actual, expected)) in actual.iter().zip(&expected).enumerate() {
            assert!(actual == expected, "poisoned ping mismatch {backend:?}, extent {extent:?}, phase {phase}");
        }
        eprintln!("shared_ping_native backend={backend:?} extent={extent:?} factor={factor} bytes={old_bytes}->{new_bytes} partial={partial} pixels_equal=true");
    }
}
