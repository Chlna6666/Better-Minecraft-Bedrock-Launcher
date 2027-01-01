use super::*;
use crate::{BackgroundExecutor, Rgba, SceneAnimationId, TextRenderingMode, TextSystem};

mod shaped_glyphs;
pub use shaped_glyphs::{GlyphTransform, ShapedGlyphPaint};

/// A rectangle to be rendered in the window at the given position and size.
/// Passed as an argument [`Window::paint_quad`].
#[derive(Clone)]
pub struct PaintQuad {
    /// The bounds of the quad within the window.
    pub bounds: Bounds<Pixels>,
    /// The radii of the quad's corners.
    pub corner_radii: Corners<Pixels>,
    /// The background color of the quad.
    pub background: Background,
    /// The widths of the quad's borders.
    pub border_widths: Edges<Pixels>,
    /// The color of the quad's borders.
    pub border_color: Rgba,
    /// The style of the quad's borders.
    pub border_style: BorderStyle,
}

impl PaintQuad {
    /// Sets the corner radii of the quad.
    pub fn corner_radii(self, corner_radii: impl Into<Corners<Pixels>>) -> Self {
        PaintQuad {
            corner_radii: corner_radii.into(),
            ..self
        }
    }

    /// Sets the border widths of the quad.
    pub fn border_widths(self, border_widths: impl Into<Edges<Pixels>>) -> Self {
        PaintQuad {
            border_widths: border_widths.into(),
            ..self
        }
    }

    /// Sets the border color of the quad.
    pub fn border_color(self, border_color: impl Into<Rgba>) -> Self {
        PaintQuad {
            border_color: border_color.into(),
            ..self
        }
    }

    /// Sets the background color of the quad.
    pub fn background(self, background: impl Into<Background>) -> Self {
        PaintQuad {
            background: background.into(),
            ..self
        }
    }
}

/// Creates a quad with the given parameters.
pub fn quad(
    bounds: Bounds<Pixels>,
    corner_radii: impl Into<Corners<Pixels>>,
    background: impl Into<Background>,
    border_widths: impl Into<Edges<Pixels>>,
    border_color: impl Into<Rgba>,
    border_style: BorderStyle,
) -> PaintQuad {
    PaintQuad {
        bounds,
        corner_radii: corner_radii.into(),
        background: background.into(),
        border_widths: border_widths.into(),
        border_color: border_color.into(),
        border_style,
    }
}

/// Creates a filled quad with the given bounds and background color.
pub fn fill(bounds: impl Into<Bounds<Pixels>>, background: impl Into<Background>) -> PaintQuad {
    PaintQuad {
        bounds: bounds.into(),
        corner_radii: (0.).into(),
        background: background.into(),
        border_widths: (0.).into(),
        border_color: transparent_black().into(),
        border_style: BorderStyle::default(),
    }
}

/// Creates a rectangle outline with the given bounds, border color, and a 1px border width
pub fn outline(
    bounds: impl Into<Bounds<Pixels>>,
    border_color: impl Into<Rgba>,
    border_style: BorderStyle,
) -> PaintQuad {
    PaintQuad {
        bounds: bounds.into(),
        corner_radii: (0.).into(),
        background: transparent_black().into(),
        border_widths: (1.).into(),
        border_color: border_color.into(),
        border_style,
    }
}

/// Inherited glyph rendering inputs are invariant while one shaped line paints.
/// Adapted from GPUI Fast's LineGlyphPainter (fd15f82), Apache-2.0.
/// This is a stack value, not a second atlas or raster cache.
#[derive(Clone, Copy)]
pub(crate) struct GlyphPaintContext {
    scale_factor: f32,
    raster_scale_factor: f32,
    scene_text_raster_scale: f32,
    opacity: f32,
    content_mask: ContentMask<ScaledPixels>,
    animation_id: Option<SceneAnimationId>,
    grayscale_antialiasing: bool,
}

pub(crate) struct GlyphPaintRequest {
    baseline: Point<ScaledPixels>,
    params: RenderGlyphParams,
    color: Hsla,
    opacity: f32,
    transform: Option<TransformationMatrix>,
    ordered: bool,
}

#[derive(Clone, Copy)]
struct GlyphPlacement {
    baseline: Point<ScaledPixels>,
    transform: Option<TransformationMatrix>,
}

impl GlyphPaintRequest {
    fn placement(&self) -> GlyphPlacement {
        GlyphPlacement { baseline: self.baseline, transform: self.transform }
    }
}

type PreparedGlyph = (Bounds<DevicePixels>, AtlasTile);

struct GlyphBatchMiss {
    params: RenderGlyphParams,
    placements: SmallVec<[GlyphPlacement; 4]>,
    indices: SmallVec<[usize; 4]>,
}

#[inline]
fn raster_origin(
    baseline: Point<ScaledPixels>,
    bounds: Bounds<DevicePixels>,
    context: &GlyphPaintContext,
) -> Point<ScaledPixels> {
    baseline + bounds.origin.map(|pixel| downsample_raster_pixel(pixel, context.scene_text_raster_scale))
}

#[inline]
fn glyph_visible(
    placement: GlyphPlacement,
    bounds: Bounds<DevicePixels>,
    context: &GlyphPaintContext,
) -> bool {
    if bounds.is_zero() {
        return false;
    }
    let origin = raster_origin(placement.baseline, bounds, context);
    // Most of a clamped paragraph can lie beyond the right edge. Only
    // reject using the actual raster origin of an untransformed static glyph.
    if context.animation_id.is_none() && placement.transform.is_none()
        && origin.x >= context.content_mask.bounds.right()
    {
        return false;
    }
    let bounds = glyph_clip_bounds(
        origin,
        bounds.size,
        context.scene_text_raster_scale,
    );
    let bounds = placement.transform.map_or(bounds, |transform| transform.transform_bounds(bounds));
    !glyph_is_clipped(bounds, context.content_mask.bounds, context.animation_id)
}

