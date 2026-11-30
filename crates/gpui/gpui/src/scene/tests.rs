use super::*;
use crate::{
    AtlasTextureId, AtlasTile, Bounds, ContentMask, DevicePixels, Edges, GlobalElementId, Hsla,
    ScaledPixels, bounds, point, px, size,
};
use std::{ops::Range, sync::Arc};

mod sprite_batching;

#[test]
fn retained_scene_bounds_ignore_fullscreen_paint_layer_metadata() {
    let viewport = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(972.0), ScaledPixels(600.0)),
    );
    let popup = bounds(
        point(ScaledPixels(160.0), ScaledPixels(90.0)),
        size(ScaledPixels(120.0), ScaledPixels(64.0)),
    );
    let mut scene = crate::scene::Painter::default();
    scene.push_layer(viewport);
    scene.insert_primitive(Quad {
        bounds: popup,
        content_mask: ContentMask::new(viewport),
        ..Default::default()
    });
    scene.pop_layer();

    assert_eq!(scene.bounds_for_range(0..scene.len()), Some(popup));
}

#[test]
fn isolated_blur_capture_ignores_fullscreen_nested_paint_layer() {
    let viewport = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(972.0), ScaledPixels(600.0)),
    );
    let capture = bounds(
        point(ScaledPixels(160.0), ScaledPixels(90.0)),
        size(ScaledPixels(120.0), ScaledPixels(64.0)),
    );
    let child = bounds(
        point(ScaledPixels(170.0), ScaledPixels(100.0)),
        size(ScaledPixels(40.0), ScaledPixels(20.0)),
    );
    let mut scene = crate::scene::Painter::default();
    scene.begin_blur(BlurCapture {
        animation_id: None,
        layer_id: None,
        bounds: capture,
        content_mask: ContentMask::new(viewport),
        radius: ScaledPixels(0.0),
        opacity: 1.0,
    });
    scene.push_layer(viewport);
    scene.insert_primitive(Quad {
        bounds: child,
        content_mask: ContentMask::new(viewport),
        ..Default::default()
    });
    scene.pop_layer();
    scene.end_blur();

    assert_eq!(scene.blurs.len(), 1);
    assert_eq!(scene.blurs[0].bounds, capture);
    assert_eq!(scene.bounds_for_range(0..scene.len()), Some(capture));
}

#[test]
fn scene_revision_tracks_static_commits_not_animation_samples() {
    let mut scene = crate::scene::Painter::default();
    let mut other = crate::scene::Painter::default();
    scene.finish();
    other.finish();
    let revision = scene.revision;
    assert_ne!(revision, 0);
    assert_ne!(revision, other.revision);
    scene.replace_animation_values([]);
    assert_eq!(scene.revision, revision);
    scene.insert_primitive(Quad::default());
    assert_eq!(scene.revision, 0);
    scene.finish();
    assert_ne!(scene.revision, revision);
    scene.clear();
    assert_eq!(scene.revision, 0);
}

#[test]
fn equivalent_static_scene_retains_revision_across_sampled_animation_frames() {
    let mut previous = crate::scene::Painter::default();
    let previous_id = previous.allocate_animation_id();
    previous.insert_animated_primitive(Quad::default(), previous_id);
    previous.push_animation_value(SceneAnimationValue {
        animation_id: previous_id,
        property: crate::TransitionProperty::Transform,
        progress: 0.0,
        from: [0.97, 0.0, 0.0, 0.0],
        to: [1.0, 1.0, 0.0, 0.0],
    });
    previous.finish();

    let mut current = crate::scene::Painter::default();
    let current_id = current.allocate_animation_id();
    current.insert_animated_primitive(Quad::default(), current_id);
    current.push_animation_value(SceneAnimationValue {
        animation_id: current_id,
        property: crate::TransitionProperty::Transform,
        progress: 0.5,
        from: [0.97, 0.0, 0.0, 0.0],
        to: [1.0, 1.0, 0.0, 0.0],
    });
    current.finish_against(&previous);

    assert_eq!(current.revision, previous.revision);
    assert_eq!(current.animation_values[0].progress, 0.5);
}

#[test]
fn sampled_animation_value_changes_report_primitive_damage() {
    let primitive_bounds = bounds(
        point(ScaledPixels(10.0), ScaledPixels(20.0)),
        size(ScaledPixels(30.0), ScaledPixels(40.0)),
    );
    let mut previous = crate::scene::Painter::default();
    let previous_id = previous.allocate_animation_id();
    previous.insert_animated_primitive(
        Quad {
            bounds: primitive_bounds,
            content_mask: ContentMask::new(primitive_bounds),
            ..Default::default()
        },
        previous_id,
    );
    previous.push_animation_value(SceneAnimationValue {
        animation_id: previous_id,
        property: crate::TransitionProperty::Opacity,
        progress: 0.25,
        from: [0.0; 4],
        to: [1.0, 0.0, 0.0, 0.0],
    });

    let mut current = crate::scene::Painter::default();
    let current_id = current.allocate_animation_id();
    current.insert_animated_primitive(
        Quad {
            bounds: primitive_bounds,
            content_mask: ContentMask::new(primitive_bounds),
            ..Default::default()
        },
        current_id,
    );
    current.push_animation_value(SceneAnimationValue {
        animation_id: current_id,
        property: crate::TransitionProperty::Opacity,
        progress: 0.75,
        from: [0.0; 4],
        to: [1.0, 0.0, 0.0, 0.0],
    });

    let mut damage = Vec::new();
    assert!(crate::paint::for_each_changed_bounds(
        &current,
        0..1,
        &previous,
        0..1,
        |bounds| {
            damage.push(bounds);
        }
    ));
    assert_eq!(damage, vec![primitive_bounds, primitive_bounds]);
}

#[test]
fn element_blur_capture_reserves_full_three_sigma_footprint() {
    let capture_bounds = bounds(
        point(ScaledPixels(40.0), ScaledPixels(30.0)),
        size(ScaledPixels(120.0), ScaledPixels(60.0)),
    );
    let radius = ScaledPixels(24.0);
    let mut scene = crate::scene::Painter::default();
    scene.begin_blur(BlurCapture {
        animation_id: Some(SceneAnimationId(17)),
        layer_id: None,
        bounds: capture_bounds,
        content_mask: ContentMask::new(capture_bounds),
        radius,
        opacity: 1.0,
    });
    scene.insert_primitive(Quad {
        bounds: capture_bounds,
        content_mask: ContentMask::new(capture_bounds),
        ..Default::default()
    });
    scene.end_blur();

    assert_eq!(scene.blurs.len(), 1);
    let blur = &scene.blurs[0];
    assert_eq!(blur.radius, radius);
    assert_eq!(
        blur.bounds,
        capture_bounds.dilate(blur_influence_radius(radius))
    );
}

#[test]
fn backdrop_blur_animation_refreshes_when_source_enters_region() {
    let mut scene = crate::scene::Painter::default();
    let animation_id = SceneAnimationId(1 << 31);
    let mut source = monochrome_sprite(0, MonochromeSpriteSampling::Glyph as u32);
    source.animation_id = Some(animation_id);
    source.bounds = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(10.0), ScaledPixels(10.0)),
    );
    source.content_mask.bounds = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(500.0), ScaledPixels(500.0)),
    );
    let mut blur = backdrop_blur(1);
    blur.bounds = bounds(
        point(ScaledPixels(100.0), ScaledPixels(0.0)),
        size(ScaledPixels(100.0), ScaledPixels(100.0)),
    );
    blur.content_mask.bounds = blur.bounds;
    scene.insert_primitive(source);
    scene.insert_primitive(blur);
    let value = SceneAnimationValue {
        animation_id,
        property: crate::TransitionProperty::Translation,
        progress: 0.0,
        from: [0.0; 4],
        to: [120.0, 0.0, 0.0, 0.0],
    };
    assert!(
        !crate::paint::compute_backdrop_blur_animation_damage(&scene, &[value], &[value])
            .refresh_required()
    );
    assert!(
        crate::paint::compute_backdrop_blur_animation_damage(
            &scene,
            &[value],
            &[SceneAnimationValue {
                progress: 1.0,
                ..value
            }]
        )
        .refresh_required()
    );
}

#[test]
fn backdrop_blur_animation_ignores_disjoint_translation_sweep() {
    let mut scene = crate::scene::Painter::default();
    let animation_id = SceneAnimationId(1 << 31);
    let mut source = monochrome_sprite(0, MonochromeSpriteSampling::Glyph as u32);
    source.animation_id = Some(animation_id);
    source.bounds = bounds(
        point(ScaledPixels(600.0), ScaledPixels(0.0)),
        size(ScaledPixels(40.0), ScaledPixels(40.0)),
    );
    source.content_mask.bounds = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(1000.0), ScaledPixels(1000.0)),
    );
    let mut blur = backdrop_blur(1);
    blur.bounds = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(200.0), ScaledPixels(200.0)),
    );
    blur.content_mask.bounds = blur.bounds;
    scene.insert_primitive(source);
    scene.insert_primitive(blur);
    let value = SceneAnimationValue {
        animation_id,
        property: crate::TransitionProperty::Translation,
        progress: 0.0,
        from: [0.0; 4],
        to: [20.0, 0.0, 0.0, 0.0],
    };

    let plan = crate::paint::compute_backdrop_blur_animation_damage(
        &scene,
        &[value],
        &[SceneAnimationValue {
            progress: 1.0,
            ..value
        }],
    );

    assert!(!plan.refresh_required());
}

