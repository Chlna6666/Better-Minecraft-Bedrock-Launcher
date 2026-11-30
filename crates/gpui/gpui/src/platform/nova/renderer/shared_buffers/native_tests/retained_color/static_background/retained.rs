//! Native Scene replay retains static source pixels across UI commits.
use super::*;

fn page(
    previous: Option<(&crate::scene::Painter, &crate::window::Paint)>,
    background: crate::Rgba,
    revision: u64,
) -> (Arc<crate::window::Paint>, crate::scene::Painter) {
    let viewport = bounds(0., 0., SIDE as f32, SIDE as f32);
    let mut paint = crate::scene::Painter::default();
    if let Some((builder, previous)) = previous {
        assert!(paint.replay_with_ordering(0..128, &previous.scene, [], Some(builder)));
    } else {
        for _ in 0..128 {
            paint.insert_primitive(quad(viewport, background));
        }
    }
    paint.insert_animated_primitive(
        quad(
            bounds(20., 20., 16., 16.),
            crate::rgb(if revision == 101 { 0xff0000 } else { 0x0000ff }),
        ),
        crate::SceneAnimationId(1),
    );
    paint.finish();
    paint.revision = revision;
    let scene = paint.take_scene();
    (Arc::new(crate::window::Paint::new_native(scene, Default::default())), paint)
}

pub(super) fn verify(renderer: &mut NovaRenderer, target: (TextureId, TextureViewId)) {
    let (first, first_builder) = page(None, crate::rgb(0x204060), 101);
    pixels(renderer, &first, target, 0., [sample(0.)], true);
    assert!(renderer.frame_upload.root_color.is_none());
    let (replayed, _) = page(Some((&first_builder, &first)), crate::rgb(0x204060), 102);
    let original_quad = first.quads.iter().next().unwrap() as *const _;
    assert_eq!(
        original_quad,
        replayed.quads.iter().next().unwrap() as *const _,
        "CPU Paint payload stays shared"
    );
    let local = pixels(renderer, &replayed, target, 0., [sample(0.8)], false);
    let metrics = crate::snapshot();
    assert_eq!(
        metrics.backdrop_blur_source_pixels, 0,
        "a new Paint revision must retain background color"
    );
    assert!(renderer.frame_upload.root_color.is_none());
    assert!(renderer.frame_upload.has_element_blurs());

    let (direct, _) = page(None, crate::rgb(0x204060), 0);
    assert_eq!(
        local,
        pixels(renderer, &direct, target, 0.8, [sample(0.8)], true),
        "a replayed source must match direct raster pixels"
    );
    pixels(renderer, &replayed, target, 0.8, [sample(0.8)], true);

    // Independently rebuilt storage with identical pixels is the same filter input.
    let (split, _) = page(None, crate::rgb(0x204060), 103);
    assert_eq!(
        local,
        pixels(renderer, &split, target, 0.8, [sample(0.8)], false)
    );
    assert_eq!(
        crate::snapshot().backdrop_blur_source_pixels,
        0
    );
    let (changed, _) = page(None, crate::rgb(0x406080), 104);
    let updated = pixels(renderer, &changed, target, 0.8, [sample(0.2)], false);
    assert!(crate::snapshot().backdrop_blur_source_pixels > 0);
    let (direct, _) = page(None, crate::rgb(0x406080), 0);
    assert_eq!(
        updated,
        pixels(renderer, &direct, target, 0.2, [sample(0.2)], true),
        "retained Source refresh matches direct raster pixels"
    );
    eprintln!(
        "native AutoStatic gate backend={} new_revision_source_pixels=0 rebuilt_source_pixels=0 changed_source_refreshed=true pixels_equal=true",
        renderer.backend_info.label()
    );
}
