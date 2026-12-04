use crate::{
    App, Bounds, FontId, Half, Hsla, LineLayout, Pixels, Point, Result, ShapedGlyph,
    StrikethroughStyle, TextAlign, UnderlineStyle, Window, WrapBoundary, black, point, px, size,
};
use crate::window::GlyphPaintContext;

use super::DecorationRun;
use super::alignment::{aligned_origin_x, snap_baseline_offset_to_device_pixels};
use super::background::max_background_padding;

const MIN_BATCH_GLYPHS: usize = 16;

pub(super) fn line(
    origin: Point<Pixels>,
    layout: &LineLayout,
    line_height: Pixels,
    align: TextAlign,
    align_width: Option<Pixels>,
    decoration_runs: &[DecorationRun],
    wrap_boundaries: &[WrapBoundary],
    window: &mut Window,
    cx: &mut App,
) -> Result<()> {
    let background_padding = max_background_padding(decoration_runs);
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
        let glyph_context = window.glyph_paint_context();
        // Short labels and table cells with one style can skip per-glyph
        // wrap and decoration state. Keep position accumulation identical
        // because a rounding difference can move a glyph's raster origin.
        if wrap_boundaries.is_empty()
            && let ([style], [run]) = (decoration_runs, layout.runs.as_slice())
            && style.underline.is_none()
            && style.strikethrough.is_none()
            && style.len as usize == layout.len
            && run.glyphs.len() < MIN_BATCH_GLYPHS
            && run.glyphs.first().is_some_and(|glyph| glyph.index < layout.len)
        {
            if let Some(context) = glyph_context.as_ref() {
                let mut glyph_origin = point(
                    aligned_origin_x(origin, align_width.unwrap_or(layout.width), px(0.), &align, layout, None),
                    origin.y,
                );
                let baseline = point(px(0.), snap_baseline_offset_to_device_pixels(
                    origin.y, baseline_offset.y, scale_factor,
                ));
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
        let has_line_decoration = decoration_runs.iter().any(|run| {
            run.underline.is_some() || run.strikethrough.is_some()
        });
        // Decorations interleave with glyph primitives; keep their original
        // ordered path. Plain long lines can prepare bounded glyph batches.
        let batch_glyphs = !has_line_decoration
            && window.supports_glyph_batch()
            && layout.runs.iter().map(|run| run.glyphs.len()).sum::<usize>() >= MIN_BATCH_GLYPHS;
        let mut glyph_batch = smallvec::SmallVec::<[crate::window::GlyphPaintRequest; 32]>::new();
        let mut decoration_runs = decoration_runs.iter();
        let mut wraps = wrap_boundaries.iter().peekable();
        let mut run_end = 0;
        let mut color = black();
        let mut current_underline: Option<(Point<Pixels>, UnderlineStyle)> = None;
        let mut current_strikethrough: Option<(Point<Pixels>, StrikethroughStyle)> = None;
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
        let mut snapped_baseline_offset_y =
            snap_baseline_offset_to_device_pixels(glyph_origin.y, baseline_offset.y, scale_factor);
        let mut prev_glyph_position = Point::default();
        let mut max_glyph_size = size(px(0.), px(0.));
        let mut first_glyph_x = origin.x;
        for (run_ix, run) in layout.runs.iter().enumerate() {
            if has_line_decoration {
                max_glyph_size = text_system.bounding_box(run.font_id, layout.font_size).size;
            }

            for (glyph_ix, glyph) in run.glyphs.iter().enumerate() {
                glyph_origin.x += glyph.position.x - prev_glyph_position.x;
                if glyph_ix == 0 && run_ix == 0 {
                    first_glyph_x = glyph_origin.x;
                }

                if wraps.peek() == Some(&&WrapBoundary { run_ix, glyph_ix }) {
                    wraps.next();
                    if let Some((underline_origin, underline_style)) = current_underline.as_mut() {
                        if glyph_origin.x == underline_origin.x {
                            underline_origin.x -= max_glyph_size.width.half();
                        };
                        window.paint_underline(
                            *underline_origin,
                            glyph_origin.x - underline_origin.x,
                            underline_style,
                        );
                        underline_origin.x = origin.x;
                        underline_origin.y += line_height;
                    }
                    if let Some((strikethrough_origin, strikethrough_style)) =
                        current_strikethrough.as_mut()
                    {
                        if glyph_origin.x == strikethrough_origin.x {
                            strikethrough_origin.x -= max_glyph_size.width.half();
                        };
                        window.paint_strikethrough(
                            *strikethrough_origin,
                            glyph_origin.x - strikethrough_origin.x,
                            strikethrough_style,
                        );
                        strikethrough_origin.x = origin.x;
                        strikethrough_origin.y += line_height;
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

                let mut finished_underline: Option<(Point<Pixels>, UnderlineStyle)> = None;
                let mut finished_strikethrough: Option<(Point<Pixels>, StrikethroughStyle)> = None;
                if glyph.index >= run_end {
                    let mut style_run = decoration_runs.next();

                    // ignore style runs that apply to a partial glyph
                    while let Some(run) = style_run {
                        if glyph.index < run_end + (run.len as usize) {
                            break;
                        }
                        run_end += run.len as usize;
                        style_run = decoration_runs.next();
                    }

                    if let Some(style_run) = style_run {
                        if let Some((_, underline_style)) = &mut current_underline
                            && style_run.underline.as_ref() != Some(underline_style)
                        {
                            finished_underline = current_underline.take();
                        }
                        if let Some(run_underline) = style_run.underline.as_ref() {
                            if current_underline.is_none() {
                                current_underline = Some((
                                    point(
                                        glyph_origin.x,
                                        glyph_origin.y
                                            + baseline_offset.y
                                            + (layout.descent * 0.618),
                                    ),
                                    UnderlineStyle {
                                        color: Some(run_underline.color.unwrap_or(style_run.color)),
                                        thickness: run_underline.thickness,
                                        wavy: run_underline.wavy,
                                    },
                                ));
                            }
                        }
                        if let Some((_, strikethrough_style)) = &mut current_strikethrough
                            && style_run.strikethrough.as_ref() != Some(strikethrough_style)
                        {
                            finished_strikethrough = current_strikethrough.take();
                        }
                        if let Some(run_strikethrough) = style_run.strikethrough.as_ref() {
                            if current_strikethrough.is_none() {
                                current_strikethrough = Some((
                                    point(
                                        glyph_origin.x,
                                        glyph_origin.y
                                            + (((layout.ascent * 0.5) + baseline_offset.y) * 0.5),
                                    ),
                                    StrikethroughStyle {
                                        color: Some(
                                            run_strikethrough.color.unwrap_or(style_run.color),
                                        ),
                                        thickness: run_strikethrough.thickness,
                                    },
                                ));
                            }
                        }

                        run_end += style_run.len as usize;
                        color = style_run.color;
                    } else {
                        run_end = layout.len;
                        finished_underline = current_underline.take();
                        finished_strikethrough = current_strikethrough.take();
                    }
                }

                if let Some((mut underline_origin, underline_style)) = finished_underline {
                    if underline_origin.x == glyph_origin.x {
                        underline_origin.x -= max_glyph_size.width.half();
                    };
                    window.paint_underline(
                        underline_origin,
                        glyph_origin.x - underline_origin.x,
                        &underline_style,
                    );
                }

                if let Some((mut strikethrough_origin, strikethrough_style)) =
                    finished_strikethrough
                {
                    if strikethrough_origin.x == glyph_origin.x {
                        strikethrough_origin.x -= max_glyph_size.width.half();
                    };
                    window.paint_strikethrough(
                        strikethrough_origin,
                        glyph_origin.x - strikethrough_origin.x,
                        &strikethrough_style,
                    );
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
                            window.paint_glyph_batch(&glyph_batch, context, text_system, cx.background_executor())?;
                            glyph_batch.clear();
                        }
                    } else {
                        paint_scalar_glyph(window, glyph_paint_origin, run.font_id, glyph, color, context)?;
                    }
                }
            }
        }

        if !glyph_batch.is_empty() && let Some(context) = glyph_context.as_ref() {
            window.paint_glyph_batch(&glyph_batch, context, text_system, cx.background_executor())?;
        }

        let mut last_line_end_x = first_glyph_x + layout.width;
        if let Some(boundary) = wrap_boundaries.last() {
            let run = &layout.runs[boundary.run_ix];
            let glyph = &run.glyphs[boundary.glyph_ix];
            last_line_end_x -= glyph.position.x;
        }

        if let Some((mut underline_start, underline_style)) = current_underline.take() {
            if last_line_end_x == underline_start.x {
                underline_start.x -= max_glyph_size.width.half()
            };
            window.paint_underline(
                underline_start,
                last_line_end_x - underline_start.x,
                &underline_style,
            );
        }

        if let Some((mut strikethrough_start, strikethrough_style)) = current_strikethrough.take() {
            if last_line_end_x == strikethrough_start.x {
                strikethrough_start.x -= max_glyph_size.width.half()
            };
            window.paint_strikethrough(
                strikethrough_start,
                last_line_end_x - strikethrough_start.x,
                &strikethrough_style,
            );
        }

        Ok(())
    })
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
