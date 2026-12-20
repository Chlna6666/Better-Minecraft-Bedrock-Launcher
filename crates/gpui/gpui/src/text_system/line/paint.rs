use crate::window::GlyphPaintContext;
use crate::{
    App, Bounds, FontId, Half, Hsla, LineLayout, Pixels, Point, Result, ShapedGlyph, TextAlign,
    TextBackgroundPadding, Window, WrapBoundary, black, point, px, size,
};

use super::DecorationRun;
use super::alignment::{aligned_origin_x, snap_baseline_offset_to_device_pixels};
use super::background::{max_background_padding, paint_text_background};

const MIN_BATCH_GLYPHS: usize = 16;

// Both passes must traverse exactly the same clusters, wraps and style boundaries.
// Specialize the hot glyph path so it doesn't test for backgrounds per glyph.
pub(super) fn line<const BACKGROUND: bool>(
    origin: Point<Pixels>,
    layout: &LineLayout,
    line_height: Pixels,
    align: TextAlign,
    align_width: Option<Pixels>,
    decoration_runs: &[DecorationRun],
    wrapped: Option<&crate::WrappedLineLayout>,
    window: &mut Window,
    cx: &mut App,
) -> Result<()> {
    let wrap_boundaries: &[WrapBoundary] = wrapped.map_or(&[], |line| &line.wrap_boundaries);
    let background_padding = if BACKGROUND {
        if !decoration_runs
            .iter()
            .any(|run| run.background_color.is_some())
        {
            return Ok(());
        }
        TextBackgroundPadding::default()
    } else {
        max_background_padding(decoration_runs)
    };
    let line_bounds = Bounds::new(
        point(origin.x - background_padding.left, origin.y),
        size(
            layout.width + background_padding.left + background_padding.right,
            line_height * (wrap_boundaries.len() as f32 + 1.),
        ),
    );
    window.paint_layer(line_bounds, |window| {
        let scale_factor = window.scale_factor();
        let padding_top = (line_height - layout.ascent - layout.descent) / 2.;
        let baseline_offset = point(px(0.), padding_top + layout.ascent);
        let glyph_context = if BACKGROUND {
            None
        } else {
            window.glyph_paint_context()
        };
        let has_line_decoration = BACKGROUND
            || decoration_runs
                .iter()
                .any(|run| run.underline.is_some() || run.strikethrough.is_some());
        let baseline_y = snap_baseline_offset_to_device_pixels(origin.y, baseline_offset.y, scale_factor);
        if !has_line_decoration && wrap_boundaries.is_empty()
            && let (Some(wrapped), Some(context)) = (wrapped, &glyph_context)
            && window.glyph_line_is_clipped(
                context, &wrapped.unwrapped_layout, origin.y, line_height, baseline_y,
            )
        {
            return Ok(());
        }
        // Short labels and table cells with one style can skip per-glyph
        // wrap and decoration state. Keep position accumulation identical
        // because a rounding difference can move a glyph's raster origin.
        if !BACKGROUND
            && wrap_boundaries.is_empty()
            && let ([style], [run]) = (decoration_runs, layout.runs.as_slice())
            && style.underline.is_none()
            && style.strikethrough.is_none()
            && style.len as usize == layout.len
            && run.glyphs.len() < MIN_BATCH_GLYPHS
            && run
                .glyphs
                .first()
                .is_some_and(|glyph| glyph.index < layout.len)
        {
            if let Some(context) = glyph_context.as_ref() {
                let mut glyph_origin = point(
                    aligned_origin_x(
                        origin,
                        align_width.unwrap_or(layout.width),
                        px(0.),
                        &align,
                        layout,
                        None,
                    ),
                    origin.y,
                );
                let baseline = point(px(0.), baseline_y);
                let mut previous_x = Pixels::ZERO;
                for glyph in &run.glyphs {
                    glyph_origin.x += glyph.position.x - previous_x;
                    previous_x = glyph.position.x;
                    let position = glyph_origin + glyph.render_offset + baseline;
                    paint_scalar_glyph(window, position, run.font_id, glyph, style.color, context)?;
                }
            }
            return Ok(());
        }
        // Decorations interleave with glyph primitives; keep their original
        // ordered path. Plain long lines can prepare bounded glyph batches.
        let batch_glyphs = !has_line_decoration
            && window.supports_glyph_batch()
            && layout
                .runs
                .iter()
                .map(|run| run.glyphs.len())
                .sum::<usize>()
                >= MIN_BATCH_GLYPHS;
        let overhang = if batch_glyphs && layout.len >= 1024
            && let Some(wrapped) = wrapped
            && let Some(context) = &glyph_context
        {
            window.clipped_line_overhang(context, wrapped)
        } else {
            None
        };
        let mut glyph_batch = smallvec::SmallVec::<[crate::window::GlyphPaintRequest; 32]>::new();
        let mut decoration_runs = decoration_runs.iter();
        let mut wraps = wrap_boundaries.iter().peekable();
        let mut run_end = 0;
        let mut color = black();
        let mut underline = Span::new(Window::paint_underline);
        let mut strike = Span::new(Window::paint_strikethrough);
        let mut background = Span::new(|window, start, width, &(color, radius, padding)| {
            paint_text_background(
                window,
                Bounds::new(start, size(width, line_height)),
                color,
                radius,
                padding,
                line_height,
                layout.ascent + layout.descent,
            );
        });
        let text_system = cx.text_system();
        let mut glyph_origin = point(
            aligned_origin_x(
                origin,
                align_width.unwrap_or(layout.width),
                px(0.0),
                &align,
                layout,
                wraps.peek(),
            ),
            origin.y,
        );
        let mut snapped_baseline_offset_y = baseline_y;
        let mut prev_glyph_position = Point::default();
        let mut glyph_width = Pixels::ZERO;
        let mut first_glyph_x = origin.x;
        'runs: for (run_ix, run) in layout.runs.iter().enumerate() {
            if has_line_decoration {
                glyph_width = text_system
                    .bounding_box(run.font_id, layout.font_size)
                    .size
                    .width;
            }

            for (glyph_ix, glyph) in run.glyphs.iter().enumerate() {
                glyph_origin.x += glyph.position.x - prev_glyph_position.x;
                if !BACKGROUND && glyph_ix == 0 && run_ix == 0 {
                    first_glyph_x = glyph_origin.x;
                }

                if wraps.peek() == Some(&&WrapBoundary { run_ix, glyph_ix }) {
                    wraps.next();
                    if BACKGROUND {
                        background.wrap(window, glyph_origin.x, glyph_width, origin.x, line_height);
                    } else if has_line_decoration {
                        underline.wrap(window, glyph_origin.x, glyph_width, origin.x, line_height);
                        strike.wrap(window, glyph_origin.x, glyph_width, origin.x, line_height);
                    }
                    glyph_origin.x = aligned_origin_x(
                        origin,
                        align_width.unwrap_or(layout.width),
                        glyph.position.x,
                        &align,
                        layout,
                        wraps.peek(),
                    );
                    glyph_origin.y += line_height;
                    snapped_baseline_offset_y = snap_baseline_offset_to_device_pixels(
                        glyph_origin.y,
                        baseline_offset.y,
                        scale_factor,
                    );
                }
                prev_glyph_position = glyph.position;

                if glyph.index >= run_end {
                    // A style can end in the middle of a cluster. Skip it without
                    // creating a zero-width decoration for that partial glyph.
                    let style = decoration_runs.find(|run| {
                        run_end += run.len as usize;
                        glyph.index < run_end
                    });
                    if let Some(style) = style {
                        color = style.color;
                    } else {
                        run_end = layout.len;
                    }
                    if BACKGROUND {
                        let fill = style.and_then(|run| {
                            Some((
                                run.background_color?,
                                run.background_corner_radius,
                                run.background_padding,
                            ))
                        });
                        background.change(window, glyph_origin.x, glyph_width, fill, |fill| {
                            (glyph_origin, fill)
                        });
                    } else if has_line_decoration {
                        underline.change(
                            window,
                            glyph_origin.x,
                            glyph_width,
                            style.and_then(|run| run.underline),
                            |mut style| {
                                style.color.get_or_insert(color);
                                let y =
                                    glyph_origin.y + baseline_offset.y + (layout.descent * 0.618);
                                (point(glyph_origin.x, y), style)
                            },
                        );
                        strike.change(
                            window,
                            glyph_origin.x,
                            glyph_width,
                            style.and_then(|run| run.strikethrough),
                            |mut style| {
                                style.color.get_or_insert(color);
                                let y = glyph_origin.y
                                    + (((layout.ascent * 0.5) + baseline_offset.y) * 0.5);
                                (point(glyph_origin.x, y), style)
                            },
                        );
                    }
                }

                let glyph_paint_origin = glyph_origin
                    + point(glyph.render_offset.x, glyph.render_offset.y)
                    + point(px(0.), snapped_baseline_offset_y);

                if let Some(context) = glyph_context.as_ref() {
                    if batch_glyphs {
                        glyph_batch.push(window.glyph_request(
                            glyph_paint_origin,
                            run.font_id,
                            glyph.id,
                            glyph.font_size,
                            color,
                            glyph.is_emoji,
                            glyph.uses_stable_vertical_raster_frame(),
                            context,
                        ));
                        if glyph_batch.len() == 32 {
                            window.paint_glyph_batch(
                                &glyph_batch,
                                context,
                                text_system,
                                cx.background_executor(),
                            )?;
                            glyph_batch.clear();
                            if let Some((offset, left)) = overhang
                                && wraps.peek().is_none()
                                && window.glyph_suffix_is_clipped(context, glyph_origin.x + offset, left)
                            {
                                break 'runs;
                            }
                        }
                    } else {
                        paint_scalar_glyph(
                            window,
                            glyph_paint_origin,
                            run.font_id,
                            glyph,
                            color,
                            context,
                        )?;
                    }
                }
            }
        }

        if !glyph_batch.is_empty()
            && let Some(context) = glyph_context.as_ref()
        {
            window.paint_glyph_batch(
                &glyph_batch,
                context,
                text_system,
                cx.background_executor(),
            )?;
        }

        let mut last_line_end_x = first_glyph_x + layout.width;
        if let Some(boundary) = wrap_boundaries.last() {
            let run = &layout.runs[boundary.run_ix];
            let glyph = &run.glyphs[boundary.glyph_ix];
            last_line_end_x -= glyph.position.x;
        }

        if BACKGROUND {
            background.paint_to(window, last_line_end_x, glyph_width);
        } else if has_line_decoration {
            underline.paint_to(window, last_line_end_x, glyph_width);
            strike.paint_to(window, last_line_end_x, glyph_width);
        }
        Ok(())
    })
}