#[test]
fn transform_after_blur_never_invalidates_that_blur() {
    let mut scene = crate::scene::Painter::default();
    scene.insert_primitive(backdrop_blur(0));
    let animation_id = SceneAnimationId(1 << 31);
    let mut animated = monochrome_sprite(1, MonochromeSpriteSampling::Glyph as u32);
    animated.animation_id = Some(animation_id);
    animated.content_mask.bounds = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(500.0), ScaledPixels(500.0)),
    );
    scene.insert_primitive(animated);
    let value = SceneAnimationValue {
        animation_id,
        property: crate::TransitionProperty::Translation,
        progress: 0.0,
        from: [0.0; 4],
        to: [20.0, 0.0, 0.0, 0.0],
    };

    let plan = crate::paint::compute_backdrop_blur_animation_damage(
        &scene,
        &[value],
        &[SceneAnimationValue {
            progress: 1.0,
            ..value
        }],
    );

    assert!(!plan.refresh_required());
}

#[test]
fn spring_translation_sweep_uses_consecutive_overshoot_samples() {
    let mut scene = crate::scene::Painter::default();
    let animation_id = SceneAnimationId(1 << 31);
    let mut source = monochrome_sprite(0, MonochromeSpriteSampling::Glyph as u32);
    source.animation_id = Some(animation_id);
    source.bounds = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(10.0), ScaledPixels(10.0)),
    );
    source.content_mask.bounds = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(500.0), ScaledPixels(500.0)),
    );
    let mut blur = backdrop_blur(1);
    blur.bounds = bounds(
        point(ScaledPixels(120.0), ScaledPixels(0.0)),
        size(ScaledPixels(30.0), ScaledPixels(30.0)),
    );
    blur.content_mask.bounds = blur.bounds;
    scene.insert_primitive(source);
    scene.insert_primitive(blur);
    let value = SceneAnimationValue {
        animation_id,
        property: crate::TransitionProperty::Translation,
        progress: 1.3,
        from: [0.0; 4],
        to: [100.0, 0.0, 0.0, 0.0],
    };

    let plan = crate::paint::compute_backdrop_blur_animation_damage(
        &scene,
        &[value],
        &[SceneAnimationValue {
            progress: 0.92,
            ..value
        }],
    );

    assert!(plan.refresh_required());
}

fn monochrome_sprite(order: DrawOrder, pad: u32) -> MonochromeSprite {
    MonochromeSprite {
        order,
        pad,
        animation_id: None,
        bounds: bounds(
            point(ScaledPixels(0.0), ScaledPixels(0.0)),
            size(ScaledPixels(1.0), ScaledPixels(1.0)),
        ),
        content_mask: ContentMask {
            bounds: bounds(
                point(ScaledPixels(0.0), ScaledPixels(0.0)),
                size(ScaledPixels(10.0), ScaledPixels(10.0)),
            ),
            ..Default::default()
        },
        color: Hsla::default().into(),
        tile: AtlasTile {
            texture_id: AtlasTextureId {
                index: 0,
                kind: crate::AtlasTextureKind::Monochrome,
            },
            tile_id: crate::TileId(0),
            padding: 1,
            bounds: bounds(
                point(DevicePixels(1), DevicePixels(1)),
                size(DevicePixels(1), DevicePixels(1)),
            ),
        },
        transformation: TransformationMatrix::unit(),
    }
}

fn backdrop_blur(order: DrawOrder) -> PaintBackdropBlur {
    let bounds = Bounds::new(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(100.0), ScaledPixels(100.0)),
    );
    PaintBackdropBlur {
        order,
        animation_id: None,
        bounds,
        content_mask: ContentMask {
            bounds,
            ..Default::default()
        },
        corner_radii: Default::default(),
        radius: ScaledPixels(8.0),
        downsample: 2,
        levels: 3,
        recompute_overlap: false,
        saturation: 1.0,
        opacity: 1.0,
        tint: None,
    }
}

fn element_blur_scene(child_bounds: Bounds<ScaledPixels>) -> crate::scene::Painter {
    let bounds = Bounds::new(
        point(ScaledPixels(10.0), ScaledPixels(10.0)),
        size(ScaledPixels(20.0), ScaledPixels(20.0)),
    );
    let content_mask = ContentMask {
        bounds: Bounds::new(
            point(ScaledPixels(0.0), ScaledPixels(0.0)),
            size(ScaledPixels(100.0), ScaledPixels(100.0)),
        ),
        ..Default::default()
    };
    let mut scene = crate::scene::Painter::default();
    scene.begin_blur(BlurCapture {
        animation_id: None,
        layer_id: None,
        bounds,
        content_mask: content_mask.clone(),
        radius: ScaledPixels(4.0),
        opacity: 0.5,
    });
    scene.insert_primitive(Quad {
        bounds: child_bounds,
        content_mask,
        ..Quad::default()
    });
    scene.end_blur();
    scene.finish();
    scene
}

#[test]
fn retained_range_rejects_nested_blur_fragments_without_outer_capture() {
    let child_bounds = Bounds::new(
        point(ScaledPixels(12.0), ScaledPixels(12.0)),
        size(ScaledPixels(8.0), ScaledPixels(8.0)),
    );
    let scene = element_blur_scene(child_bounds);
    assert!(scene.len() >= 3);

    // Retained splice/replay requires the stronger proof: the range must not inherit an outer
    // StartBlur/StartLayer context. Replaying 1..2 by itself would detach the quad from the nested
    // blur/compositor scene even though the range is locally balanced.
    assert!(crate::paint::retention::range_is_replayable(
        &scene,
        0..scene.len()
    ));
    assert!(!crate::paint::retention::range_is_replayable(&scene, 0..1));
    assert!(!crate::paint::retention::range_is_replayable(&scene, 1..2));
    assert!(!crate::paint::retention::range_is_replayable(
        &scene,
        scene.len() - 1..scene.len()
    ));
}

#[test]
fn blur_capture_state_tracks_nested_captures() {
    let capture = BlurCapture {
        animation_id: None,
        layer_id: None,
        bounds: Bounds::default(),
        content_mask: ContentMask::default(),
        radius: ScaledPixels(1.0),
        opacity: 1.0,
    };
    let mut scene = crate::scene::Painter::default();

    assert!(!scene.is_capturing_blur());
    scene.begin_blur(capture.clone());
    scene.begin_blur(capture);
    assert!(scene.is_capturing_blur());
    scene.end_blur();
    assert!(scene.is_capturing_blur());
    scene.end_blur();
    assert!(!scene.is_capturing_blur());
}

#[test]
fn retained_element_filter_source_ignores_unrelated_output_damage() {
    let viewport = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(200.0), ScaledPixels(200.0)),
    );
    let mut previous = crate::scene::Painter::default();
    previous.insert_primitive(Quad {
        bounds: viewport,
        content_mask: ContentMask::new(viewport),
        ..Default::default()
    });
    let mut unchanged = crate::scene::Painter::default();
    unchanged.insert_primitive(Quad {
        bounds: viewport,
        content_mask: ContentMask::new(viewport),
        ..Default::default()
    });
    // A modal or foreground overlay can dirty the entire output rectangle
    // without changing any of these source operations.
    assert!(crate::paint::retention::filter_source_matches(
        &unchanged,
        &previous,
        &[],
        &[]
    ));

    let mut changed = crate::scene::Painter::default();
    let mut quad = Quad {
        bounds: viewport,
        content_mask: ContentMask::new(viewport),
        ..Default::default()
    };
    quad.bounds.origin.x = ScaledPixels(3.0);
    changed.insert_primitive(quad);
    assert!(!crate::paint::retention::filter_source_matches(
        &changed,
        &previous,
        &[],
        &[]
    ));
}

#[test]
fn retained_element_filter_source_tracks_sampled_animations() {
    let area = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(100.0), ScaledPixels(100.0)),
    );
    let animation_id = SceneAnimationId(1 << 31);
    let make_scene = || {
        let mut scene = crate::scene::Painter::default();
        scene.insert_animated_primitive(
            Quad {
                bounds: area,
                content_mask: ContentMask::new(area),
                ..Default::default()
            },
            animation_id,
        );
        scene
    };
    let old = make_scene();
    let new = make_scene();
    let sample = |progress| SceneAnimationValue {
        animation_id,
        property: crate::TransitionProperty::Opacity,
        progress,
        from: [0.0; 4],
        to: [1.0, 0.0, 0.0, 0.0],
    };
    assert!(crate::paint::retention::filter_source_matches(
        &new,
        &old,
        &[sample(0.5)],
        &[sample(0.5)]
    ));
    assert!(!crate::paint::retention::filter_source_matches(
        &new,
        &old,
        &[sample(0.75)],
        &[sample(0.5)]
    ));
    // An absent GPU sample executes the retained primitive at identity.
    assert!(crate::paint::retention::filter_source_matches(
        &new,
        &old,
        &[],
        &[]
    ));
    assert!(!crate::paint::retention::filter_source_matches(
        &new,
        &old,
        &[],
        &[sample(0.5)]
    ));
    assert!(crate::paint::retention::filter_source_matches(
        &new,
        &old,
        &[],
        &[sample(1.0)]
    ));
}

