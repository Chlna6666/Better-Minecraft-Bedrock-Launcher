use crate::{
    App, Bounds, LayoutId, Pixels, Point, SharedString, Size, TextOverflow, TextRun,
    TextStyle, TextRunCursor, WhiteSpace, Window, WrappedLine, WrappedLineLayout, push_decoration_run,
};
use smallvec::SmallVec;
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    rc::Rc,
    sync::Arc,
};
use util::ResultExt;

/// The Layout for TextElement. This can be used to map indices to pixels and vice versa.
#[derive(Default, Clone)]
pub struct TextLayout(Rc<RefCell<Option<TextLayoutInner>>>);

struct TextLayoutInner {
    cache_key: u64,
    paint_key: u64,
    len: usize,
    lines: SmallVec<[WrappedLine; 1]>,
    line_height: Pixels,
    wrap_width: Option<Pixels>,
    wraps: bool,
    truncate_width: Option<Pixels>,
    size: Size<Pixels>,
    bounds: Option<Bounds<Pixels>>,
}

impl TextLayoutInner {
    fn line_at(&self, mut index: usize) -> Option<(&WrappedLine, usize, Point<Pixels>)> {
        let mut origin = self.bounds.expect("prepaint has not been performed").origin;
        for line in &self.lines {
            if index <= line.len() {
                return Some((line, index, origin));
            }
            index -= line.len() + 1;
            origin.y += line.size(self.line_height).height;
        }
        None
    }
}

impl TextLayout {
    /// Plain text adopts the native layout node's state. It never enters
    /// the general ElementState table or its per-frame state-access log.
    pub(super) fn layout_plain(
        text: SharedString,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self) {
        let state = window.previous_plain_text().unwrap_or_default();
        // The native request checks both the actual state and its identity.
        // Even a freshly allocated state can publish its identity immediately.
        let layout_id = state.layout(text, None, false, window, cx);
        window.set_plain_text(layout_id, state.clone());
        (layout_id, state)
    }