fn prepare_glyph(
    text: &TextSystem,
    atlas: &dyn PlatformAtlas,
    params: &RenderGlyphParams,
    placements: impl Iterator<Item = GlyphPlacement>,
    context: &GlyphPaintContext,
) -> Result<Option<PreparedGlyph>> {
    let bounds = text.raster_bounds(params)?;
    if !placements.into_iter().any(|placement| glyph_visible(placement, bounds, context)) {
        return Ok(None);
    }
    let tile = atlas.ensure_glyph_with(params, &mut || text.rasterize_glyph(params, bounds))?;
    if tile.is_none() {
        log::warn!("glyph atlas allocation failed: {params:?}");
    }
    Ok(tile.map(|tile| (bounds, tile)))
}

fn prepare_misses(
    text: &TextSystem,
    atlas: &dyn PlatformAtlas,
    misses: Vec<GlyphBatchMiss>,
    context: GlyphPaintContext,
) -> Result<Vec<(SmallVec<[usize; 4]>, Option<PreparedGlyph>)>> {
    let mut results = Vec::with_capacity(misses.len());
    let mut params = Vec::with_capacity(misses.len());
    let mut visible = Vec::with_capacity(misses.len());
    for miss in misses {
        let bounds = text.raster_bounds(&miss.params)?;
        if miss.placements.iter().copied().any(|placement| glyph_visible(placement, bounds, &context)) {
            visible.push((miss.indices, bounds));
            params.push(miss.params);
        } else {
            results.push((miss.indices, None));
        }
    }
    let tiles = atlas.ensure_glyphs_with(&params, &mut |index, params| {
        text.rasterize_glyph(params, visible[index].1)
    })?;
    for ((indices, bounds), tile) in visible.into_iter().zip(tiles) {
        results.push((indices, tile.map(|tile| (bounds, tile))));
    }
    Ok(results)
}

impl Window {
    /// Defers the drawing of the given element, scheduling it to be painted on top of the currently-drawn tree
    /// at a later time. The `priority` parameter determines the drawing order relative to other deferred elements,
    /// with higher values being drawn on top.
    ///
    /// This method should only be called as part of the prepaint phase of element drawing.
    pub fn defer_draw(
        &mut self,
        element: AnyElement,
        absolute_offset: Point<Pixels>,
        priority: usize,
    ) {
        self.invalidator.debug_assert_prepaint();
        let parent_node = self.next_frame.dispatch_tree.active_node_id().unwrap();
        let element_prefix = (!self.element_id_stack.is_empty())
            .then(|| self.global_ids.borrow_mut().get(&self.element_id_stack));
        self.next_frame.deferred_draws.push(DeferredDraw {
            current_view: self.current_view(),
            parent_node,
            element_prefix,
            text_style_stack: self.text_style_stack.clone(),
            element_visual_transform: self.element_visual_transform,
            content_mask_stack: self.content_mask_stack.clone(),
            visual_content_mask_stack: self.visual_content_mask_stack.clone(),
            priority,
            element: Some(element),
            absolute_offset,
            prepaint_range: PrepaintStateIndex::default()..PrepaintStateIndex::default(),
            paint_range: PaintIndex::default()..PaintIndex::default(),
        });
    }

    /// Creates a new painting layer for the specified bounds. A "layer" is a batch
    /// of geometry that are non-overlapping and have the same draw order. This is typically used
    /// for performance reasons.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_layer<R>(&mut self, bounds: Bounds<Pixels>, f: impl FnOnce(&mut Self) -> R) -> R {
        self.invalidator.debug_assert_paint();

        let scale_factor = self.scale_factor();
        let bounds = self.visual_bounds(bounds);
        let content_mask = self.visual_content_mask();
        let clipped_bounds = bounds.intersect(&content_mask.bounds);
        if !clipped_bounds.is_empty() {
            self.next_frame
                .painter
                .push_layer(clipped_bounds.scale(scale_factor));
        }

        let result = f(self);

        if !clipped_bounds.is_empty() {
            self.next_frame.painter.pop_layer();
        }