#[test]
fn retained_filter_source_compares_all_resolved_child_tracks() {
    // Caller-sampled ids may be registered in an ancestor Scene. The child
    // source must compare the flattened values actually consumed by the GPU.
    let animation_id = SceneAnimationId(7);
    let mut scene = crate::scene::Painter::default();
    let area = bounds(
        point(ScaledPixels(0.), ScaledPixels(0.)),
        size(ScaledPixels(16.), ScaledPixels(16.)),
    );
    scene.insert_animated_primitive(
        Quad {
            bounds: area,
            content_mask: ContentMask::new(area),
            ..Default::default()
        },
        animation_id,
    );
    let opacity = SceneAnimationValue {
        animation_id,
        property: crate::TransitionProperty::Opacity,
        progress: 0.5,
        from: [0.0; 4],
        to: [1.0, 0.0, 0.0, 0.0],
    };
    let clip = |progress| SceneAnimationValue {
        animation_id,
        property: crate::TransitionProperty::ClipReveal,
        progress,
        from: [0.0; 4],
        to: [1.0, 0.0, 0.0, 0.0],
    };
    assert!(crate::paint::retention::filter_source_matches(
        &scene,
        &scene,
        &[opacity, clip(0.5)],
        &[opacity, clip(0.5)]
    ));
    assert!(!crate::paint::retention::filter_source_matches(
        &scene,
        &scene,
        &[opacity, clip(0.75)],
        &[opacity, clip(0.5)]
    ));
    let changed_opacity = SceneAnimationValue {
        progress: 0.75,
        ..opacity
    };
    assert!(!crate::paint::retention::filter_source_matches(
        &scene,
        &scene,
        &[changed_opacity],
        &[opacity]
    ));
}

#[test]
fn nested_filter_dynamic_child_invalidates_parent_source() {
    let rect = bounds(
        point(ScaledPixels(10.0), ScaledPixels(20.0)),
        size(ScaledPixels(80.0), ScaledPixels(40.0)),
    );
    let animation_id = SceneAnimationId(7);
    let build = || {
        let mut child = crate::scene::Painter::default();
        child.insert_animated_primitive(
            Quad {
                bounds: rect,
                content_mask: ContentMask::new(rect),
                ..Default::default()
            },
            animation_id,
        );
        let mut outer = crate::scene::Painter::default();
        outer.insert_primitive(PaintBlur {
            order: 0,
            animation_id: None,
            layer_id: None,
            bounds: rect,
            content_mask: ContentMask::new(rect),
            radius: ScaledPixels(2.0),
            opacity: 1.0,
            content: Arc::new(child.into_scene()),
        });
        outer
    };
    let sample = |progress| SceneAnimationValue {
        animation_id,
        property: crate::TransitionProperty::Opacity,
        progress,
        from: [0.0; 4],
        to: [1.0, 0.0, 0.0, 0.0],
    };
    let mut previous = build();
    let mut current = build();
    previous.push_animation_value(sample(0.5));
    current.push_animation_value(sample(0.5));
    assert!(crate::paint::retention::filter_source_matches(
        &current,
        &previous,
        &current.animation_values,
        &previous.animation_values
    ));
    current.animation_values[0] = sample(0.75);
    assert!(!crate::paint::retention::filter_source_matches(
        &current,
        &previous,
        &current.animation_values,
        &previous.animation_values
    ));
}

#[test]
fn backdrop_opacity_animation_reuses_gaussian_but_dirties_later_filter_input() {
    let animation_id = SceneAnimationId(1 << 31);
    let mut scene = crate::scene::Painter::default();
    let mut first_blur = backdrop_blur(1);
    first_blur.animation_id = Some(animation_id);
    scene.insert_primitive(first_blur);
    scene.insert_primitive(backdrop_blur(2));

    let opacity = |progress| SceneAnimationValue {
        animation_id,
        property: crate::TransitionProperty::Opacity,
        progress,
        from: [0.0; 4],
        to: [1.0, 0.0, 0.0, 0.0],
    };
    let plan = crate::paint::compute_backdrop_blur_animation_damage(
        &scene,
        &[opacity(0.25)],
        &[opacity(0.75)],
    );
    let first_order = scene.backdrop_blurs[0].order;
    let next_order = scene.backdrop_blurs[1].order;
    let (first_full, first_damage) = plan.order_source_damage(first_order, first_order);
    let (next_full, next_damage) = plan.order_source_damage(next_order, next_order);
    assert!(!first_full);
    assert_eq!(first_damage.count(), 0);
    assert!(!next_full);
    assert!(next_damage.count() > 0);

    let mut only_self = crate::scene::Painter::default();
    let mut blur = backdrop_blur(1);
    blur.animation_id = Some(animation_id);
    only_self.insert_primitive(blur);
    assert!(
        !crate::paint::compute_backdrop_blur_animation_damage(
            &only_self,
            &[opacity(0.25)],
            &[opacity(0.75)]
        )
        .refresh_required()
    );
}

#[test]
fn backdrop_blur_cache_refresh_ignores_primitives_above_blur() {
    let mut previous = crate::scene::Painter::default();
    previous.insert_primitive(monochrome_sprite(0, MonochromeSpriteSampling::Glyph as u32));
    previous.insert_primitive(backdrop_blur(1));
    previous.insert_primitive(monochrome_sprite(2, MonochromeSpriteSampling::Glyph as u32));

    let mut top_layer_changed = crate::scene::Painter::default();
    top_layer_changed
        .insert_primitive(monochrome_sprite(0, MonochromeSpriteSampling::Glyph as u32));
    top_layer_changed.insert_primitive(backdrop_blur(1));
    top_layer_changed.insert_primitive(monochrome_sprite(
        2,
        MonochromeSpriteSampling::Linear as u32,
    ));

    assert!(
        !crate::paint::compute_backdrop_blur_damage(&top_layer_changed, &previous, &[], &[])
            .refresh_required()
    );

    let mut source_changed = crate::scene::Painter::default();
    source_changed.insert_primitive(monochrome_sprite(
        0,
        MonochromeSpriteSampling::Linear as u32,
    ));
    source_changed.insert_primitive(backdrop_blur(1));
    source_changed.insert_primitive(monochrome_sprite(2, MonochromeSpriteSampling::Glyph as u32));

    assert!(
        crate::paint::compute_backdrop_blur_damage(&source_changed, &previous, &[], &[])
            .refresh_required()
    );
}

#[test]
fn later_blur_damage_does_not_dirty_earlier_full_window_blur() {
    let viewport = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(1200.0), ScaledPixels(800.0)),
    );
    let titlebar = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(1200.0), ScaledPixels(60.0)),
    );
    let mut previous = crate::scene::Painter::default();
    let mut background_blur = backdrop_blur(1);
    background_blur.bounds = viewport;
    background_blur.content_mask.bounds = viewport;
    previous.insert_primitive(monochrome_sprite(0, MonochromeSpriteSampling::Glyph as u32));
    previous.insert_primitive(background_blur.clone());
    previous.insert_primitive(monochrome_sprite(2, MonochromeSpriteSampling::Glyph as u32));
    let mut titlebar_blur = backdrop_blur(3);
    titlebar_blur.bounds = titlebar;
    titlebar_blur.content_mask.bounds = titlebar;
    previous.insert_primitive(titlebar_blur.clone());

    let mut current = crate::scene::Painter::default();
    current.insert_primitive(monochrome_sprite(0, MonochromeSpriteSampling::Glyph as u32));
    current.insert_primitive(background_blur);
    current.insert_primitive(monochrome_sprite(
        2,
        MonochromeSpriteSampling::Linear as u32,
    ));
    current.insert_primitive(titlebar_blur);

    let plan = crate::paint::compute_backdrop_blur_damage(&current, &previous, &[], &[]);
    let background_order = current.backdrop_blurs[0].order;
    let titlebar_order = current.backdrop_blurs[1].order;
    let (background_full, mut background_damage) =
        plan.order_source_damage(background_order, background_order);
    let (titlebar_full, titlebar_damage) = plan.order_source_damage(titlebar_order, titlebar_order);

    assert!(!background_full && background_damage.next().is_none());
    assert!(!titlebar_full && titlebar_damage.count() > 0);
}

#[test]
fn backdrop_blur_damage_uses_gaussian_support_without_full_redraw() {
    let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(1000.0), px(1000.0))).scale(1.0);
    let mut scene = crate::scene::Painter::default();

    scene.insert_primitive(PaintBackdropBlur {
        order: 0,
        animation_id: None,
        bounds,
        content_mask: ContentMask {
            bounds,
            ..Default::default()
        },
        corner_radii: Default::default(),
        radius: ScaledPixels(8.0),
        downsample: 2,
        levels: 3,
        recompute_overlap: false,
        saturation: 1.0,
        opacity: 1.0,
        tint: None,
    });

    assert!(scene.has_backdrop_blurs());
    let damage = Bounds::new(
        point(ScaledPixels(400.0), ScaledPixels(400.0)),
        size(ScaledPixels(10.0), ScaledPixels(10.0)),
    );
    assert_eq!(
        crate::paint::backdrop_blur_damage(&scene, damage).collect::<Vec<_>>(),
        vec![Bounds::new(
            // Three sigma (24px) plus one source texel for 2x downsampling.
            point(ScaledPixels(375.0), ScaledPixels(375.0)),
            size(ScaledPixels(60.0), ScaledPixels(60.0)),
        )]
    );
    assert!(!crate::paint::requires_full_redraw_fallback(&scene,));
}

