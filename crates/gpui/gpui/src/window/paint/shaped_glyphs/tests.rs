use super::*;
use crate::scene::{Painter, PrimitiveRef};
use crate::{DrawPhase, TestAppContext, WindowOptions};

#[gpui::test]
fn shaped_glyph_tracks_keep_the_original_raster_key(cx: &mut TestAppContext) {
    struct Empty;
    impl Render for Empty {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            crate::div()
        }
    }

    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| Empty))
            .unwrap()
    });
    window
        .update(cx, |_, window, _| {
            window.invalidator.set_phase(DrawPhase::Paint);
            let context = window.glyph_paint_context().unwrap();
            let glyph = crate::ShapedGlyph {
                id: GlyphId::from_native(1),
                position: point(px(5.0), px(0.0)),
                render_offset: point(px(2.0), px(-3.0)),
                font_size: px(20.0),
                index: 0,
                is_emoji: false,
                is_cjk: true,
            };
            let origin = point(px(10.0), px(32.0)) + glyph.position + glyph.render_offset;
            let entry = ShapedGlyphPaint::new(FontId(0), &glyph, origin, crate::white());
            let plain = window.shaped_glyph_request(&entry, &context);
            let animated =
                window.shaped_glyph_request(&entry.transform(GlyphTransform::default()), &context);
            assert_eq!(animated.baseline, plain.baseline);
            assert_eq!(animated.params.font_size, glyph.font_size);
            assert!(animated.params.grayscale_antialiasing);
            assert!(animated.params.is_cjk);
            let moved = entry.transform(GlyphTransform {
                scale: 1.13,
                rotation: crate::Radians(0.2),
                translation: point(px(2.75), px(0.5)),
                ..Default::default()
            });
            let moved_request = window.shaped_glyph_request(&moved, &context);
            assert_eq!(moved_request.params, animated.params);
            assert_ne!(moved_request.transform, animated.transform);

            window.paint_shaped_glyphs(&[entry, moved]).unwrap();
            let invalid = moved.transform(GlyphTransform {
                scale: f32::NAN,
                ..Default::default()
            });
            assert!(window.paint_shaped_glyphs(&[entry, invalid]).is_err());
            window.invalidator.set_phase(DrawPhase::None);
        })
        .unwrap();
}

#[test]
fn shaped_glyphs_share_a_scaled_pivot_and_follow_parent_geometry() {
    let anchor = point(px(20.0), px(15.0));
    let scale = 1.5;
    let translation = point(px(3.0), px(-1.0));
    for origin in [point(px(9.0), px(12.0)), point(px(18.0), px(17.0))] {
        let transform = GlyphTransform {
            pivot: anchor - origin,
            translation,
            scale: 1.2,
            rotation: crate::Radians(0.5),
        }
        .matrix(origin.scale(scale), scale);
        let transformed_anchor = transform.apply_scaled(anchor.scale(scale));
        let expected = (anchor + translation).scale(scale);
        assert!((transformed_anchor.x.0 - expected.x.0).abs() < 0.0001);
        assert!((transformed_anchor.y.0 - expected.y.0).abs() < 0.0001);

        let bounds = Bounds::new(origin, size(px(8.0), px(12.0))).scale(scale);
        let sprite_transform = transform.relative_to_bounds(bounds);
        let moved = point(ScaledPixels(8.0), ScaledPixels(-2.0));
        let parent = |mut bounds: Bounds<ScaledPixels>| {
            bounds.origin = bounds.origin * 2.0 + moved;
            bounds.size = bounds.size.map(|coordinate| coordinate * 2.0);
            bounds
        };
        let expected = parent(transform.transform_bounds(bounds));
        let actual = sprite_transform.sprite_bounds(parent(bounds));
        assert!((actual.left().0 - expected.left().0).abs() < 0.0001);
        assert!((actual.top().0 - expected.top().0).abs() < 0.0001);
        assert!((actual.right().0 - expected.right().0).abs() < 0.0001);
        assert!((actual.bottom().0 - expected.bottom().0).abs() < 0.0001);
    }
}

#[test]
fn shaped_glyph_ordering_uses_transformed_overlap_inside_a_layer() {
    let content = Bounds::new(point(px(0.0), px(0.0)), size(px(64.0), px(64.0))).scale(1.0);
    let glyph = Bounds::new(point(px(2.0), px(8.0)), size(px(8.0), px(8.0))).scale(1.0);
    let mono = MonochromeSprite {
        order: 0,
        pad: MonochromeSpriteSampling::TransformedGlyph as u32,
        animation_id: None,
        bounds: glyph,
        content_mask: ContentMask::new(content),
        color: crate::white().into(),
        tile: crate::AtlasTile {
            texture_id: crate::AtlasTextureId {
                index: 0,
                kind: crate::AtlasTextureKind::Monochrome,
            },
            tile_id: crate::TileId(0),
            padding: 0,
            bounds: Bounds::new(Point::default(), size(DevicePixels(8), DevicePixels(8))),
        },
        transformation: TransformationMatrix {
            translation: [2.0, 0.0],
            ..Default::default()
        },
    };
    let color = PolychromeSprite {
        order: 0,
        sampling: PolychromeSprite::TRANSFORMED_GLYPH,
        grayscale: false,
        opacity: 1.0,
        animation_id: None,
        bounds: mono.transformed_bounds(),
        content_mask: mono.content_mask,
        corner_radii: Default::default(),
        tile: crate::AtlasTile {
            texture_id: crate::AtlasTextureId {
                index: 0,
                kind: crate::AtlasTextureKind::Bgra,
            },
            ..mono.tile
        },
        transformation: Default::default(),
    };

    let mut previous = Painter::default();
    previous.push_layer(content);
    previous.insert_ordered_glyph(color.into());
    previous.insert_ordered_glyph(mono.into());
    previous.pop_layer();
    previous.finish();
    let color_order = previous.polychrome_sprites[0].order;
    let mono_order = previous.monochrome_sprites[0].order;
    assert!(color_order < mono_order);
    assert_eq!(
        PrimitiveRef::MonochromeSprite(&mono).visual_bounds(),
        color.bounds
    );

    let moved = MonochromeSprite {
        transformation: TransformationMatrix {
            translation: [4.0, 0.0],
            ..Default::default()
        },
        ..mono
    };
    let mut current = Painter::default();
    current.push_layer(content);
    current.insert_ordered_glyph(color.into());
    current.insert_ordered_glyph(moved.into());
    current.pop_layer();
    current.finish();

    let mut damage = Vec::new();
    assert!(crate::paint::for_each_changed_bounds(
        &current,
        0..current.len(),
        &previous,
        0..previous.len(),
        |bounds| damage.push(bounds),
    ));
    assert!(damage.contains(&mono.transformed_bounds()));
    assert!(damage.contains(&moved.transformed_bounds()));
}