    /// Requests the text's layout node.
    ///
    /// `require_measure` must be set when the caller's `TextLayout` state is not carried from
    /// the last frame: the measured lines live in that state, so a cache hit that skips the
    /// measure closure would leave prepaint with nothing to draw.
    pub(super) fn layout(
        &self,
        text: SharedString,
        runs: Option<Vec<TextRun>>,
        require_measure: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> LayoutId {
        let text_style = window.text_style_rc();
        let font_size = text_style.font_size.to_pixels(window.rem_size());
        let line_height = text_style
            .line_height
            .to_pixels(font_size.into(), window.rem_size());

        // Fast's plain text path keeps the shared style and defers creation
        // of its single run until shaping or decoration refresh is necessary.
        let geometry_key = text_layout_cache_key(&text, runs.as_deref(), &text_style, font_size, line_height);
        // Adding fonts can change fallback, glyph advances and line breaks
        // even when the string and its requested font are unchanged.
        let cache_key = text_layout_measurement_key(geometry_key, window.text_system().font_generation());
        let paint_key = text_layout_paint_key(runs.as_deref(), &text_style, text.len());

        // Most UI text never uses truncation. When only paint decorations change, refresh the
        // DecorationRun sidecar in place and keep the measured/wrapped/shaped geometry intact.
        // This makes theme/color animation skip the measured-layout closure entirely instead of
        // calling shape_text again just to recover the same Arc<WrappedLineLayout> from its cache.
        // Truncation remains conservative because its synthetic suffix can change run boundaries.
        let mut paint_refresh_failed = false;
        if text_style.text_overflow.is_none() {
            let mut element_state = self.0.borrow_mut();
            if let Some(text_layout) = element_state.as_mut()
                && text_layout.cache_key == cache_key
                && text_layout.paint_key != paint_key
            {
                let plain;
                let paint_runs = match runs.as_deref() {
                    Some(runs) => runs,
                    None => {
                        plain = [text_style.to_run(text.len())];
                        &plain
                    }
                };
                if refresh_cached_decoration_runs(&text, &mut text_layout.lines, paint_runs) {
                    text_layout.paint_key = paint_key;
                } else {
                    paint_refresh_failed = true;
                }
            }
        }

        // Without wrapping or truncation the measure function is independent
        // of all Taffy constraints. Prepare the current paint state first,
        // then key the pure size leaf by its measured geometry rather than
        // its text. Changing a label without changing its size need not
        // invalidate the ancestors' layout.
        let intrinsic_only = text_style.white_space == WhiteSpace::Nowrap
            && text_style.text_overflow.is_none()
            && crate::fast::layout_key::layout_key(window).is_some();

        let matched_size = self.0.borrow().as_ref().and_then(|layout| {
            (layout.cache_key == cache_key && layout.paint_key == paint_key)
                .then_some((layout.size, layout.wrap_width, layout.truncate_width))
        });
        if intrinsic_only && let Some((size, None, None)) = matched_size {
            // The exact content, style, and font-generation keys were
            // verified above; reuse the settled size without preparing a
            // measure closure that could only return it.
            return window.request_intrinsic_text_size(size);
        }
        let state_ready = matched_size.is_some();
        let replayable_measure = text_style.text_overflow.is_none();
        let measurement_key = (!require_measure).then(|| crate::layout::MeasurementKey::Text {
            state: Rc::as_ptr(&self.0) as usize,
            geometry: cache_key,
            paint: paint_key,
            geometry_only: replayable_measure && !paint_refresh_failed,
        });

        let mut measure = {
            let element_state = self.clone();

            move |known_dimensions: Size<Option<Pixels>>,
                  available_space: Size<crate::AvailableSpace>,
                  window: &mut Window,
                  cx: &mut App| {
                let available = match available_space.width {
                    crate::AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                };
                let wrap_width = if text_style.white_space == WhiteSpace::Normal {
                    known_dimensions.width.or(available)
                } else {
                    None
                };
                let suffix = text_style.text_overflow.as_ref().map(|TextOverflow::Truncate(s)| s);
                let truncate_width = suffix.and_then(|_| {
                    known_dimensions.width.or_else(|| available.map(|w| w * text_style.line_clamp.unwrap_or(1)))
                });

                if let Some(text_layout) = element_state.0.borrow().as_ref()
                    && text_layout.cache_key == cache_key
                    && text_layout.paint_key == paint_key
                    && wrap_width == text_layout.wrap_width
                    && truncate_width == text_layout.truncate_width
                {
                    return text_layout.size;
                }

                // A measurement may run for several Taffy constraints. The
                // original input runs must not be shortened by an earlier
                // truncation probe. Only a truncating probe needs owned runs.
                let plain;
                let mut shape_runs: Cow<'_, [TextRun]> = match runs.as_deref() {
                    Some(runs) => Cow::Borrowed(runs),
                    None => {
                        plain = [text_style.to_run(text.len())];
                        Cow::Borrowed(&plain)
                    }
                };
                let text = if let (Some(truncate_width), Some(suffix)) = (truncate_width, suffix) {
                    let mut line_wrapper = {
                        let _work = crate::window::element_work::begin_named(
                            "text_wrapper_acquire",
                            crate::window::element_work::ElementWorkPhase::Layout,
                        );
                        cx.text_system().line_wrapper(text_style.font(), font_size)
                    };
                    let _work = crate::window::element_work::begin_named(
                        "text_truncate",
                        crate::window::element_work::ElementWorkPhase::Layout,
                    );
                    line_wrapper.truncate_line(
                        text.clone(),
                        truncate_width,
                        suffix,
                        shape_runs.to_mut(),
                    )
                } else {
                    text.clone()
                };
                let len = text.len();

                // Geometry changes and truncation-dependent paint changes reach this path. The
                // LineLayoutCache still reuses shaped glyph geometry when its font identity matches.
                let shaped = {
                    let _work = crate::window::element_work::begin_named(
                        "text_shape",
                        crate::window::element_work::ElementWorkPhase::Layout,
                    );
                    window
                        .text_system()
                        .shape_text(
                            text,
                            font_size,
                            &shape_runs,
                            wrap_width,            // Wrap if we know the width.
                            text_style.line_clamp, // Limit the number of lines if line_clamp is set.
                        )
                        .log_err()
                };
                let (lines, len) = shaped.map_or_else(Default::default, |lines| (lines, len));
                let mut size: Size<Pixels> = Size::default();
                for line in &lines {
                    let line_size = line.size(line_height);
                    size.height += line_size.height;
                    size.width = size.width.max(line_size.width).ceil();
                }

                element_state.0.borrow_mut().replace(TextLayoutInner {
                    cache_key,
                    paint_key,
                    lines,
                    len,
                    line_height,
                    wrap_width,
                    wraps: text_style.white_space == WhiteSpace::Normal && text_style.text_overflow.is_none(),
                    truncate_width,
                    size,
                    bounds: None,
                });

                size
            }
        };
        if intrinsic_only {
            let measured = measure(
                Size::default(),
                crate::size(crate::AvailableSpace::MinContent, crate::AvailableSpace::MinContent),
                window,
                cx,
            );
            window.request_intrinsic_text_size(measured)
        } else {
            window.request_default_measured_layout(measurement_key, replayable_measure, state_ready, measure)
        }
    }