        result
    }

    /// Paint an element subtree into an offscreen scene and composite it through a CSS blur.
    ///
    /// When an outer renderer-owned visual animation is active, promote that animation to the
    /// final filtered composite instead of binding it to every primitive in the captured subtree.
    /// The child scene therefore remains a stable raster/filter input while translation, scale,
    /// rotation and opacity update only one tiny composite record.
    pub(crate) fn paint_element_blur<R>(
        &mut self,
        bounds: Bounds<Pixels>,
        sigma: Pixels,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let sigma = f32::from(sigma);
        if !sigma.is_finite() || sigma <= 0.0 {
            return f(self);
        }
        self.paint_isolated_layer(bounds, sigma, f)
    }

    /// Both real element filters and zero-filter compositor layers capture
    /// their content directly. Zero sigma is not a synthetic CSS blur.
    pub(super) fn paint_isolated_layer<R>(
        &mut self,
        bounds: Bounds<Pixels>,
        sigma: f32,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.invalidator.debug_assert_paint();
        let scale_factor = self.scale_factor();
        let visual_scale = self.visual_scale();
        let previous_opacity = self.element_opacity;
        let composite_animation = self.scene_animation.and_then(|(animation_id, property)| {
            matches!(
                property,
                crate::TransitionProperty::Opacity
                    | crate::TransitionProperty::Scale
                    | crate::TransitionProperty::Transform
                    | crate::TransitionProperty::Translation
                    | crate::TransitionProperty::Rotation
                    | crate::TransitionProperty::FilterBlur
                    | crate::TransitionProperty::ClipReveal
            )
            .then_some((animation_id, property))
        });
        let blur_bounds = self.visual_bounds(bounds).scale(scale_factor);
        let content_mask = self.visual_content_mask().scale(scale_factor);
        let layer_id = crate::fast::layout_key::current_layout_key(self);
        let previous_content = layer_id
            .as_ref()
            .and_then(|layer_id| self.rendered_frame.scene().blur_content_for(layer_id));
        self.next_frame.painter.begin_previous_blur(
            crate::scene::BlurCapture {
                animation_id: composite_animation.map(|(animation_id, _)| animation_id),
                layer_id,
                bounds: blur_bounds,
                content_mask,
                radius: ScaledPixels(sigma * scale_factor * visual_scale),
                opacity: previous_opacity,
            },
            previous_content,
        );
        self.element_opacity = 1.0;
        let previous_animation = if composite_animation.is_some() {
            self.scene_animation.take()
        } else {
            None
        };
        let result = f(self);
        if composite_animation.is_some() {
            self.scene_animation = previous_animation;
        }
        self.element_opacity = previous_opacity;
        self.next_frame.painter.end_blur();
        result
    }

    /// Paint one or more drop shadows into the scene for the next frame at the current z-index.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_shadows(
        &mut self,
        bounds: Bounds<Pixels>,
        corner_radii: Corners<Pixels>,
        shadows: &[BoxShadow],
    ) {
        self.invalidator.debug_assert_paint();

        let scale_factor = self.scale_factor();
        let content_mask = self.visual_content_mask();
        let visual_scale = self.visual_scale();
        let opacity = self.element_opacity();
        for shadow in shadows {
            let shadow_bounds = (bounds + shadow.offset).dilate(shadow.spread_radius);
            let shadow_bounds = self.visual_bounds(shadow_bounds);
            let animation_id = self.scene_animation_id_for(&[
                crate::TransitionProperty::Opacity,
                crate::TransitionProperty::Scale,
                crate::TransitionProperty::Transform,
                crate::TransitionProperty::Translation,
                crate::TransitionProperty::HorizontalEdgeFirst,
                crate::TransitionProperty::HorizontalEdgeSecond,
            ]);
            self.next_frame.painter.insert_primitive(Shadow {
                order: 0,
                blur_radius: shadow.blur_radius.scale(scale_factor * visual_scale),
                animation_id,
                bounds: shadow_bounds.scale(scale_factor),
                content_mask: content_mask.scale(scale_factor),
                corner_radii: corner_radii.scale(scale_factor * visual_scale),
                color: shadow.color.opacity(opacity).into(),
            });
        }
    }

    /// Paint one or more quads into the scene for the next frame at the current stacking context.
    /// Quads are colored rectangular regions with an optional background, border, and corner radius.
    /// see [`fill`], [`outline`], and [`quad`] to construct this type.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    ///
    /// Note that the `quad.corner_radii` are allowed to exceed the bounds, creating sharp corners
    /// where the circular arcs meet. This will not display well when combined with dashed borders.
    /// Use `Corners::clamp_radii_for_quad_size` if the radii should fit within the bounds.
    pub fn paint_quad(&mut self, quad: PaintQuad) {
        self.paint_animated_quad(quad, None);
    }

    /// Test the same device-space intersection used to admit a static quad.
    /// Capture owners can retain geometry outside its current viewport.
    pub(crate) fn static_quad_is_outside_clip(&self, bounds: Bounds<Pixels>) -> bool {
        if self.scene_animation.is_some()
            || self.next_frame.painter.scroll_capture_index().is_some()
            || self.next_frame.painter.is_capturing_blur()
        {
            return false;
        }
        let scale = self.scale_factor();
        self.visual_bounds(bounds)
            .scale(scale)
            .intersect(&self.visual_content_mask().bounds.scale(scale))
            .is_empty()
    }

    /// Whether this paint context can retain a native blinking quad. Captured
    /// scroll rows and blur layers contain static geometry rather than tracks.
    pub fn supports_blinking_quad(&self) -> bool {
        self.next_frame.painter.scroll_capture_index().is_none()
            && !self.next_frame.painter.is_capturing_blur()
    }

    /// Paint a two-state blinking quad on the native scene animation lane.
    ///
    /// Supply a stable element id while the blink should continue and change
    /// it to restart at visible. Omit the quad to retire its timeline with
    /// the next committed scene. No view notification is needed at an edge.
    /// The half-period also declares the desired idle presentation cadence.
    pub fn paint_blinking_quad(
        &mut self, id: impl Into<ElementId>, quad: PaintQuad, half_period: std::time::Duration,
    ) {
        self.paint_blinking_quad_with_translation(id, quad, half_period, None);
    }

    /// Optionally slide a blinking quad from a logical offset to its final bounds.
    /// A new id starts both tracks. Repainting the same id preserves their phase,
    /// and omitting the translation cancels motion without restarting the blink.
    /// Captured layers should supply already sampled geometry instead.
    pub fn paint_blinking_quad_with_translation(
        &mut self,
        id: impl Into<ElementId>,
        quad: PaintQuad,
        half_period: std::time::Duration,
        translation: Option<(Point<Pixels>, crate::AnimationSpec)>,
    ) {
        self.invalidator.debug_assert_paint();
        if half_period.is_zero() || !self.supports_blinking_quad() {
            self.paint_quad(quad);
            return;
        }
        let Some(period) = half_period.checked_mul(2) else {
            self.paint_quad(quad);
            return;
        };
        self.with_global_id(id.into(), |key, window| {
            use crate::{AnimationDriver, AnimationSpec, Easing, RepeatMode, TransitionProperty};
            let property = TransitionProperty::Opacity;
            let existing = window.animation_engine.borrow().active_scene_track(key, property);
            let animation = existing.unwrap_or_else(|| {
                let spec = AnimationSpec::new(period)
                    .repeat(RepeatMode::Forever)
                    .driver(AnimationDriver::Paint)
                    .ease(Easing::Custom(std::sync::Arc::new(|progress| {
                        if progress < 0.5 { 0.0 } else { 1.0 }
                    })))
                    .presentation_interval(half_period);
                window.start_scene_animation(key, property, spec, quad.bounds,
                    [1.0, 0.0, 0.0, 0.0], [0.0; 4])
            });
            let movement = TransitionProperty::Translation;
            if let Some((offset, spec)) = translation {
                if existing.is_none() {
                    let bounds = window.visual_bounds(quad.bounds);
                    let delta = offset * window.visual_scale();
                    let start = Bounds::new(bounds.origin + delta, bounds.size);
                    let device = delta * window.scale_factor();
                    window.start_grouped_scene_animation(
                        key,
                        movement,
                        spec.driver(AnimationDriver::Paint),
                        bounds.union(&start),
                        [device.x.0, device.y.0, 0., 0.],
                        [0.; 4],
                        Some(animation),
                    );
                }
            } else if existing.is_some()
                && window.animation_engine.borrow().active_scene_track(key, movement).is_some()
            {
                window.cancel_scene_animation_track(key, movement, animation);
            }
            window.with_scene_animation(animation, property, 1.0, |window| {
                window.paint_quad(quad);
            });
        });
    }

    pub(crate) fn paint_animated_quad(
        &mut self,
        quad: PaintQuad,
        animation_id: Option<SceneAnimationId>,
    ) {
        self.invalidator.debug_assert_paint();

        let scale_factor = self.scale_factor();
        let content_mask = self.visual_content_mask();
        let visual_scale = self.visual_scale();
        let opacity = self.element_opacity();
        #[cfg(feature = "visual-test-svg")]
        if self.svg_snapshot.is_some() {
            self.svg_quad(&quad);
        }
        let animation_id = animation_id.or_else(|| {
            self.scene_animation_id_for(&[
                crate::TransitionProperty::VerticalEdges,
                crate::TransitionProperty::Opacity,
                crate::TransitionProperty::Scale,
                crate::TransitionProperty::Transform,
                crate::TransitionProperty::Translation,
                crate::TransitionProperty::HorizontalEdgeFirst,
                crate::TransitionProperty::HorizontalEdgeSecond,
            ])
        });
        let quad = Quad {
            order: 0,
            animation_id,
            bounds: self.visual_bounds(quad.bounds).scale(scale_factor),
            content_mask: content_mask.scale(scale_factor),
            background: quad.background.opacity(opacity),
            border_color: quad.border_color.opacity(opacity),
            corner_radii: quad.corner_radii.scale(scale_factor * visual_scale),
            border_widths: quad.border_widths.scale(scale_factor * visual_scale),
            border_style: quad.border_style,
        };

        if !quad.background.is_transparent()
            || self
                .scene_animation
                .is_some_and(|(_, property)| property == crate::TransitionProperty::VerticalEdges)
        {
            self.next_frame.painter.insert_primitive(quad);
            return;
        }

        // A transparent interior still runs the quad fragment shader across the whole primitive.
        // For border-only quads, keep the exact transformed/raster-space geometry but restrict
        // fragment coverage to four non-overlapping strips around the border and rounded corners.
        let radii = &quad.corner_radii;
        let widths = &quad.border_widths;
        let antialias_slack = point(ScaledPixels(1.0), ScaledPixels(1.0));
        let top_left_inset = point(
            widths.left,
            widths.top.max(radii.top_left).max(radii.top_right),
        ) + antialias_slack;
        let bottom_right_inset = point(
            widths.right,
            widths.bottom.max(radii.bottom_left).max(radii.bottom_right),
        ) + antialias_slack;

        let outer_bounds = quad.bounds;
        let inner_bounds = Bounds::from_corners(
            outer_bounds.origin + top_left_inset,
            outer_bounds.bottom_right() - bottom_right_inset,
        );
        if inner_bounds.is_empty() {
            self.next_frame.painter.insert_primitive(quad);
            return;
        }

        let strips = [
            Bounds::from_corners(
                outer_bounds.origin,
                point(outer_bounds.right(), inner_bounds.top()),
            ),
            Bounds::from_corners(
                point(outer_bounds.left(), inner_bounds.bottom()),
                outer_bounds.bottom_right(),
            ),
            Bounds::from_corners(
                point(outer_bounds.left(), inner_bounds.top()),
                inner_bounds.bottom_left(),
            ),
            Bounds::from_corners(
                inner_bounds.top_right(),
                point(outer_bounds.right(), inner_bounds.bottom()),
            ),
        ];

        for strip in strips {
            let clipped_bounds = quad.content_mask.bounds.intersect(&strip);
            if clipped_bounds.is_empty() {
                continue;
            }
            self.next_frame.painter.insert_primitive(Quad {
                content_mask: ContentMask {
                    bounds: clipped_bounds,
                    ..quad.content_mask
                },
                ..quad
            });
        }
    }

    /// Paint the given `Path` into the scene for the next frame at the current z-index.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_path(&mut self, mut path: Path<Pixels>, color: impl Into<Background>) {
        self.invalidator.debug_assert_paint();

        let scale_factor = self.scale_factor();
        let content_mask = self.visual_content_mask();
        let opacity = self.element_opacity();
        path.content_mask = self.content_mask();
        path.animation_id = self.scene_animation_id_for(&[
            crate::TransitionProperty::Opacity,
            crate::TransitionProperty::Scale,
            crate::TransitionProperty::Transform,
            crate::TransitionProperty::Translation,
        ]);
        let color: Background = color.into();
        path.color = color.opacity(opacity);
        let transform = self.element_visual_transform;
        let translation = transform.translation.map(|value| value.scale(scale_factor));
        let mut path = path.paint_scale_transform(scale_factor, transform.scale, translation);
        path.content_mask = content_mask.scale(scale_factor);
        self.next_frame.painter.insert_primitive(path);
    }

    /// Paint an underline into the scene for the next frame at the current z-index.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_underline(
        &mut self,
        origin: Point<Pixels>,
        width: Pixels,
        style: &UnderlineStyle,
    ) {
        self.invalidator.debug_assert_paint();

        let scale_factor = self.scale_factor();
        let height = if style.wavy {
            style.thickness * 3.
        } else {
            style.thickness
        };
        let bounds = Bounds {
            origin,
            size: size(width, height),
        };
        let content_mask = self.visual_content_mask();
        let visual_scale = self.visual_scale();
        let element_opacity = self.element_opacity();
        let animation_id = self.scene_animation_id_for(&[
            crate::TransitionProperty::Opacity,
            crate::TransitionProperty::Scale,
            crate::TransitionProperty::Transform,
            crate::TransitionProperty::Translation,
        ]);
        let bounds = self.visual_bounds(bounds).scale(scale_factor);

        self.next_frame.painter.insert_primitive(Underline {
            order: 0,
            pad: 0,
            animation_id,
            bounds,
            content_mask: content_mask.scale(scale_factor),
            color: style
                .color
                .unwrap_or_default()
                .opacity(element_opacity)
                .into(),
            thickness: style.thickness.scale(scale_factor * visual_scale),
            wavy: if style.wavy { 1 } else { 0 },
        });
    }

    /// Paint a strikethrough into the scene for the next frame at the current z-index.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_strikethrough(
        &mut self,
        origin: Point<Pixels>,
        width: Pixels,
        style: &StrikethroughStyle,
    ) {
        self.invalidator.debug_assert_paint();

        let scale_factor = self.scale_factor();
        let height = style.thickness;
        let bounds = Bounds {
            origin,
            size: size(width, height),
        };
        let content_mask = self.visual_content_mask();
        let visual_scale = self.visual_scale();
        let opacity = self.element_opacity();
        let animation_id = self.scene_animation_id_for(&[
            crate::TransitionProperty::Opacity,
            crate::TransitionProperty::Scale,
            crate::TransitionProperty::Transform,
            crate::TransitionProperty::Translation,
        ]);
        let bounds = self.visual_bounds(bounds).scale(scale_factor);

        self.next_frame.painter.insert_primitive(Underline {
            order: 0,
            pad: 0,
            animation_id,
            bounds,
            content_mask: content_mask.scale(scale_factor),
            thickness: style.thickness.scale(scale_factor * visual_scale),
            color: style.color.unwrap_or_default().opacity(opacity).into(),
            wavy: 0,
        });
    }

    /// Paints a monochrome (non-emoji) glyph into the scene for the next frame at the current z-index.
    ///
    /// The y component of the origin is the baseline of the glyph.
    /// You should generally prefer to use the [`ShapedLine::paint`](crate::ShapedLine::paint) or
    /// [`WrappedLine::paint`](crate::WrappedLine::paint) methods in the [`TextSystem`](crate::TextSystem).
    /// This method is only useful if you need to paint a single glyph that has already been shaped.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_glyph(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: GlyphId,
        font_size: Pixels,
        color: Hsla,
        is_cjk: bool,
    ) -> Result<()> {
        let Some(context) = self.glyph_paint_context() else {
            return Ok(());
        };
        self.paint_glyph_in_line(origin, font_id, glyph_id, font_size, color, is_cjk, &context)
    }

    pub(crate) fn glyph_paint_context(&self) -> Option<GlyphPaintContext> {
        self.invalidator.debug_assert_paint();
        let scale_factor = self.scale_factor();
        let raster_scale_factor = glyph_raster_scale_factor(scale_factor, self.text_raster_scale())?;
        let geometry_animation = self.scene_animation_id_for(&[
            crate::TransitionProperty::Scale,
            crate::TransitionProperty::Transform,
            crate::TransitionProperty::Translation,
        ]);
        let animation_id = geometry_animation.or_else(|| self.scene_animation_id_for(&[
            crate::TransitionProperty::Opacity,
        ]));
        Some(GlyphPaintContext {
            scale_factor,
            raster_scale_factor,
            scene_text_raster_scale: self.scene_text_raster_scale(),
            opacity: self.element_opacity(),
            content_mask: self.visual_content_mask().scale(scale_factor),
            animation_id,
            grayscale_antialiasing: glyphs_require_grayscale_antialiasing(
                self.platform_window.background_appearance(),
                self.next_frame.painter.is_capturing_blur(),
                self.text_rendering_mode.get(),
                geometry_animation.is_some(),
            ),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn paint_glyph_in_line(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: GlyphId,
        font_size: Pixels,
        color: Hsla,
        is_cjk: bool,
        context: &GlyphPaintContext,
    ) -> Result<()> {
        let request = self.glyph_request(origin, font_id, glyph_id, font_size, color, false, is_cjk, context);
        self.paint_glyph_request(&request, context)
    }

    fn paint_glyph_request(&mut self, request: &GlyphPaintRequest, context: &GlyphPaintContext) -> Result<()> {
        let prepared = prepare_glyph(
            self.text_system(),
            self.sprite_atlas.as_ref(),
            &request.params,
            std::iter::once(request.placement()),
            context,
        )?;
        self.emit_glyph(request, prepared, context);
        Ok(())
    }

    /// Paints an emoji glyph into the scene for the next frame at the current z-index.
    ///
    /// The y component of the origin is the baseline of the glyph.
    /// You should generally prefer to use the [`ShapedLine::paint`](crate::ShapedLine::paint) or
    /// [`WrappedLine::paint`](crate::WrappedLine::paint) methods in the [`TextSystem`](crate::TextSystem).
    /// This method is only useful if you need to paint a single emoji that has already been shaped.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_emoji(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: GlyphId,
        font_size: Pixels,
    ) -> Result<()> {
        let Some(context) = self.glyph_paint_context() else {
            return Ok(());
        };
        self.paint_emoji_in_line(origin, font_id, glyph_id, font_size, &context)
    }

    pub(crate) fn paint_emoji_in_line(
        &mut self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: GlyphId,
        font_size: Pixels,
        context: &GlyphPaintContext,
    ) -> Result<()> {
        let request = self.glyph_request(origin, font_id, glyph_id, font_size, crate::black(), true, false, context);
        self.paint_glyph_request(&request, context)
    }

    pub(super) fn static_text_grayscale(&self) -> bool {
        glyphs_require_grayscale_antialiasing(
            self.platform_window.background_appearance(), false, self.text_rendering_mode.get(), false,
        )
    }

    fn can_cull_static_text(&self, context: &GlyphPaintContext) -> bool {
        context.animation_id.is_none()
            && self.next_frame.painter.scroll_capture_index().is_none()
            && !self.next_frame.painter.is_capturing_blur()
            && self.visual_scale() == 1.0
    }

    /// A logical line box can miss a combining mark or a fallback font's ink.
    /// Only reject when all possible raster rectangles miss the current mask.
    pub(crate) fn glyph_line_is_clipped(
        &self, context: &GlyphPaintContext, layout: &std::sync::Arc<crate::LineLayout>,
        y: Pixels, line_height: Pixels, baseline: Pixels,
    ) -> bool {
        if !self.can_cull_static_text(context) {
            return false;
        }
        let clip = context.content_mask.bounds;
        if clip.is_empty() {
            return true;
        }
        let device_y = |y| self.visual_point(point(Pixels::ZERO, y)).y.0 * context.scale_factor;
        if device_y(y) < clip.bottom().0 && device_y(y + line_height) > clip.top().0 {
            return false;
        }
        let Some(ink) = self.text_system().line_ink(
            layout, context.raster_scale_factor, context.grayscale_antialiasing, true,
        ) else {
            return false;
        };
        // Keep the same addition order as glyph_request and glyph_clip_bounds.
        // Floor/ceil enclose emoji, integer and subpixel baseline quantization.
        let top = device_y(y + ink.offset_top + baseline);
        let bottom = device_y(y + ink.offset_bottom + baseline);
        let px = |value| downsample_raster_pixel(value, context.scene_text_raster_scale).0;
        top >= i32::MIN as f32 && bottom < i32::MAX as f32
            && (top.floor() + px(ink.top) >= clip.bottom().0
                || bottom.ceil() + px(ink.max_origin_y)
                    + px(DevicePixels(ink.max_height.0.saturating_add(1))) <= clip.top().0)
    }

    pub(crate) fn clipped_line_overhang(
        &self,
        context: &GlyphPaintContext,
        wrapped: &crate::WrappedLineLayout,
    ) -> Option<(Pixels, DevicePixels)> {
        let width = context.content_mask.bounds.size.width.0;
        if !self.can_cull_static_text(context)
            || wrapped.unwrapped_layout.width.0 * context.scale_factor
                <= width * (wrapped.wrap_boundaries.len() + 2) as f32
        {
            return None;
        }
        self.text_system().line_ink(
            &wrapped.unwrapped_layout,
            context.raster_scale_factor,
            context.grayscale_antialiasing, true,
        ).map(|ink| (ink.offset_x, ink.left))
    }

    pub(crate) fn glyph_suffix_is_clipped(
        &self, context: &GlyphPaintContext, x: Pixels, left: DevicePixels,
    ) -> bool {
        // The baseline never rounds below floor(x). The proof covers every
        // remaining glyph's render offset, raster origin and subpixel variant.
        let x = self.visual_point(point(x, Pixels::ZERO)).x.0 * context.scale_factor;
        x.is_finite() && x >= 0.0 && x < i32::MAX as f32
            && x.floor() + downsample_raster_pixel(left, context.scene_text_raster_scale).0
                >= context.content_mask.bounds.right().0
    }

    pub(crate) fn supports_glyph_batch(&self) -> bool {
        self.sprite_atlas.supports_parallel_glyphs()
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn glyph_request(
        &self,
        origin: Point<Pixels>,
        font_id: FontId,
        glyph_id: GlyphId,
        font_size: Pixels,
        color: Hsla,
        is_emoji: bool,
        is_cjk: bool,
        context: &GlyphPaintContext,
    ) -> GlyphPaintRequest {
        let visual_origin = self.visual_point(origin);
        let (baseline, subpixel_variant) = if is_emoji {
            (visual_origin.scale(context.scale_factor).map(|px| px.floor()), Point::default())
        } else {
            glyph_device_origin(visual_origin, Point::default(), context.scale_factor)
        };
        GlyphPaintRequest {
            baseline,
            color,
            opacity: 1.0,
            transform: None,
            ordered: false,
            params: RenderGlyphParams {
                font_id,
                glyph_id,
                font_size,
                subpixel_variant,
                scale_factor: context.raster_scale_factor,
                grayscale_antialiasing: is_emoji || context.grayscale_antialiasing,
                is_emoji,
                is_cjk: !is_emoji && is_cjk,
            },
        }
    }

    fn emit_glyph(
        &mut self,
        request: &GlyphPaintRequest,
        prepared: Option<PreparedGlyph>,
        context: &GlyphPaintContext,
    ) {
        let Some((raster_bounds, tile)) = prepared else { return };
        if !glyph_visible(request.placement(), raster_bounds, context) {
            return;
        }
        let bounds = Bounds {
            origin: raster_origin(request.baseline, raster_bounds, context),
            size: tile.bounds.size.map(|pixel| downsample_raster_pixel(pixel, context.scene_text_raster_scale)),
        };
        let primitive = glyph_sprite(request, bounds, tile, context);
        if request.ordered {
            self.next_frame.painter.insert_ordered_glyph(primitive);
        } else {
            self.next_frame.painter.insert_primitive(primitive);
        }
    }

    pub(crate) fn paint_glyph_batch(
        &mut self,
        requests: &[GlyphPaintRequest],
        context: &GlyphPaintContext,
        text: &Arc<TextSystem>,
        executor: &BackgroundExecutor,
    ) -> Result<()> {
        let mut bounds = SmallVec::<[Option<Bounds<DevicePixels>>; 32]>::from_elem(None, requests.len());
        text.cached_raster_bounds_batch(requests.iter().map(|request| &request.params), &mut bounds);
        // Avoid constructing atlas keys for a fully clipped batch. Unknown
        // bounds still need raster analysis, even when the baseline is outside.
        if requests.iter().zip(&bounds).all(|(request, bounds)| {
            bounds.is_some_and(|b| !glyph_visible(request.placement(), b, context))
        }) {
            return Ok(());
        }
        let keys: SmallVec<[Option<&RenderGlyphParams>; 32]> = requests.iter().zip(&bounds)
            .map(|(request, bounds)| {
                match *bounds {
                    Some(bounds) if glyph_visible(request.placement(), bounds, context) => Some(&request.params),
                    _ => None,
                }
            }).collect();
        let mut tiles = SmallVec::<[Option<AtlasTile>; 32]>::from_elem(None, requests.len());
        self.sprite_atlas.lookup_glyphs(&keys, &mut tiles);
        let mut ready = SmallVec::<[Option<PreparedGlyph>; 32]>::from_elem(None, requests.len());
        let mut misses = Vec::<GlyphBatchMiss>::new();
        for (index, request) in requests.iter().enumerate() {
            if let Some(bounds) = bounds[index] {
                if keys[index].is_none() {
                    continue;
                }
                if let Some(tile) = tiles[index] {
                    ready[index] = Some((bounds, tile));
                    continue;
                }
            }
            if let Some(miss) = misses.iter_mut().find(|miss| miss.params == request.params) {
                miss.indices.push(index);
                miss.placements.push(request.placement());
            } else {
                misses.push(GlyphBatchMiss {
                    params: request.params.clone(),
                    indices: smallvec::smallvec![index],
                    placements: smallvec::smallvec![request.placement()],
                });
            }
        }

        if misses.is_empty() {
            for (request, prepared) in requests.iter().zip(ready) {
                self.emit_glyph(request, prepared, context);
            }
            return Ok(());
        }

        // Only cold, distinct requests justify scheduling. Use the foreground
        // caller as one worker and reuse the existing platform executor.
        let workers = if misses.len() >= 8 {
            executor.num_cpus().min(4).min(misses.len() / 4).max(1)
        } else {
            1
        };
        let mut tasks = SmallVec::<[_; 3]>::new();
        let chunk_size = misses.len() / workers;
        for _ in 1..workers {
            let chunk = misses.split_off(misses.len() - chunk_size);
            let text = text.clone();
            let atlas = self.sprite_atlas.clone();
            let context = *context;
            tasks.push(executor.spawn(async move {
                prepare_misses(&text, atlas.as_ref(), chunk, context)
            }));
        }
        let local = prepare_misses(text, self.sprite_atlas.as_ref(), misses, *context);
        let results = if tasks.is_empty() {
            Vec::new()
        } else {
            executor.block(async {
                let mut results = Vec::new();
                for task in tasks {
                    results.push(task.await);
                }
                results
            })
        };
        for result in std::iter::once(local).chain(results) {
            for (indices, prepared) in result? {
                for index in indices {
                    ready[index] = prepared;
                }
            }
        }

        for (request, prepared) in requests.iter().zip(ready) {
            self.emit_glyph(request, prepared, context);
        }
        Ok(())
    }

    pub(super) fn scene_animation_id_for(
        &self,
        properties: &[crate::TransitionProperty],
    ) -> Option<SceneAnimationId> {
        self.scene_animation.and_then(|(animation_id, property)| {
            properties.contains(&property).then_some(animation_id)
        })
    }
}

fn glyph_sprite(
    request: &GlyphPaintRequest,
    bounds: Bounds<ScaledPixels>,
    tile: AtlasTile,
    context: &GlyphPaintContext,
) -> crate::scene::Primitive {
    let transformation = request
        .transform
        .map_or_else(TransformationMatrix::unit, |matrix| matrix.relative_to_bounds(bounds));
    let opacity = context.opacity * request.opacity;
    if request.params.is_emoji {
        PolychromeSprite {
            order: 0,
            sampling: if request.transform.is_some() { PolychromeSprite::TRANSFORMED_GLYPH } else { 0 },
            grayscale: false,
            animation_id: context.animation_id,
            bounds,
            corner_radii: Default::default(),
            content_mask: context.content_mask,
            tile,
            opacity,
            transformation,
        }
        .into()
    } else {
        MonochromeSprite {
            order: 0,
            pad: if request.transform.is_some() {
                MonochromeSpriteSampling::TransformedGlyph
            } else {
                MonochromeSpriteSampling::Glyph
            } as u32,
            animation_id: context.animation_id,
            bounds,
            content_mask: context.content_mask,
            color: request.color.opacity(opacity).into(),
            tile,
            transformation,
        }
        .into()
    }
}

// CoreText can append one raster pixel to each axis for subpixel coverage. Include that
// conservative guard on every platform, in raster rather than scene pixels, before atlas lookup.
fn glyph_clip_bounds(
    origin: Point<ScaledPixels>,
    raster_size: Size<DevicePixels>,
    scene_text_raster_scale: f32,
) -> Bounds<ScaledPixels> {
    Bounds {
        origin,
        size: raster_size.map(|value| {
            downsample_raster_pixel(
                DevicePixels(value.0.saturating_add(1)),
                scene_text_raster_scale,
            )
        }),
    }
}

// Match Painter's static primitive rejection before touching the atlas. Conservative raster
// bounds include glyph overhang and platform padding in the eventual sprite's coordinate space.
// Animated primitives reserve their entire clip: presentation can move them into view later.
fn glyph_is_clipped(
    bounds: Bounds<ScaledPixels>,
    clip: Bounds<ScaledPixels>,
    animation_id: Option<SceneAnimationId>,
) -> bool {
    animation_id.is_none() && bounds.intersect(&clip).is_empty()
}

fn glyphs_require_grayscale_antialiasing(
    background_appearance: WindowBackgroundAppearance,
    is_capturing_blur: bool,
    requested_mode: TextRenderingMode,
    has_geometry_animation: bool,
) -> bool {
    // Element blur captures and translucent windows do not have the opaque RGB destination that
    // ClearType-style coverage requires. They remain a hard grayscale veto regardless of the
    // application preference.
    // A retained moving glyph cannot preserve the LCD pixel phase of its raster. Select a real
    // grayscale atlas tile at commit time, including fill-forward bindings, so retargeting uses
    // the same raster throughout the motion instead of changing coverage between frames.
    if has_geometry_animation
        || is_capturing_blur
        || background_appearance != WindowBackgroundAppearance::Opaque
    {
        return true;
    }

    matches!(requested_mode, TextRenderingMode::Grayscale)
}

fn glyph_raster_scale_factor(device_scale_factor: f32, visual_scale: f32) -> Option<f32> {
    (visual_scale > 0.0).then_some(device_scale_factor * visual_scale)
}

#[inline]
fn downsample_raster_pixel(pixel: DevicePixels, scene_text_raster_scale: f32) -> ScaledPixels {
    ScaledPixels(pixel.0 as f32 / scene_text_raster_scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_clip_keeps_subpixel_guard_pixels_at_any_raster_scale() {
        let clip = Bounds::new(
            point(ScaledPixels(10.0), ScaledPixels(10.0)),
            size(ScaledPixels(20.0), ScaledPixels(20.0)),
        );
        for scale in [0.5, 1.0, 1.25, 2.0] {
            for origin in [(10.0 - 8.5 / scale, 12.0), (12.0, 10.0 - 8.5 / scale)] {
                let bounds = glyph_clip_bounds(
                    point(ScaledPixels(origin.0), ScaledPixels(origin.1)),
                    size(DevicePixels(8), DevicePixels(8)),
                    scale,
                );
                assert!(!glyph_is_clipped(bounds, clip, None));
            }
        }
    }

    #[test]
    fn glyph_clip_rejects_only_static_fully_excluded_raster_bounds() {
        let clip = Bounds::new(
            point(ScaledPixels(10.0), ScaledPixels(10.0)),
            size(ScaledPixels(20.0), ScaledPixels(20.0)),
        );
        for origin in [(-2.0, 12.0), (30.0, 12.0), (12.0, -2.0), (12.0, 30.0)] {
            let raster = Bounds::new(
                point(ScaledPixels(origin.0), ScaledPixels(origin.1)),
                size(ScaledPixels(8.0), ScaledPixels(8.0)),
            );
            assert!(glyph_is_clipped(raster, clip, None));
            assert!(!glyph_is_clipped(raster, clip, Some(SceneAnimationId(1))));
        }
        // Glyph overhang and fractional DPI placement may enter the clip even when its
        // logical origin is outside. Use raster geometry rather than line/element bounds.
        for origin in [(2.5, 12.0), (29.5, 12.0), (12.0, 2.5), (12.0, 29.5)] {
            let raster = Bounds::new(
                point(ScaledPixels(origin.0), ScaledPixels(origin.1)),
                size(ScaledPixels(8.0), ScaledPixels(8.0)),
            );
            assert!(!glyph_is_clipped(raster, clip, None));
        }
    }

    #[test]
    fn glyph_clip_agrees_with_scene_admission_for_static_and_animated_geometry() {
        let clip = Bounds::new(
            point(ScaledPixels(10.0), ScaledPixels(10.0)),
            size(ScaledPixels(20.0), ScaledPixels(20.0)),
        );
        for animation_id in [None, Some(SceneAnimationId(7))] {
            for x in [-12.0, 2.5, 10.0, 29.5, 30.0, 100.0] {
                for y in [-12.0, 2.5, 10.0, 29.5, 30.0, 100.0] {
                    let bounds = Bounds::new(
                        point(ScaledPixels(x), ScaledPixels(y)),
                        size(ScaledPixels(8.0), ScaledPixels(8.0)),
                    );
                    let mut painter = crate::scene::Painter::default();
                    painter.insert_primitive(Quad {
                        bounds,
                        content_mask: crate::ContentMask::new(clip),
                        animation_id,
                        ..Default::default()
                    });
                    assert_eq!(
                        glyph_is_clipped(bounds, clip, animation_id),
                        painter.quads.len() == 0,
                        "x={x} y={y} animation={animation_id:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn opaque_window_blur_capture_uses_grayscale_glyphs() {
        assert!(glyphs_require_grayscale_antialiasing(
            WindowBackgroundAppearance::Opaque,
            true,
            TextRenderingMode::Subpixel,
            false,
        ));
    }

    #[test]
    fn transparent_target_overrides_subpixel_request() {
        assert!(glyphs_require_grayscale_antialiasing(
            WindowBackgroundAppearance::Transparent,
            false,
            TextRenderingMode::Subpixel,
            false,
        ));
    }

    #[test]
    fn opaque_main_target_keeps_platform_default_glyph_policy() {
        assert!(!glyphs_require_grayscale_antialiasing(
            WindowBackgroundAppearance::Opaque,
            false,
            TextRenderingMode::PlatformDefault,
            false,
        ));
    }

    #[test]
    fn opaque_main_target_can_force_grayscale_glyphs() {
        assert!(glyphs_require_grayscale_antialiasing(
            WindowBackgroundAppearance::Opaque,
            false,
            TextRenderingMode::Grayscale,
            false,
        ));
    }

    #[test]
    fn retained_geometry_uses_grayscale_even_on_an_opaque_subpixel_target() {
        assert!(glyphs_require_grayscale_antialiasing(
            WindowBackgroundAppearance::Opaque,
            false,
            TextRenderingMode::Subpixel,
            true,
        ));
    }

    #[test]
    fn glyph_raster_scale_includes_element_visual_scale() {
        assert_eq!(glyph_raster_scale_factor(1.0, 1.02), Some(1.02));
        assert_eq!(glyph_raster_scale_factor(1.25, 1.02), Some(1.275));
        assert_eq!(glyph_raster_scale_factor(1.0, 0.0), None);
    }

    #[test]
    fn scene_text_oversampling_keeps_stable_primitive_geometry() {
        let scale = 1.25;
        let raster_origin = DevicePixels(-2);
        let raster_size = DevicePixels(10);

        assert_eq!(downsample_raster_pixel(raster_origin, scale).0, -1.6);
        assert_eq!(downsample_raster_pixel(raster_size, scale).0, 8.0);
        assert_eq!(downsample_raster_pixel(raster_size, scale).0 * scale, 10.0);
    }
}
