use super::*;

/// A visual transform applied around a shaped glyph's baseline.
///
/// A point relative to the glyph baseline is first offset by `-pivot`, then scaled
/// and rotated, then offset by `pivot + translation`. To share an anchor across
/// several glyphs, pass the same anchor minus each glyph's own baseline as its pivot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphTransform {
    /// Pivot relative to the glyph baseline, in layout pixels.
    pub pivot: Point<Pixels>,
    /// Translation after scaling and rotation, in layout pixels.
    pub translation: Point<Pixels>,
    /// Uniform visual scale. Zero hides the glyph.
    pub scale: f32,
    /// Clockwise rotation.
    pub rotation: crate::Radians,
}

impl Default for GlyphTransform {
    fn default() -> Self {
        Self {
            pivot: Point::default(),
            translation: Point::default(),
            scale: 1.0,
            rotation: crate::Radians(0.0),
        }
    }
}

impl GlyphTransform {
    fn matrix(self, baseline: Point<ScaledPixels>, layout_to_device: f32) -> TransformationMatrix {
        let pivot = baseline + self.pivot.scale(layout_to_device);
        let translation = self.translation.scale(layout_to_device);
        let mut matrix = TransformationMatrix::unit()
            .rotate(self.rotation)
            .scale(size(self.scale, self.scale));
        let offset = pivot - matrix.apply_scaled(pivot) + translation;
        matrix.translation = [offset.x.0, offset.y.0];
        matrix
    }

    fn is_valid(self) -> bool {
        self.scale >= 0.0
            && [
                self.scale,
                self.rotation.0,
                self.pivot.x.0,
                self.pivot.y.0,
                self.translation.x.0,
                self.translation.y.0,
            ]
            .into_iter()
            .all(f32::is_finite)
    }
}

/// An already shaped glyph and its paint attributes.
///
/// Build entries in the order of the shaped runs and glyphs. Each entry retains
/// the identity and raster size of the shaped glyph.
#[derive(Clone, Copy, Debug)]
pub struct ShapedGlyphPaint {
    font_id: FontId,
    glyph_id: GlyphId,
    font_size: Pixels,
    is_emoji: bool,
    stable_vertical_raster_frame: bool,
    baseline: Point<Pixels>,
    color: Hsla,
    opacity: f32,
    transform: Option<GlyphTransform>,
}

impl ShapedGlyphPaint {
    /// Creates an entry with native sampling and full opacity.
    ///
    /// Use the `font_id` from the containing shaped run. The baseline is in window
    /// layout coordinates, with wrapping, alignment, and both components of
    /// `glyph.render_offset` already applied. For wrapped text, subtract the
    /// first glyph's x at the wrap boundary and include the row's alignment
    /// offset. GPUI centers ascent and descent in the line height and snaps
    /// the resulting baseline to device pixels before applying the render offset.
    /// `color` applies to monochrome glyphs.
    pub fn new(
        font_id: FontId,
        glyph: &crate::ShapedGlyph,
        baseline: Point<Pixels>,
        color: Hsla,
    ) -> Self {
        Self {
            font_id,
            glyph_id: glyph.id,
            font_size: glyph.font_size,
            is_emoji: glyph.is_emoji,
            stable_vertical_raster_frame: glyph.uses_stable_vertical_raster_frame(),
            baseline,
            color,
            opacity: 1.0,
            transform: None,
        }
    }

    /// Multiplies the glyph's alpha by an opacity clamped to `0..=1`.
    pub fn opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }

    /// Applies the transform independently of shaping and rasterization.
    ///
    /// Use an explicit identity transform at animation endpoints to keep the same
    /// grayscale raster and sampling as the other frames.
    pub fn transform(mut self, transform: GlyphTransform) -> Self {
        self.transform = Some(transform);
        self
    }
}

impl Window {
    /// Paints shaped glyphs in slice order within the current clip and opacity.
    ///
    /// Call from the paint phase. The transformation changes the drawn glyph only.
    /// Font fallback, wrap, alignment, and cluster membership come from shaping.
    ///
    /// # Errors
    ///
    /// Returns an error for a negative scale, non-finite geometry or opacity, or
    /// a rasterization error. If rasterization fails, earlier glyphs may already
    /// have been submitted.
    pub fn paint_shaped_glyphs(&mut self, glyphs: &[ShapedGlyphPaint]) -> Result<()> {
        for glyph in glyphs {
            anyhow::ensure!(
                glyph.baseline.x.0.is_finite()
                    && glyph.baseline.y.0.is_finite()
                    && glyph.opacity.is_finite()
                    && glyph.transform.is_none_or(GlyphTransform::is_valid),
                "invalid shaped glyph paint geometry or opacity"
            );
        }
        let Some(context) = self.glyph_paint_context() else {
            return Ok(());
        };
        let executor = self.glyph_executor.clone();
        let text = Arc::clone(self.text_system());
        let parallel = self.supports_glyph_batch();
        for chunk in glyphs.chunks(32) {
            let requests: SmallVec<[GlyphPaintRequest; 32]> = chunk
                .iter()
                .filter(|glyph| {
                    glyph.opacity > 0.0
                        && glyph
                            .transform
                            .is_none_or(|transform| transform.scale > 0.0)
                })
                .map(|glyph| self.shaped_glyph_request(glyph, &context))
                .collect();
            if parallel {
                self.paint_glyph_batch(&requests, &context, &text, &executor)?;
            } else {
                for request in &requests {
                    self.paint_glyph_request(request, &context)?;
                }
            }
        }
        Ok(())
    }

    fn shaped_glyph_request(
        &self,
        glyph: &ShapedGlyphPaint,
        context: &GlyphPaintContext,
    ) -> GlyphPaintRequest {
        let mut request = self.glyph_request(
            glyph.baseline,
            glyph.font_id,
            glyph.glyph_id,
            glyph.font_size,
            glyph.color,
            glyph.is_emoji,
            glyph.stable_vertical_raster_frame,
            context,
        );
        request.ordered = true;
        request.opacity = glyph.opacity.min(1.0);
        if let Some(transform) = glyph.transform {
            request.params.grayscale_antialiasing = true;
            request.transform = Some(
                transform.matrix(
                    self.visual_point(glyph.baseline)
                        .scale(context.scale_factor),
                    self.visual_scale() * context.scale_factor,
                ),
            );
        }
        request
    }
}

#[cfg(test)]
mod tests;