    pub(in crate::element) fn prepaint(&self, bounds: Bounds<Pixels>, text: &str, id: LayoutId, window: &mut Window, cx: &mut App) {
        // Taffy can reuse the final placement but still take a different sizing
        // probe. Restore the text's paint state before it is consumed.
        let needs_settle = self.0.borrow().as_ref().is_none_or(|layout| {
            layout.wraps && layout.wrap_width != Some(bounds.size.width)
        });
        if needs_settle {
            window.settle_text_measure(id, cx);
        }
        let mut element_state = self.0.borrow_mut();
        let element_state = element_state.as_mut().unwrap_or_else(|| {
            panic!("measurement has not been performed on {text}");
        });
        element_state.bounds = Some(bounds);
    }

    /// Enclose both the line layer and all subpixel raster variants. Only
    /// integer, unit-scale translations may use this relative interval.
    pub(in crate::element) fn row_ink(&self, bounds: Bounds<Pixels>, window: &Window, grayscale: bool)
        -> Option<(std::ops::Range<Pixels>, Pixels)>
    {
        let state = self.0.borrow();
        let state = state.as_ref()?;
        let [line] = state.lines.as_slice() else { return None; };
        if state.truncate_width.is_some() || state.line_height <= Pixels::ZERO
            || line.decoration_runs.iter().any(|run|
            run.background_color.is_some() || run.underline.is_some() || run.strikethrough.is_some()
        ) { return None; }
        let layout = &line.unwrapped_layout;
        let ink = window.text_system().line_ink(layout, 1., grayscale, false)?;
        let origin = state.bounds?.top() - bounds.top();
        let baseline = origin + (state.line_height - layout.ascent - layout.descent) / 2. + layout.ascent;
        // Baseline rounding and floor/ceil of the per-glyph origin can each
        // contribute a device pixel, even for combining marks and fallback fonts.
        let start = baseline + ink.offset_top + Pixels(ink.top.0 as f32 - 2.);
        let end = baseline + ink.offset_bottom
            + Pixels(ink.max_origin_y.0 as f32 + ink.max_height.0 as f32 + 3.);
        let interval = origin.min(start)..(origin + state.line_height).max(end)
            + state.line_height * line.wrap_boundaries.len() as f32;
        // Every additional soft line consumes a glyph boundary. A centered
        // auto-height cell cannot start above the tallest possible wrapping.
        let breaks = if state.wraps { layout.runs.iter().map(|run| run.glyphs.len()).sum::<usize>() } else { 0 };
        let height = (state.line_height * (breaks + 1) as f32).ceil();
        let earliest = (bounds.size.height - height) / 2. + (interval.start - origin) - Pixels(2.);
        Some((interval, earliest))
    }

    pub(in crate::element) fn paint(&self, text: &str, window: &mut Window, cx: &mut App) {
        let element_state = self.0.borrow();
        let element_state = element_state.as_ref().unwrap_or_else(|| {
            panic!("measurement has not been performed on {text}");
        });
        let bounds = element_state.bounds.unwrap_or_else(|| {
            panic!("prepaint has not been performed on {text}");
        });

        let line_height = element_state.line_height;
        let mut line_origin = bounds.origin;
        let text_align = window.text_paint_align();
        for line in &element_state.lines {
            #[cfg(feature = "visual-test-svg")]
            if window.svg_snapshot.is_some() {
                window.svg_line(line, line_origin, bounds, line_height, text_align);
            }
            line.paint_background(
                line_origin,
                line_height,
                text_align,
                Some(bounds),
                window,
                cx,
            )
            .log_err();
            line.paint(
                line_origin,
                line_height,
                text_align,
                Some(bounds),
                window,
                cx,
            )
            .log_err();
            line_origin.y += line.size(line_height).height;
        }
    }