#[test]
fn scene_diff_reports_only_changed_primitive_bounds() {
    let mut previous = crate::scene::Painter::default();
    previous.insert_primitive(monochrome_sprite(0, MonochromeSpriteSampling::Glyph as u32));
    let mut previous_animated = monochrome_sprite(1, MonochromeSpriteSampling::Glyph as u32);
    previous_animated.bounds.origin.x = ScaledPixels(2.0);
    previous.insert_primitive(previous_animated.clone());
    previous.insert_primitive(monochrome_sprite(2, MonochromeSpriteSampling::Glyph as u32));

    let mut current = crate::scene::Painter::default();
    current.insert_primitive(monochrome_sprite(0, MonochromeSpriteSampling::Glyph as u32));
    let mut current_animated = previous_animated.clone();
    current_animated.bounds.origin.x = ScaledPixels(4.0);
    current.insert_primitive(current_animated.clone());
    current.insert_primitive(monochrome_sprite(2, MonochromeSpriteSampling::Glyph as u32));

    let mut changed_bounds = Vec::new();
    assert!(crate::paint::for_each_changed_bounds(
        &current,
        0..3,
        &previous,
        0..3,
        |bounds| {
            changed_bounds.push(bounds);
        }
    ));
    assert_eq!(
        changed_bounds,
        vec![
            previous_animated
                .bounds
                .intersect(&previous_animated.content_mask.bounds),
            current_animated
                .bounds
                .intersect(&current_animated.content_mask.bounds),
        ]
    );
}

#[test]
fn scene_diff_includes_shadow_shader_margin() {
    let content_bounds = Bounds::new(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(1000.0), ScaledPixels(1000.0)),
    );
    let previous_shadow = Shadow {
        order: 0,
        blur_radius: ScaledPixels(4.0),
        animation_id: None,
        bounds: Bounds::new(
            point(ScaledPixels(100.0), ScaledPixels(100.0)),
            size(ScaledPixels(20.0), ScaledPixels(20.0)),
        ),
        content_mask: ContentMask {
            bounds: content_bounds,
            ..Default::default()
        },
        corner_radii: Default::default(),
        color: Hsla::default().into(),
    };
    let mut current_shadow = previous_shadow.clone();
    current_shadow.bounds.origin.x = ScaledPixels(110.0);

    let mut previous = crate::scene::Painter::default();
    previous.insert_primitive(previous_shadow);
    let mut current = crate::scene::Painter::default();
    current.insert_primitive(current_shadow);

    let mut changed_bounds = Vec::new();
    assert!(crate::paint::for_each_changed_bounds(
        &current,
        0..1,
        &previous,
        0..1,
        |bounds| {
            changed_bounds.push(bounds);
        }
    ));
    assert_eq!(
        changed_bounds,
        vec![
            Bounds::new(
                point(ScaledPixels(88.0), ScaledPixels(88.0)),
                size(ScaledPixels(44.0), ScaledPixels(44.0)),
            ),
            Bounds::new(
                point(ScaledPixels(98.0), ScaledPixels(88.0)),
                size(ScaledPixels(44.0), ScaledPixels(44.0)),
            ),
        ]
    );
}

#[test]
fn element_blur_replay_keeps_one_isolated_content_scene() {
    let child_bounds = Bounds::new(
        point(ScaledPixels(14.0), ScaledPixels(16.0)),
        size(ScaledPixels(8.0), ScaledPixels(6.0)),
    );
    let first = element_blur_scene(child_bounds);
    let mut second = crate::scene::Painter::default();
    second.replay(0..first.len(), &first, []);
    second.finish();
    let mut third = crate::scene::Painter::default();
    third.replay(0..second.len(), &second, []);
    third.finish();

    let expected_bounds = first.blurs[0].bounds;
    for scene in [&first, &second, &third] {
        assert_eq!(scene.blurs.len(), 1);
        assert_eq!(scene.blurs[0].content.quads.len(), 1);
        assert!(scene.blurs[0].content.blurs.is_empty());
        assert_eq!(scene.blurs[0].bounds, expected_bounds);
        assert!(!scene.paint_operations.views().any(|operation| {
            matches!(operation, PaintOperationRef::Primitive(PrimitiveRef::Blur(_)))
        }));
    }
}

#[test]
fn identity_capture_child_changes_do_not_dirty_full_capture_output() {
    let output = Bounds::new(
        point(ScaledPixels(10.0), ScaledPixels(10.0)),
        size(ScaledPixels(100.0), ScaledPixels(70.0)),
    );
    let previous_quad = Bounds::new(
        point(ScaledPixels(18.0), ScaledPixels(21.0)),
        size(ScaledPixels(8.0), ScaledPixels(6.0)),
    );
    let current_quad = Bounds::new(
        point(ScaledPixels(25.0), ScaledPixels(21.0)),
        size(ScaledPixels(8.0), ScaledPixels(6.0)),
    );
    let make_scene = |quad_bounds, radius: f32, opacity: f32| {
        let mut scene = crate::scene::Painter::default();
        scene.begin_blur(BlurCapture {
            animation_id: None,
            layer_id: None,
            bounds: output,
            content_mask: ContentMask::new(output),
            radius: ScaledPixels(radius),
            opacity,
        });
        scene.insert_primitive(Quad {
            bounds: quad_bounds,
            content_mask: ContentMask::new(output),
            ..Quad::default()
        });
        scene.end_blur();
        scene.finish();
        scene
    };
    let previous = make_scene(previous_quad, 0.0, 1.0);
    let current = make_scene(current_quad, 0.0, 1.0);
    let mut dirty = Vec::new();
    assert!(crate::paint::for_each_changed_bounds(
        &current,
        0..current.len(),
        &previous,
        0..previous.len(),
        |bounds| dirty.push(bounds),
    ));
    assert_eq!(
        dirty,
        vec![previous_quad, current_quad],
        "a small changed child of an identity compositor must not damage the full capture"
    );

    // A changed capture opacity invalidates its entire output even though
    // the child's primitive bytes and coordinates are otherwise identical.
    let opacity_changed = make_scene(previous_quad, 0.0, 0.5);
    let mut opacity_dirty = Vec::new();
    assert!(crate::paint::for_each_changed_bounds(
        &opacity_changed,
        0..opacity_changed.len(),
        &previous,
        0..previous.len(),
        |bounds| opacity_dirty.push(bounds),
    ));
    assert!(
        opacity_dirty.contains(&output),
        "capture topology or composite-style changes require full output damage"
    );

    // Nonzero Gaussian filters spread child pixels beyond their original
    // geometry. They must retain the conservative affected-output fallback.
    let gaussian_before = make_scene(previous_quad, 4.0, 1.0);
    let gaussian_after = make_scene(current_quad, 4.0, 1.0);
    let mut gaussian_dirty = Vec::new();
    assert!(crate::paint::for_each_changed_bounds(
        &gaussian_after,
        0..gaussian_after.len(),
        &gaussian_before,
        0..gaussian_before.len(),
        |bounds| gaussian_dirty.push(bounds),
    ));
    assert!(
        gaussian_dirty.contains(&output),
        "Gaussian source changes cannot use zero-radius local-damage proof"
    );
}

#[test]
fn element_blur_child_damage_and_unmount_include_gaussian_edge() {
    let previous = element_blur_scene(Bounds::new(
        point(ScaledPixels(14.0), ScaledPixels(16.0)),
        size(ScaledPixels(8.0), ScaledPixels(6.0)),
    ));
    let current = element_blur_scene(Bounds::new(
        point(ScaledPixels(18.0), ScaledPixels(20.0)),
        size(ScaledPixels(8.0), ScaledPixels(6.0)),
    ));
    let gaussian_edge = previous.blurs[0].bounds.intersect(&Bounds::new(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(100.0), ScaledPixels(100.0)),
    ));

    let mut child_damage = Vec::new();
    assert!(crate::paint::for_each_changed_bounds(
        &current,
        0..current.len(),
        &previous,
        0..previous.len(),
        |bounds| child_damage.push(bounds),
    ));
    assert!(child_damage.contains(&gaussian_edge));

    let mut unmount_damage = Vec::new();
    let empty = crate::scene::Painter::default();
    assert!(crate::paint::for_each_changed_bounds(
        &empty,
        0..empty.len(),
        &previous,
        0..previous.len(),
        |bounds| unmount_damage.push(bounds),
    ));
    assert!(unmount_damage.contains(&gaussian_edge));
}

#[test]
fn monochrome_sprite_batches_split_by_sampling() {
    let mut scene = crate::scene::Painter::default();
    scene.insert_primitive(monochrome_sprite(0, MonochromeSpriteSampling::Glyph as u32));
    scene.insert_primitive(monochrome_sprite(
        0,
        MonochromeSpriteSampling::Linear as u32,
    ));
    scene.finish();

    let batches = scene.batches().collect::<Vec<_>>();
    let monochrome_batches = batches
        .iter()
        .filter(|batch| matches!(batch, PrimitiveBatch::MonochromeSprites { .. }))
        .count();

    assert_eq!(monochrome_batches, 2);
}