// Underlines, strikethroughs and backgrounds share span geometry, including
// the half-glyph fallback for a zero-advance cluster.
struct Span<T, F> {
    active: Option<(Point<Pixels>, T)>,
    paint: F,
}

impl<T: PartialEq, F: Fn(&mut Window, Point<Pixels>, Pixels, &T)> Span<T, F> {
    fn new(paint: F) -> Self {
        Self {
            active: None,
            paint,
        }
    }

    fn paint_to(&self, window: &mut Window, end: Pixels, glyph_width: Pixels) {
        if let Some((start, style)) = &self.active {
            let mut start = *start;
            if start.x == end {
                start.x -= glyph_width.half();
            }
            (self.paint)(window, start, end - start.x, style);
        }
    }

    fn wrap(
        &mut self,
        window: &mut Window,
        end: Pixels,
        glyph_width: Pixels,
        x: Pixels,
        height: Pixels,
    ) {
        self.paint_to(window, end, glyph_width);
        if let Some((start, _)) = &mut self.active {
            start.x = x;
            start.y += height;
        }
    }

    fn change(
        &mut self,
        window: &mut Window,
        end: Pixels,
        glyph_width: Pixels,
        next: Option<T>,
        start: impl FnOnce(T) -> (Point<Pixels>, T),
    ) {
        if self.active.as_ref().map(|(_, style)| style) != next.as_ref() {
            self.paint_to(window, end, glyph_width);
            self.active = next.map(start);
        }
    }
}

#[inline]
fn paint_scalar_glyph(
    window: &mut Window,
    position: Point<Pixels>,
    font: FontId,
    glyph: &ShapedGlyph,
    color: Hsla,
    context: &GlyphPaintContext,
) -> Result<()> {
    if glyph.is_emoji {
        window.paint_emoji_in_line(position, font, glyph.id, glyph.font_size, context)
    } else {
        window.paint_glyph_in_line(
            position,
            font,
            glyph.id,
            glyph.font_size,
            color,
            glyph.uses_stable_vertical_raster_frame(),
            context,
        )
    }
}