    /// Get the byte index into the input of the pixel position.
    pub fn index_for_position(&self, mut position: Point<Pixels>) -> Result<usize, usize> {
        let element_state = self.0.borrow();
        let element_state = element_state
            .as_ref()
            .expect("measurement has not been performed");
        let bounds = element_state
            .bounds
            .expect("prepaint has not been performed");

        if position.y < bounds.top() {
            return Err(0);
        }

        let line_height = element_state.line_height;
        let mut line_origin = bounds.origin;
        let mut line_start_ix = 0;
        for line in &element_state.lines {
            let line_bottom = line_origin.y + line.size(line_height).height;
            if position.y > line_bottom {
                line_origin.y = line_bottom;
                line_start_ix += line.len() + 1;
            } else {
                let position_within_line = position - line_origin;
                match line.index_for_position(position_within_line, line_height) {
                    Ok(index_within_line) => return Ok(line_start_ix + index_within_line),
                    Err(index_within_line) => return Err(line_start_ix + index_within_line),
                }
            }
        }

        Err(line_start_ix.saturating_sub(1))
    }

    /// Get the pixel position for the given byte index.
    pub fn position_for_index(&self, index: usize) -> Option<Point<Pixels>> {
        let state = self.0.borrow();
        let state = state.as_ref().expect("measurement has not been performed");
        let (line, index, origin) = state.line_at(index)?;
        Some(origin + line.position_for_index(index, state.line_height)?)
    }

    /// Retrieve the layout for the line containing the given byte index.
    pub fn line_layout_at(&self, index: usize) -> Option<Arc<WrappedLineLayout>> {
        let state = self.0.borrow();
        let state = state.as_ref().expect("measurement has not been performed");
        Some(state.line_at(index)?.0.layout.clone())
    }

    /// The bounds of this layout.
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.0.borrow().as_ref().unwrap().bounds.unwrap()
    }

    /// The line height for this layout.
    pub fn line_height(&self) -> Pixels {
        self.0.borrow().as_ref().unwrap().line_height
    }

    /// The UTF-8 length of the underlying text.
    pub fn len(&self) -> usize {
        self.0.borrow().as_ref().unwrap().len
    }

    /// The text for this layout.
    pub fn text(&self) -> String {
        self.collect_text(false)
    }

    /// The text for this layout (with soft-wraps as newlines)
    pub fn wrapped_text(&self) -> String {
        self.collect_text(true)
    }

    fn collect_text(&self, soft_breaks: bool) -> String {
        let state = self.0.borrow();
        let state = state.as_ref().unwrap();
        let mut text = String::with_capacity(state.len);
        for (i, line) in state.lines.iter().enumerate() {
            if i != 0 {
                text.push('\n');
            }
            let mut start = 0;
            if soft_breaks {
                for boundary in line.wrap_boundaries() {
                    let end = line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix].index;
                    text.push_str(&line.text[start..end]);
                    text.push('\n');
                    start = end;
                }
            }
            text.push_str(&line.text[start..]);
        }
        text
    }
}

fn refresh_cached_decoration_runs(
    text: &SharedString,
    lines: &mut [WrappedLine],
    runs: &[TextRun],
) -> bool {
    let mut source = text.split('\n');
    let mut cursor = TextRunCursor::new(runs);
    for (index, line) in lines.iter_mut().enumerate() {
        if source.next() != Some(line.text.as_str()) || (index > 0 && !cursor.consume(1, |_, _| {})) {
            return false;
        }
        line.decoration_runs.clear();
        if !cursor.consume(line.text.len(), |run, len| {
            push_decoration_run(&mut line.decoration_runs, run, len);
        }) {
            return false;
        }
    }
    source.next().is_none() && cursor.is_exhausted()
}