#[test]
fn retained_prefix_replay_preserves_draw_orders() {
    let layer_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(40.0), px(40.0))).scale(1.0);
    let first_bounds = Bounds::new(point(px(2.0), px(2.0)), size(px(12.0), px(12.0))).scale(1.0);
    let second_bounds = Bounds::new(point(px(8.0), px(8.0)), size(px(12.0), px(12.0))).scale(1.0);
    let following_bounds =
        Bounds::new(point(px(10.0), px(10.0)), size(px(12.0), px(12.0))).scale(1.0);

    let mut previous = crate::scene::Painter::default();
    previous.insert_primitive(Quad {
        bounds: first_bounds,
        content_mask: ContentMask {
            bounds: layer_bounds,
            ..Default::default()
        },
        ..Quad::default()
    });
    previous.push_layer(layer_bounds);
    previous.insert_primitive(Quad {
        bounds: second_bounds,
        content_mask: ContentMask {
            bounds: layer_bounds,
            ..Default::default()
        },
        ..Quad::default()
    });
    previous.pop_layer();

    let replay_end = previous.len();
    let expected_replayed_orders = previous
        .paint_operations
        .views()
        .filter_map(|operation| match operation {
            PaintOperationRef::Primitive(primitive) => Some(primitive.order()),
            PaintOperationRef::StartLayer(_)
            | PaintOperationRef::EndLayer
            | PaintOperationRef::StartBlur(_)
            | PaintOperationRef::EndBlur
            | PaintOperationRef::DeferredScroll(_) => None,
        })
        .collect::<Vec<_>>();

    let mut replayed = crate::scene::Painter::default();
    replayed.replay(0..replay_end, &previous, []);
    let actual_replayed_orders = replayed
        .paint_operations
        .views()
        .filter_map(|operation| match operation {
            PaintOperationRef::Primitive(primitive) => Some(primitive.order()),
            PaintOperationRef::StartLayer(_)
            | PaintOperationRef::EndLayer
            | PaintOperationRef::StartBlur(_)
            | PaintOperationRef::EndBlur
            | PaintOperationRef::DeferredScroll(_) => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(actual_replayed_orders, expected_replayed_orders);

    let following = Quad {
        bounds: following_bounds,
        content_mask: ContentMask {
            bounds: layer_bounds,
            ..Default::default()
        },
        ..Quad::default()
    };
    previous.insert_primitive(following.clone());
    replayed.insert_primitive(following);

    assert_eq!(
        replayed.quads.last().map(|quad| quad.order),
        previous.quads.last().map(|quad| quad.order)
    );
}

#[test]
fn ordinary_static_glyph_and_quad_replay_shares_operation_payload() {
    let mut previous = crate::scene::Painter::default();
    let glyph = monochrome_sprite(0, 0);
    previous.insert_primitive(Quad {
        bounds: glyph.bounds,
        content_mask: glyph.content_mask,
        ..Quad::default()
    });
    for _ in 0..64 {
        previous.insert_primitive(glyph);
    }
    previous.finish();
    let len = previous.len();
    let mut replayed = crate::scene::Painter::default();
    assert!(replayed.replay_with_ordering(0..len, &previous, [], Some(&previous)));
    assert_eq!(replayed.len(), len);
    for i in 0..len {
        assert!((previous.paint_operations.storage_identity(i) == replayed.paint_operations.storage_identity(i)));
    }
    assert!(replayed.monochrome_sprites.iter().eq(previous.monochrome_sprites.iter()));
    assert!(std::ptr::eq(&replayed.monochrome_sprites[0], &previous.monochrome_sprites[0]));
    assert_eq!(replayed.quads[0], previous.quads[0]);
    replayed.finish();
    let mut again = crate::scene::Painter::default();
    assert!(again.replay_with_ordering(0..len, &replayed, [], Some(&replayed)));
    for i in 0..len {
        assert!((previous.paint_operations.storage_identity(i) == again.paint_operations.storage_identity(i)));
    }
    // Following overlapping geometry must see every imported order.
    let mut expected = crate::scene::Painter::default();
    expected.replay(0..len, &previous, []);
    again.insert_primitive(glyph);
    expected.insert_primitive(glyph);
    assert_eq!(again.monochrome_sprites.last(), expected.monochrome_sprites.last());
}

#[test]
fn flat_layer_replay_rebinds_a_dirty_prefix_in_logical_order() {
    let glyph = monochrome_sprite(0, 1);
    let mut other = monochrome_sprite(0, 2);
    other.tile.tile_id = crate::TileId(1);
    let layer = glyph.content_mask.bounds;
    let overlapping_quad = Quad {
        bounds: glyph.bounds,
        content_mask: glyph.content_mask,
        ..Quad::default()
    };
    let shadow = Shadow {
        bounds: glyph.bounds,
        content_mask: glyph.content_mask,
        ..Shadow::default()
    };
    let image = PolychromeSprite {
        order: 0,
        sampling: 0,
        grayscale: false,
        opacity: 1.0,
        animation_id: None,
        bounds: glyph.bounds,
        content_mask: glyph.content_mask,
        corner_radii: Default::default(),
        tile: glyph.tile,
    };

    let mut previous = crate::scene::Painter::for_frame();
    previous.push_layer(layer);
    previous.insert_primitive(shadow);
    previous.insert_primitive(other);
    previous.insert_primitive(glyph);
    previous.insert_primitive(overlapping_quad);
    previous.insert_primitive(image);
    previous.insert_primitive(other);
    previous.pop_layer();
    previous.finish();

    let mut replayed = crate::scene::Painter::for_frame();
    replayed.insert_primitive(overlapping_quad);
    assert!(!replayed.replay_with_ordering(0..previous.len(), &previous, [], Some(&previous)));
    replayed.finish();

    let mut expected = crate::scene::Painter::default();
    expected.insert_primitive(overlapping_quad);
    expected.replay(0..previous.len(), &previous, []);
    expected.finish();

    assert_ne!(replayed.monochrome_sprites[0].order, previous.monochrome_sprites[0].order);
    assert!(replayed.monochrome_sprites.iter().eq(expected.monochrome_sprites.iter()));
    assert!(replayed.shadows.iter().eq(expected.shadows.iter()));
    assert!(replayed.polychrome_sprites.iter().eq(expected.polychrome_sprites.iter()));
    assert!(replayed.quads.iter().eq(expected.quads.iter()));
    assert!(replayed.paint_operations.all().matches_views(expected.paint_operations.all(), |a, b| {
        match (a, b) {
            (PaintOperationRef::StartLayer(a), PaintOperationRef::StartLayer(b)) => a == b,
            (PaintOperationRef::EndLayer, PaintOperationRef::EndLayer) => true,
            (
                PaintOperationRef::Primitive(PrimitiveRef::MonochromeSprite(a)),
                PaintOperationRef::Primitive(PrimitiveRef::MonochromeSprite(b)),
            ) => a == b,
            (
                PaintOperationRef::Primitive(PrimitiveRef::Quad(a)),
                PaintOperationRef::Primitive(PrimitiveRef::Quad(b)),
            ) => a == b,
            (
                PaintOperationRef::Primitive(PrimitiveRef::Shadow(a)),
                PaintOperationRef::Primitive(PrimitiveRef::Shadow(b)),
            ) => a == b,
            (
                PaintOperationRef::Primitive(PrimitiveRef::PolychromeSprite(a)),
                PaintOperationRef::Primitive(PrimitiveRef::PolychromeSprite(b)),
            ) => a == b,
            _ => false,
        }
    }));
}

#[test]
fn retained_suffix_replay_accepts_matching_rebuilt_prefix() {
    let content_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(40.0), px(40.0))).scale(1.0);
    let first = Quad {
        bounds: Bounds::new(point(px(2.0), px(2.0)), size(px(12.0), px(12.0))).scale(1.0),
        content_mask: ContentMask {
            bounds: content_bounds,
            ..Default::default()
        },
        ..Quad::default()
    };
    let second = Quad {
        bounds: Bounds::new(point(px(8.0), px(8.0)), size(px(12.0), px(12.0))).scale(1.0),
        content_mask: ContentMask {
            bounds: content_bounds,
            ..Default::default()
        },
        ..Quad::default()
    };

    let mut previous = crate::scene::Painter::default();
    previous.insert_primitive(first.clone());
    previous.insert_primitive(second);

    let mut replayed = crate::scene::Painter::default();
    replayed.insert_primitive(first);
    replayed.replay(1..previous.len(), &previous, []);

    assert!(!replayed.retained_prefix_invalid);
    assert_eq!(replayed.retained_prefix_verified_len, previous.len());
    assert_eq!(
        replayed
            .quads
            .iter()
            .map(|quad| quad.order)
            .collect::<Vec<_>>(),
        previous
            .quads
            .iter()
            .map(|quad| quad.order)
            .collect::<Vec<_>>()
    );
}

#[test]
fn retained_suffix_replay_recomputes_after_prefix_bounds_change() {
    let content_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(50.0), px(50.0))).scale(1.0);
    let first = Quad {
        bounds: Bounds::new(point(px(2.0), px(2.0)), size(px(12.0), px(12.0))).scale(1.0),
        content_mask: ContentMask {
            bounds: content_bounds,
            ..Default::default()
        },
        ..Quad::default()
    };
    let changed_first = Quad {
        bounds: Bounds::new(point(px(30.0), px(30.0)), size(px(12.0), px(12.0))).scale(1.0),
        ..first.clone()
    };
    let second = Quad {
        bounds: Bounds::new(point(px(8.0), px(8.0)), size(px(12.0), px(12.0))).scale(1.0),
        content_mask: ContentMask {
            bounds: content_bounds,
            ..Default::default()
        },
        ..Quad::default()
    };

    let mut previous = crate::scene::Painter::default();
    previous.insert_primitive(first);
    previous.insert_primitive(second);

    let mut replayed = crate::scene::Painter::default();
    replayed.insert_primitive(changed_first);
    replayed.replay(1..previous.len(), &previous, []);

    assert!(replayed.retained_prefix_invalid);
}

#[test]
fn prepared_quad_runs_split_solid_and_bordered_quads() {
    let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(10.0), px(10.0))).scale(1.0);
    let content_mask = ContentMask {
        bounds,
        ..Default::default()
    };
    let mut scene = crate::scene::Painter::default();
    scene.insert_primitive(Quad {
        bounds,
        content_mask: content_mask.clone(),
        background: Hsla::white().into(),
        ..Quad::default()
    });
    scene.insert_primitive(Quad {
        bounds,
        content_mask,
        background: Hsla::white().into(),
        border_color: Hsla::black().into(),
        border_widths: Edges::all(ScaledPixels(1.0)),
        ..Quad::default()
    });

    scene.finish();

    let quad_runs = scene
        .prepared_batches()
        .iter()
        .filter_map(|batch| match batch {
            PreparedSceneBatch::Quads(run) => Some(run),
            _ => None,
        })
        .collect::<Vec<_>>();

    assert_eq!(quad_runs.len(), 2);
    assert!(quad_runs[0].is_solid);
    assert!(!quad_runs[1].is_solid);
    assert_eq!(quad_runs[0].range, 0..1);
    assert_eq!(quad_runs[1].range, 1..2);
}