fn text_layout_cache_key(
    text: &SharedString,
    runs: Option<&[TextRun]>,
    text_style: &TextStyle,
    font_size: Pixels,
    line_height: Pixels,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    // Plain text gets its font from the style below. Explicit runs also
    // carry font boundaries. Do not construct or hash a second Font.
    if let Some(runs) = runs {
        true.hash(&mut hasher);
        runs.len().hash(&mut hasher);
        for run in runs {
            run.len.hash(&mut hasher);
            run.font.hash(&mut hasher);
        }
    } else {
        false.hash(&mut hasher);
    }
    text_style.font_family.hash(&mut hasher);
    text_style.font_features.hash(&mut hasher);
    text_style.font_fallbacks.hash(&mut hasher);
    text_style.font_weight.hash(&mut hasher);
    text_style.font_style.hash(&mut hasher);
    font_size.0.to_bits().hash(&mut hasher);
    line_height.0.to_bits().hash(&mut hasher);
    std::mem::discriminant(&text_style.white_space).hash(&mut hasher);
    text_style.line_clamp.hash(&mut hasher);
    if let Some(text_overflow) = text_style.text_overflow.as_ref() {
        1u8.hash(&mut hasher);
        match text_overflow {
            TextOverflow::Truncate(suffix) => suffix.hash(&mut hasher),
        }
    } else {
        0u8.hash(&mut hasher);
    }
    hasher.finish()
}

fn text_layout_paint_key(runs: Option<&[TextRun]>, style: &TextStyle, len: usize) -> u64 {
    let mut hasher = DefaultHasher::new();
    if let Some(runs) = runs {
        runs.len().hash(&mut hasher);
        for run in runs {
            (
                run.len,
                run.color,
                run.background_color,
                run.background_corner_radius,
                run.background_padding.map(|p| (p.top, p.right, p.bottom, p.left)),
                run.underline,
                run.strikethrough,
            ).hash(&mut hasher);
        }
    } else {
        1usize.hash(&mut hasher);
        (
            len,
            style.color,
            style.background_color,
            style.background_corner_radius,
            style.background_padding.map(|p| (p.top, p.right, p.bottom, p.left)),
            style.underline,
            style.strikethrough,
        ).hash(&mut hasher);
    }
    hasher.finish()
}