fn append_retained_test_quads(scene: &mut crate::scene::Painter, count: usize) -> Range<usize> {
    let start = scene.len();
    let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(20.0), px(20.0))).scale(1.0);
    for _ in 0..count {
        scene.insert_primitive(Quad {
            bounds,
            content_mask: ContentMask {
                bounds,
                ..Default::default()
            },
            ..Quad::default()
        });
    }
    start..scene.len()
}

#[test]
fn retained_quad_chunk_keeps_exact_identity_and_generation_on_replay() {
    let identity = GlobalElementId::from_path(&["retained-chunk".into()]);
    let mut previous = crate::window::retained::PaintFixture::default();
    let range = append_retained_test_quads(&mut previous, 32);
    previous.record(identity, 7, range.clone());
    previous.finish();

    let first = previous.chunks();
    assert_eq!(first.len(), 1);
    assert!(!first[0].replayed);

    let mut replayed = crate::window::retained::PaintFixture::default();
    replayed.replay(range, &previous);
    replayed.finish();

    let second = replayed.chunks();
    assert_eq!(second.len(), 1);
    assert!(second[0].replayed);
    assert_eq!(second[0].id, first[0].id);
}

#[test]
fn replay_preserves_only_referenced_samples_and_keeps_newer_values() {
    let mut previous = crate::scene::Painter::default();
    let range = append_retained_test_quads(&mut previous, 1);
    let id = SceneAnimationId(1 << 30);
    // Use the insertion API to give both the operation and packed primitive the binding.
    let quad = previous.quads[0].clone();
    previous.clear();
    previous.insert_animated_primitive(quad, id);
    let sample = |animation_id, progress| SceneAnimationValue {
        animation_id,
        property: crate::TransitionProperty::Opacity,
        progress,
        from: [0.; 4],
        to: [1., 0., 0., 0.],
    };
    previous.push_animation_value(sample(id, 0.25));
    previous.push_animation_value(sample(SceneAnimationId(id.0 + 1), 0.5));
    let mut replayed = crate::scene::Painter::default();
    replayed.replay(range.clone(), &previous, []);
    assert_eq!(replayed.animation_values, vec![sample(id, 0.25)]);
    replayed.replay(range.clone(), &previous, []);
    assert_eq!(replayed.animation_values.len(), 1);
    let mut updated = crate::scene::Painter::default();
    updated.push_animation_value(sample(id, 0.75));
    updated.replay(range, &previous, []);
    assert_eq!(updated.animation_values, vec![sample(id, 0.75)]);
}

#[test]
fn retained_quad_chunk_identity_does_not_alias_equal_generations() {
    let mut left = crate::window::retained::PaintFixture::default();
    let left_range = append_retained_test_quads(&mut left, 32);
    left.record(
        GlobalElementId::from_path(&["left-chunk".into()]),
        3,
        left_range,
    );
    left.finish();

    let mut right = crate::window::retained::PaintFixture::default();
    let right_range = append_retained_test_quads(&mut right, 32);
    right.record(
        GlobalElementId::from_path(&["right-chunk".into()]),
        3,
        right_range,
    );
    right.finish();

    assert_ne!(left.chunks()[0].id, right.chunks()[0].id);
}

#[test]
fn retained_quad_chunk_rejects_layer_and_effect_barriers() {
    let identity = GlobalElementId::from_path(&["barrier-chunk".into()]);
    let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(20.0), px(20.0))).scale(1.0);
    let mut scene = crate::window::retained::PaintFixture::default();
    let start = scene.len();
    scene.push_layer(bounds);
    append_retained_test_quads(&mut scene, 32);
    scene.pop_layer();
    let end = scene.len();
    scene.record(identity, 1, start..end);
    scene.finish();

    assert!(scene.chunks().is_empty());
}

// ClipReveal sampling changes the composite mask, not the already rasterized
// child source. Only newly revealed/hidden texels require damage.
#[test]
fn clip_reveal_damage_is_the_moving_edge_strip() {
    let bounds = crate::Bounds {
        origin: crate::point(crate::ScaledPixels(0.0), crate::ScaledPixels(0.0)),
        size: crate::size(crate::ScaledPixels(800.0), crate::ScaledPixels(600.0)),
    };
    let top = crate::paint::clip_reveal_changed_strip(
        [40.0, 240.0, 100.0, 300.0],
        [40.0, 240.0, 160.0, 300.0],
        bounds,
    )
    .unwrap();
    assert_eq!(top.origin.y.0, 100.0);
    assert_eq!(top.size.height.0, 60.0);
    assert_eq!(top.size.width.0, 200.0);
    let bottom = crate::paint::clip_reveal_changed_strip(
        [40.0, 240.0, 100.0, 220.0],
        [40.0, 240.0, 100.0, 270.0],
        bounds,
    )
    .unwrap();
    assert_eq!(bottom.origin.y.0, 220.0);
    assert_eq!(bottom.size.height.0, 50.0);

    let left = crate::paint::clip_reveal_changed_strip(
        [50.0, 250.0, 20.0, 120.0],
        [90.0, 250.0, 20.0, 120.0],
        bounds,
    )
    .unwrap();
    assert_eq!(left.origin.x.0, 50.0);
    assert_eq!(left.size.width.0, 40.0);
    let right = crate::paint::clip_reveal_changed_strip(
        [50.0, 250.0, 20.0, 120.0],
        [50.0, 180.0, 20.0, 120.0],
        bounds,
    )
    .unwrap();
    assert_eq!(right.origin.x.0, 180.0);
    assert_eq!(right.size.width.0, 70.0);

    let unchanged = crate::paint::clip_reveal_changed_strip(
        [50.0, 250.0, 20.0, 120.0],
        [50.0, 250.0, 20.0, 120.0],
        bounds,
    )
    .unwrap();
    assert!(unchanged.is_empty());
}

#[test]
fn clip_reveal_retarged_and_invalid_masks_keep_conservative_damage() {
    let bounds = crate::Bounds {
        origin: crate::point(crate::ScaledPixels(0.0), crate::ScaledPixels(0.0)),
        size: crate::size(crate::ScaledPixels(800.0), crate::ScaledPixels(600.0)),
    };
    assert!(
        crate::paint::clip_reveal_changed_strip(
            [20.0, 100.0, 20.0, 200.0],
            [30.0, 120.0, 40.0, 250.0],
            bounds,
        )
        .is_none()
    );
    assert!(
        crate::paint::clip_reveal_changed_strip(
            [20.0, 100.0, 20.0, 200.0],
            [20.0, f32::NAN, 20.0, 200.0],
            bounds,
        )
        .is_none()
    );
    assert!(
        crate::paint::clip_reveal_changed_strip(
            [100.0, 20.0, 20.0, 200.0],
            [20.0, 100.0, 20.0, 200.0],
            bounds,
        )
        .is_none()
    );

    let clipped = crate::paint::clip_reveal_changed_strip(
        [20.0, 100.0, 10.0, 200.0],
        [20.0, 100.0, 10.0, 250.0],
        crate::Bounds {
            origin: crate::point(crate::ScaledPixels(0.0), crate::ScaledPixels(0.0)),
            size: crate::size(crate::ScaledPixels(80.0), crate::ScaledPixels(220.0)),
        },
    )
    .unwrap();
    assert_eq!(clipped.size.height.0, 20.0);
    assert_eq!(clipped.size.width.0, 60.0);
}

#[test]
fn gpu_sample_clip_reveal_damages_only_moving_pixels() {
    let area = bounds(
        point(ScaledPixels(40.0), ScaledPixels(80.0)),
        size(ScaledPixels(200.0), ScaledPixels(220.0)),
    );
    let animation_id = SceneAnimationId(701);
    let mut scene = crate::scene::Painter::default();
    scene.insert_animated_primitive(
        Quad {
            bounds: area,
            content_mask: ContentMask::new(area),
            ..Default::default()
        },
        animation_id,
    );
    let sample = |bottom: f32| SceneAnimationValue {
        animation_id,
        property: crate::TransitionProperty::ClipReveal,
        progress: 1.0,
        from: [40.0, 240.0, 80.0, bottom],
        to: [40.0, 240.0, 80.0, bottom],
    };
    let pixels = crate::paint::gpu_sample_damage(&scene, &[sample(220.0)], &[sample(260.0)]);
    assert_eq!(pixels.len(), 1);
    assert_eq!(pixels[0].origin.y.0, 220.0);
    assert_eq!(pixels[0].size.height.0, 40.0);
    assert_eq!(pixels[0].size.width.0, 200.0);
    assert!(crate::paint::gpu_sample_damage(&scene, &[sample(220.0)], &[sample(220.0)]).is_empty());
}

#[test]
fn rounded_gpu_clip_reveal_damages_fixed_corner_coverage_during_growth() {
    let area = bounds(
        point(ScaledPixels(40.0), ScaledPixels(80.0)),
        size(ScaledPixels(200.0), ScaledPixels(220.0)),
    );
    let animation_id = SceneAnimationId(703);
    let mut scene = crate::scene::Painter::default();
    scene.insert_animated_primitive(
        Quad {
            bounds: area,
            content_mask: ContentMask {
                bounds: area,
                corner_bounds: area,
                corner_radii: crate::Corners::all(ScaledPixels(8.0)),
            },
            ..Default::default()
        },
        animation_id,
    );
    let sample = |bottom: f32| SceneAnimationValue {
        animation_id,
        property: crate::TransitionProperty::ClipReveal,
        progress: 1.0,
        from: [40.0, 240.0, 80.0, bottom],
        to: [40.0, 240.0, 80.0, bottom],
    };
    // Between heights 4 and 6 px, the rounded fixed edge also changes as
    // radius clamps from 2 to 3. The moving 2px strip alone would miss it.
    let pixels = crate::paint::gpu_sample_damage(&scene, &[sample(84.0)], &[sample(86.0)]);
    assert_eq!(pixels.len(), 1);
    assert_eq!(pixels[0].origin.y.0, 80.0);
    assert_eq!(pixels[0].size.height.0, 6.0);
    assert_eq!(pixels[0].size.width.0, 200.0);
}

#[test]
fn identical_filter_scene_and_samples_skip_nested_source_revalidation() {
    let viewport = bounds(
        point(ScaledPixels(0.0), ScaledPixels(0.0)),
        size(ScaledPixels(128.0), ScaledPixels(128.0)),
    );
    let mut scene = crate::scene::Painter::default();
    let id = scene.allocate_animation_id();
    scene.begin_blur(BlurCapture {
        animation_id: None,
        layer_id: None,
        bounds: viewport,
        content_mask: ContentMask::new(viewport),
        radius: ScaledPixels(0.0),
        opacity: 1.0,
    });
    scene.insert_animated_primitive(Quad::default(), id);
    scene.end_blur();
    scene.finish();
    let value = |progress| SceneAnimationValue {
        animation_id: id,
        property: crate::TransitionProperty::Opacity,
        progress,
        from: [0.0; 4],
        to: [1.0, 0.0, 0.0, 0.0],
    };
    assert!(crate::paint::retention::filter_source_matches(
        &scene,
        &scene,
        &[value(0.2)],
        &[value(0.2)]
    ));
    assert!(
        !crate::paint::retention::filter_source_matches(
            &scene,
            &scene,
            &[value(0.3)],
            &[value(0.2)]
        ),
        "the same Scene pointer does not allow a changed nested GPU animation sample"
    );
}

#[test]
fn backdrop_source_damage_propagates_through_overlapping_filter_chain() {
    let rect = |x, width| bounds(
        point(ScaledPixels(x), ScaledPixels(0.)),
        size(ScaledPixels(width), ScaledPixels(100.)),
    );
    let viewport = rect(0., 1000.);
    let build = |color| {
        let mut scene = crate::scene::Painter::default();
        scene.insert_primitive(crate::Quad {
            bounds: rect(10., 2.),
            content_mask: ContentMask::new(viewport),
            background: crate::rgb(color).into(),
            ..Default::default()
        });
        for (x, width, radius) in [(0., 80., 20.), (55., 80., 8.), (115., 80., 8.), (500., 80., 8.)] {
            let mut blur = backdrop_blur(0);
            blur.bounds = rect(x, width);
            blur.content_mask = ContentMask::new(blur.bounds);
            blur.radius = ScaledPixels(radius);
            // Sequential barriers sample the preceding composited output.
            blur.recompute_overlap = true;
            scene.insert_primitive(blur);
        }
        scene.finish();
        scene
    };
    let previous = build(0x112233);
    let current = build(0x445566);
    let plan = crate::paint::compute_backdrop_blur_damage(&current, &previous, &[], &[]);
    for (index, blur) in current.backdrop_blurs.iter().enumerate() {
        let (full, mut damage) = plan.order_source_damage(blur.order, blur.order);
        assert!(!full);
        assert_eq!(damage.next().is_some(), index < 3, "filter {index}");
    }
}

#[test]
fn completed_capture_groups_match_legacy_scan_after_replay_and_clear() {
    let viewport = bounds(point(ScaledPixels(0.), ScaledPixels(0.)), size(ScaledPixels(500.), ScaledPixels(400.)));
    let inner = bounds(point(ScaledPixels(50.), ScaledPixels(60.)), size(ScaledPixels(80.), ScaledPixels(90.)));
    let mut painter = crate::scene::Painter::default();
    let config = |bounds, radius| BlurCapture {
        animation_id: None, layer_id: None, bounds,
        content_mask: ContentMask::new(viewport), radius: ScaledPixels(radius), opacity: 1.,
    };
    painter.insert_primitive(Quad { bounds: viewport, content_mask: ContentMask::new(viewport), ..Default::default() });
    painter.begin_blur(config(viewport, 3.));
    painter.begin_blur(config(inner, 0.));
    painter.insert_primitive(Quad { bounds: inner, content_mask: ContentMask::new(viewport), ..Default::default() });
    painter.end_blur();
    painter.end_blur();
    painter.begin_blur(config(inner, 2.));
    painter.insert_primitive(Quad { bounds: inner, content_mask: ContentMask::new(viewport), ..Default::default() });
    painter.end_blur();
    let verify = |scene: &Scene| {
        let mut expected = Vec::new();
        geometry::scan_capture_groups(scene, |range, bounds| expected.push((range, bounds)));
        let mut actual = Vec::new();
        geometry::for_each_capture_group(scene, 0..scene.len(), |range, bounds| actual.push((range, bounds)));
        assert_eq!(actual, expected);
        for start in 0..=scene.len() {
            for end in start..=scene.len() {
                let mut overlapping = Vec::new();
                geometry::for_each_capture_group(scene, start..end, |range, bounds| {
                    overlapping.push((range, bounds));
                });
                let expected_overlapping: Vec<_> = expected.iter()
                    .filter(|(range, _)| start < end && range.start < end && start < range.end)
                    .cloned().collect();
                assert_eq!(overlapping, expected_overlapping, "{start}..{end}");
                let mut expected_bounds: Option<Bounds<ScaledPixels>> = None;
                for bounds in scene.paint_operations.range(start..end).views().filter_map(PaintOperationRef::visual_bounds)
                    .chain(expected.iter().filter(|(range, _)| range.start < end && start < range.end).map(|(_, bounds)| *bounds)) {
                    expected_bounds = Some(expected_bounds.map_or(bounds, |old| old.union(&bounds)));
                }
                assert_eq!(scene.bounds_for_range(start..end), expected_bounds);
            }
        }
    };
    verify(&painter);
    painter.finish();
    let mut replayed = crate::scene::Painter::default();
    replayed.replay(0..painter.len(), &painter, []);
    verify(&replayed);
    replayed.clear();
    assert!(replayed.capture_groups.is_empty());
}

#[test]
fn retained_bounds_proof_excludes_captures_but_accepts_independent_layers() {
    let viewport = bounds(point(ScaledPixels(0.), ScaledPixels(0.)), size(ScaledPixels(500.), ScaledPixels(400.)));
    let inner = bounds(point(ScaledPixels(50.), ScaledPixels(60.)), size(ScaledPixels(80.), ScaledPixels(90.)));
    let quad = Quad { bounds: inner, content_mask: ContentMask::new(viewport), ..Default::default() };
    let capture = BlurCapture {
        animation_id: None, layer_id: None, bounds: inner,
        content_mask: ContentMask::new(viewport), radius: ScaledPixels(3.), opacity: 1.,
    };
    let mut previous = crate::scene::Painter::default();
    previous.insert_primitive(quad.clone());
    previous.begin_blur(capture.clone());
    previous.begin_blur(capture);
    previous.insert_primitive(quad.clone());
    previous.end_blur();
    previous.end_blur();
    let start = previous.len();
    previous.push_layer(viewport);
    previous.insert_primitive(quad.clone());
    previous.pop_layer();
    let end = previous.len();
    previous.finish();

    assert!(previous.can_reuse_range_bounds(0..1));
    assert!(!previous.can_reuse_range_bounds(1..start));
    assert!(previous.can_reuse_range_bounds(start..end));
    assert!(!previous.can_reuse_range_bounds(start + 1..end - 1));
    for left in 0..=end {
        for right in left..=end {
            let range = left..right;
            let expected = previous.paint_operations.range_is_replayable(range.clone())
                && (range.is_empty() || !previous.capture_groups.iter().any(|group| {
                    group.range.start < right && left < group.range.end
                }));
            assert_eq!(previous.can_reuse_range_bounds(range.clone()), expected, "{range:?}");
        }
    }
    // A different destination prefix changes draw-order identity without
    // changing the replayed fragment's visual extent.
    let mut current = crate::scene::Painter::default();
    current.insert_primitive(quad.clone());
    current.insert_primitive(quad);
    let target = current.len();
    current.replay(start..end, &previous, []);
    assert_eq!(current.len() - target, end - start);
    assert_eq!(current.bounds_for_range(target..current.len()), previous.bounds_for_range(start..end));
}

#[test]
fn retained_prefix_uses_animation_ordering_footprint() {
    let clip = bounds(point(px(0.), px(0.)), size(px(100.), px(100.))).scale(1.);
    let quad = Quad {
        bounds: bounds(point(px(10.), px(10.)), size(px(10.), px(10.))).scale(1.),
        content_mask: ContentMask::new(clip),
        ..Default::default()
    };
    let mut previous = crate::scene::Painter::default();
    previous.insert_primitive(quad.clone());
    previous.insert_primitive(quad.clone());
    let mut current = crate::scene::Painter::default();
    current.insert_animated_primitive(quad, SceneAnimationId(1));
    current.replay(1..previous.len(), &previous, []);
    assert!(current.retained_prefix_invalid);
}