fn text_layout_measurement_key(cache_key: u64, paint_key: u64) -> u64 {
    let mut hasher = DefaultHasher::new();
    cache_key.hash(&mut hasher);
    paint_key.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    #[test]
    fn plain_text_keys_do_not_require_a_run() {
        use super::*;
        let text = SharedString::from("plain text");
        let style = TextStyle::default();
        let run = style.to_run(text.len());
        assert_eq!(
            text_layout_paint_key(None, &style, text.len()),
            text_layout_paint_key(Some(&[run]), &style, text.len()),
        );
        let mut changed = style.clone();
        changed.color = crate::rgb(0xff0000).into();
        assert_eq!(
            text_layout_cache_key(&text, None, &style, crate::px(16.), crate::px(24.)),
            text_layout_cache_key(&text, None, &changed, crate::px(16.), crate::px(24.)),
        );
        assert_ne!(
            text_layout_paint_key(None, &style, text.len()),
            text_layout_paint_key(None, &changed, text.len()),
        );
    }

    use super::{
        TextLayout, text_layout_cache_key, text_layout_paint_key,
    };
    use crate::element::text::StyledText;
    use crate::{
        AvailableSpace, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
        TestAppContext, TextOverflow, TextStyle, Window, div, point, px, rgb, size,
    };
    use std::sync::Arc;

    #[gpui::test]
    fn text_layout_cache_invalidates_when_text_changes(cx: &mut TestAppContext) {
        let (_, visual) = cx.add_window_view(|_, _| crate::Empty);
        let layout = TextLayout::default();
        let available_space = size(
            AvailableSpace::Definite(px(60.)),
            AvailableSpace::MinContent,
        );

        let mut short = StyledText::new("short");
        short.layout = layout.clone();
        visual.draw(point(px(0.), px(0.)), available_space, |_, _| short);
        let short_size = layout.0.borrow().as_ref().unwrap().size;

        let mut long =
            StyledText::new("short short short short short short short short short short short");
        long.layout = layout.clone();
        visual.draw(point(px(0.), px(0.)), available_space, |_, _| long);
        let long_size = layout.0.borrow().as_ref().unwrap().size;

        assert!(
            long_size.height > short_size.height,
            "changed text must be measured again instead of reusing stale height"
        );
    }

    #[test]
    fn paint_only_changes_keep_geometry_measurement_identity() {
        let text = SharedString::from("paint cache");
        let text_style = TextStyle::default();
        let font_size = px(16.);
        let line_height = px(24.);
        let mut first = text_style.to_run(text.len());
        first.color = rgb(0xff0000).into();
        let mut second = first.clone();
        second.color = rgb(0x0000ff).into();

        let first_runs = [first];
        let second_runs = [second];
        let first_geometry =
            text_layout_cache_key(&text, Some(&first_runs), &text_style, font_size, line_height);
        let second_geometry =
            text_layout_cache_key(&text, Some(&second_runs), &text_style, font_size, line_height);
        let first_paint = text_layout_paint_key(Some(&first_runs), &text_style, text.len());
        let second_paint = text_layout_paint_key(Some(&second_runs), &text_style, text.len());

        assert_eq!(first_geometry, second_geometry);
        assert_ne!(first_paint, second_paint);
        let key = |geometry, paint| crate::layout::MeasurementKey::Text {
            state: 1, geometry, paint, geometry_only: true,
        };
        assert!(key(first_geometry, first_paint).compatible(key(second_geometry, second_paint)));
    }

    #[test]
    fn truncation_keeps_paint_in_measurement_identity() {
        let text = SharedString::from("truncate cache");
        let mut text_style = TextStyle::default();
        text_style.text_overflow = Some(TextOverflow::Truncate("…".into()));
        let font_size = px(16.);
        let line_height = px(24.);
        let mut first = text_style.to_run(text.len());
        first.color = rgb(0xff0000).into();
        let mut second = first.clone();
        second.color = rgb(0x0000ff).into();
        let first_runs = [first];
        let second_runs = [second];
        let geometry =
            text_layout_cache_key(&text, Some(&first_runs), &text_style, font_size, line_height);
        let first_paint = text_layout_paint_key(Some(&first_runs), &text_style, text.len());
        let second_paint = text_layout_paint_key(Some(&second_runs), &text_style, text.len());

        let key = |paint| crate::layout::MeasurementKey::Text {
            state: 1, geometry, paint, geometry_only: false,
        };
        assert!(!key(first_paint).compatible(key(second_paint)));
    }

    #[gpui::test]
    fn paint_change_refreshes_decorations_without_replacing_shaped_layout(cx: &mut TestAppContext) {
        let (_, visual) = cx.add_window_view(|_, _| crate::Empty);
        let layout = TextLayout::default();
        let available_space = size(
            AvailableSpace::Definite(px(240.)),
            AvailableSpace::MinContent,
        );
        let text = SharedString::from("cached color");
        let text_style = TextStyle::default();
        let mut first_run = text_style.to_run(text.len());
        first_run.color = rgb(0xff0000).into();

        let mut first = StyledText::new(text.clone()).with_runs(vec![first_run]);
        first.layout = layout.clone();
        visual.draw(point(px(0.), px(0.)), available_space, |_, _| first);

        let (first_layout, first_color) = {
            let state = layout.0.borrow();
            let line = &state.as_ref().unwrap().lines[0];
            (line.layout.clone(), line.decoration_runs[0].color)
        };
        assert_eq!(first_color, rgb(0xff0000).into());

        let mut second_run = text_style.to_run(text.len());
        second_run.color = rgb(0x0000ff).into();
        let mut second = StyledText::new(text).with_runs(vec![second_run]);
        second.layout = layout.clone();
        visual.draw(point(px(0.), px(0.)), available_space, |_, _| second);

        let state = layout.0.borrow();
        let line = &state.as_ref().unwrap().lines[0];
        assert_eq!(line.decoration_runs[0].color, rgb(0x0000ff).into());
        assert!(Arc::ptr_eq(&first_layout, &line.layout));
    }

    #[gpui::test]
    fn multiline_paint_change_refreshes_decorations_in_place(cx: &mut TestAppContext) {
        let (_, visual) = cx.add_window_view(|_, _| crate::Empty);
        let layout = TextLayout::default();
        let available_space = size(
            AvailableSpace::Definite(px(240.)),
            AvailableSpace::MinContent,
        );
        let text = SharedString::from("first\nsecond");
        let text_style = TextStyle::default();
        let mut first_run = text_style.to_run(text.len());
        first_run.color = rgb(0xff0000).into();
        let mut first = StyledText::new(text.clone()).with_runs(vec![first_run]);
        first.layout = layout.clone();
        visual.draw(point(px(0.), px(0.)), available_space, |_, _| first);

        let first_layouts = {
            let state = layout.0.borrow();
            state
                .as_ref()
                .unwrap()
                .lines
                .iter()
                .map(|line| line.layout.clone())
                .collect::<Vec<_>>()
        };

        let mut second_run = text_style.to_run(text.len());
        second_run.color = rgb(0x0000ff).into();
        let mut second = StyledText::new(text).with_runs(vec![second_run]);
        second.layout = layout.clone();
        visual.draw(point(px(0.), px(0.)), available_space, |_, _| second);

        let state = layout.0.borrow();
        let lines = &state.as_ref().unwrap().lines;
        assert_eq!(lines.len(), 2);
        for (line, first_layout) in lines.iter().zip(first_layouts) {
            assert_eq!(line.decoration_runs[0].color, rgb(0x0000ff).into());
            assert!(Arc::ptr_eq(&first_layout, &line.layout));
        }
    }

    #[gpui::test]
    fn text_layout_remains_measured_across_retained_layout_draws(cx: &mut TestAppContext) {
        let layout = TextLayout::default();
        let available_space = size(
            AvailableSpace::Definite(px(240.)),
            AvailableSpace::MinContent,
        );
        let first = StyledText::new("common.not_installed");
        let second = StyledText::new("common.not_installed");

        let (_, visual) = cx.add_window_view(|_, _| crate::Empty);

        let mut first = first;
        first.layout = layout.clone();
        visual.draw(point(px(0.), px(0.)), available_space, |_, _| first);

        let first_size = layout.0.borrow().as_ref().map(|state| state.size);
        assert!(first_size.is_some());

        let mut second = second;
        second.layout = layout.clone();
        visual.draw(point(px(0.), px(0.)), available_space, |_, _| second);

        let second_size = layout.0.borrow().as_ref().map(|state| state.size);
        assert!(second_size.is_some());
    }

    #[gpui::test]
    fn text_layout_truncation_remeasures_when_available_width_changes(cx: &mut TestAppContext) {
        struct TruncationView {
            width: f32,
            text: SharedString,
            layout: TextLayout,
        }

        impl Render for TruncationView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut crate::Context<Self>,
            ) -> impl IntoElement {
                let mut text = StyledText::new(self.text.clone());
                text.layout = self.layout.clone();
                div().w(px(self.width)).truncate().child(text)
            }
        }

        let layout = TextLayout::default();
        let text = SharedString::from(
            "a deliberately long title that must be truncated when the container narrows",
        );

        let (view, visual) = cx.add_window_view(|_, _| TruncationView {
            width: 900.,
            text: text.clone(),
            layout: layout.clone(),
        });
        visual.update(|window, cx| window.draw(cx).clear());
        let wide_text = layout.text();

        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.width = 90.;
                cx.notify();
            });
            window.draw(cx).clear();
        });
        let narrow_text = layout.text();

        assert_eq!(wide_text, text.as_ref());
        assert!(
            narrow_text.ends_with('…'),
            "narrow truncate layout must be regenerated: {narrow_text:?}"
        );
        assert_ne!(narrow_text, wide_text);
        assert_eq!(
            layout.0.borrow().as_ref().unwrap().truncate_width,
            Some(px(90.))
        );
    }

    #[gpui::test]
    fn fresh_text_element_measures_after_retained_layout_cache_hit(cx: &mut TestAppContext) {
        struct TestView;

        impl Render for TestView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut crate::Context<Self>,
            ) -> impl IntoElement {
                div().child("启动")
            }
        }

        let (_view, visual) = cx.add_window_view(|_, _| TestView);

        visual.update(|window, cx| {
            window.draw(cx).clear();
            window.draw(cx).clear();
        });
    }

    #[gpui::test]
    fn intrinsic_text_same_size_updates_paint_state(cx: &mut TestAppContext) {
        struct Label {
            text: SharedString,
            layout: TextLayout,
        }
        impl Render for Label {
            fn render(&mut self, _: &mut Window, _: &mut crate::Context<Self>) -> impl IntoElement {
                let mut text = StyledText::new(self.text.clone());
                text.layout = self.layout.clone();
                div().id("intrinsic-label").whitespace_nowrap().child(text)
            }
        }
        let layout = TextLayout::default();
        let (view, visual) = cx.add_window_view(|_, _| Label {
            text: "ABACAD".into(),
            layout: layout.clone(),
        });
        visual.update(|window, cx| window.draw(cx).clear());
        let first = layout.0.borrow().as_ref().unwrap().size;
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.text = "ACABAD".into();
                cx.notify();
            });
            window.draw(cx).clear();
        });
        assert_eq!(layout.text(), "ACABAD");
        assert_eq!(layout.0.borrow().as_ref().unwrap().size, first);
    }

}