#[test]
fn leaf_capture_extent_matches_raw_source_fold_during_replay() {
    let viewport = bounds(point(px(0.), px(0.)), size(px(500.), px(400.))).scale(1.);
    let capture = BlurCapture {
        animation_id: None, layer_id: None,
        bounds: bounds(point(px(80.3), px(90.1)), size(px(20.7), px(30.2))).scale(1.),
        content_mask: ContentMask::new(viewport), radius: ScaledPixels(3.5), opacity: 1.,
    };
    let mut painter = crate::scene::Painter::default();
    painter.begin_blur(capture.clone());
    painter.push_layer(viewport);
    for x in [1.25, 53.75, 99.9, 170.1] {
        painter.insert_primitive(Quad {
            bounds: bounds(point(px(x), px(x + 0.3)), size(px(17.7), px(22.2))).scale(1.),
            content_mask: ContentMask::new(viewport),
            ..Default::default()
        });
    }
    painter.pop_layer();
    painter.end_blur();
    painter.begin_blur(capture);
    painter.end_blur();
    painter.finish();
    let mut replay = crate::scene::Painter::default();
    replay.replay(0..painter.len(), &painter, []);
    for scene in [&*painter, &*replay] {
        let mut expected = Vec::new();
        geometry::scan_capture_groups(scene, |range, bounds| expected.push((range, bounds)));
        let actual: Vec<_> = scene.capture_groups.iter()
            .map(|group| (group.range.clone(), group.bounds)).collect();
        assert_eq!(actual, expected);
    }
}

#[test]
fn retained_quad_replay_rejects_a_proof_from_another_scene_revision() {
    let mut source = crate::window::retained::PaintFixture::default();
    let range = append_retained_test_quads(&mut source, 32);
    source.record(GlobalElementId::from_path(&["proof".into()]), 1, range.clone());
    source.finish();
    assert_eq!(source.chunks().len(), 1);

    let mut other = crate::scene::Painter::default();
    append_retained_test_quads(&mut other, 32);
    other.finish();
    assert_ne!(source.revision, other.revision);
    let mut current = crate::scene::Painter::default();
    let spans = source.retention.replay_quads(&source.paint, range.clone());
    assert!(current.replay(range, &other, spans));
    assert_eq!(current.len(), other.len());
    assert!(!(current.paint_operations.storage_identity(0) == other.paint_operations.storage_identity(0)));
}

#[test]
fn replay_animation_samples_keep_source_order_for_inline_and_large_tables() {
    let clip = bounds(point(px(0.), px(0.)), size(px(100.), px(100.))).scale(1.);
    let quad = Quad { bounds: clip, content_mask: ContentMask::new(clip), ..Default::default() };
    let sample = |id, progress| SceneAnimationValue {
        animation_id: SceneAnimationId(id),
        property: crate::TransitionProperty::Opacity,
        progress,
        from: [0.; 4],
        to: [1., 0., 0., 0.],
    };
    for count in [4, 16, 17, 40] {
        let mut previous = crate::scene::Painter::default();
        previous.insert_animated_primitive(quad, SceneAnimationId(2));
        previous.insert_primitive(quad);
        previous.insert_animated_primitive(quad, SceneAnimationId(1));
        previous.insert_animated_primitive(quad, SceneAnimationId(2));
        previous.insert_animated_primitive(quad, SceneAnimationId(3));
        for id in 0..count {
            previous.push_animation_value(sample(id, 0.25));
        }
        let mut current = crate::scene::Painter::default();
        current.push_animation_value(sample(1, 0.75));
        current.replay(0..4, &previous, []);
        assert_eq!(current.animation_values, vec![sample(1, 0.75), sample(2, 0.25)]);
        current.replay(0..4, &previous, []);
        assert_eq!(current.animation_values, vec![sample(1, 0.75), sample(2, 0.25)]);
        current.replay(4..5, &previous, []);
        assert_eq!(current.animation_values, vec![sample(1, 0.75), sample(2, 0.25), sample(3, 0.25)]);
        let mut static_only = crate::scene::Painter::default();
        static_only.replay(1..2, &previous, []);
        assert!(static_only.animation_values.is_empty());
        let mut ordered = crate::scene::Painter::default();
        ordered.replay(0..4, &previous, []);
        assert_eq!(ordered.animation_values, vec![sample(1, 0.25), sample(2, 0.25)]);
    }
}

#[test]
fn retained_shadow_pages_preserve_static_payload_and_reject_partial_runs() {
    let viewport = bounds(point(px(0.), px(0.)), size(px(100.), px(100.))).scale(1.);
    let shadow = Shadow {
        bounds: viewport, content_mask: ContentMask::new(viewport),
        blur_radius: ScaledPixels(4.), ..Default::default()
    };
    let mut original = crate::scene::Painter::default();
    for _ in 0..32 { original.insert_primitive(shadow); }
    original.finish();
    let mut previous = crate::scene::Painter::default();
    assert!(previous.replay(0..32, &original, []));
    previous.finish();
    let mut current = crate::scene::Painter::default();
    assert!(current.replay_with_ordering(0..32, &previous, [], Some(&previous)));
    assert!((current.paint_operations.storage_identity(0) == previous.paint_operations.storage_identity(0)));
    assert!(std::ptr::eq(&current.shadows[0], &previous.shadows[0]));
    current.insert_primitive(shadow);
    assert_eq!(current.shadows.last().unwrap().order, 33);

    let mut partial = crate::scene::Painter::default();
    assert!(partial.replay_with_ordering(0..16, &previous, [], Some(&previous)));
    assert_eq!(partial.shadows.len(), 16);
    partial.insert_primitive(shadow);
    assert_eq!(partial.shadows.last().unwrap().order, 17);
}


#[test]
fn window_frame_records_typed_draws_once_and_preserves_logical_reads() {
    let viewport = bounds(point(px(0.), px(0.)), size(px(200.), px(200.))).scale(1.);
    let quad = |x| Quad {
        bounds: bounds(point(px(x), px(0.)), size(px(20.), px(20.))).scale(1.),
        content_mask: ContentMask::new(viewport),
        ..Default::default()
    };
    let mut frame = Painter::for_frame();
    let mut reference = Painter::default();
    // The third primitive is independent of the overlapping first two.
    for x in [0., 5., 100., 102., 8.] {
        frame.insert_primitive(quad(x));
        reference.insert_primitive(quad(x));
    }
    assert_eq!(frame.len(), 5);
    assert_eq!(frame.quads.len(), 0, "no independent draw payload during construction");
    assert_eq!(frame.bounds_for_range(0..frame.len()), reference.bounds_for_range(0..reference.len()));
    frame.finish();
    reference.finish();
    assert!(frame.quads.iter().eq(reference.quads.iter()));
    for operation in frame.paint_operations.views() {
        let PaintOperationRef::Primitive(PrimitiveRef::Quad(value)) = operation else {
            panic!("expected quad");
        };
        let drawn = frame.quads.iter().find(|quad| *quad == value).unwrap();
        assert!(std::ptr::eq(value, drawn));
    }

    // Mixing a rebuilt prefix, retained suffix and a new tail must not
    // overwrite the operation page or reorder equal draw keys.
    let mut replay = Painter::for_frame();
    replay.insert_primitive(quad(0.));
    assert!(replay.replay_with_ordering(1..frame.len(), &frame, [], Some(&frame)));
    replay.insert_primitive(quad(150.));
    // Rebuild a reference instead of appending to already sorted scratch.
    let mut expected = Painter::default();
    for x in [0., 5., 100., 102., 8., 150.] { expected.insert_primitive(quad(x)); }
    expected.finish();
    replay.finish();
    assert!(replay.quads.iter().eq(expected.quads.iter()));
    assert!(replay.paint_operations.matches_views(&expected.paint_operations, |a, b| a.same_paint(b)));
    replay.clear();
    replay.insert_primitive(quad(40.));
    assert_eq!(replay.len(), 1);
    replay.finish();
    assert_eq!(replay.quads.len(), 1);
    assert_eq!(frame.quads.len(), 5);
}

#[test]
fn window_frame_capture_mirrors_never_enter_root_typed_draws() {
    let viewport = bounds(point(px(0.), px(0.)), size(px(200.), px(200.))).scale(1.);
    let quad = |x| Quad {
        bounds: bounds(point(px(x), px(0.)), size(px(20.), px(20.))).scale(1.),
        content_mask: ContentMask::new(viewport),
        ..Default::default()
    };
    let mut frame = Painter::for_frame();
    frame.insert_primitive(quad(0.));
    frame.begin_blur(BlurCapture {
        animation_id: None, layer_id: None, bounds: viewport,
        content_mask: ContentMask::new(viewport), radius: ScaledPixels(4.), opacity: 1.,
    });
    frame.insert_primitive(quad(60.));
    frame.end_blur();
    frame.insert_primitive(quad(120.));
    frame.finish();
    assert_eq!(frame.quads.len(), 2);
    assert_eq!(frame.blurs.len(), 1);
    assert_eq!(frame.blurs[0].content.quads.len(), 1);
    assert!(frame.quads.iter().all(|quad| quad.bounds.origin.x != ScaledPixels(60.)));
    assert_eq!(frame.blurs[0].content.quads[0].bounds.origin.x, ScaledPixels(60.));
    let mut replay = Painter::for_frame();
    replay.replay(0..frame.len(), &frame, []);
    replay.finish();
    assert!(replay.quads.iter().eq(frame.quads.iter()));
    assert_eq!(replay.blurs.len(), 1);
    assert_eq!(replay.blurs[0].content.quads.len(), 1);
}
