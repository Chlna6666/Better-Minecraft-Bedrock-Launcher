//! Synthetic, test-only SVG traces of a full paint. Not a GPU screenshot.
use crate::{
    BackgroundTag, Bounds, ElementId, PaintQuad, Pixels, Point, Rgba, Size, TextAlign,
    VisualTestContext, Window, WrappedLine,
};
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

/// Default captures exclude strings and application IDs. Enable only for synthetic fixtures.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum SvgLabels {
    /// Capture only geometry, element types and generated ordinal IDs.
    #[default]
    Redacted,
    /// Include visible text and explicitly named IDs from a non-sensitive test fixture.
    FixtureText,
}

pub(crate) struct Recorder {
    body: String,
    clips: Vec<Bounds<Pixels>>,
    next: usize,
    labels: SvgLabels,
}

fn escape(value: &str, out: &mut String) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t'
            | '\n'
            | '\r'
            | '\u{20}'..='\u{d7ff}'
            | '\u{e000}'..='\u{fffd}'
            | '\u{10000}'..='\u{10ffff}' => out.push(c),
            _ => out.push('\u{fffd}'),
        }
    }
}

fn attrs(b: Bounds<Pixels>) -> String {
    format!(
        "x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"",
        b.origin.x.0, b.origin.y.0, b.size.width.0, b.size.height.0
    )
}
fn color(c: Rgba) -> String {
    let byte = |f: f32| (255. * f.clamp(0., 1.)).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b))
}

impl Recorder {
    fn clip(&mut self, bounds: Bounds<Pixels>) -> usize {
        if let Some(ix) = self.clips.iter().position(|b| *b == bounds) {
            return ix;
        }
        let ix = self.clips.len();
        self.clips.push(bounds);
        ix
    }
    pub(crate) fn end_element(&mut self) {
        self.body.push_str("</g>\n");
    }
    fn finish(self, size: Size<Pixels>) -> String {
        let mut svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"0 0 {} {}\" data-mode=\"gpui-paint-trace-v1\">\n<defs>\n",
            size.width.0, size.height.0, size.width.0, size.height.0
        );
        for (i, b) in self.clips.into_iter().enumerate() {
            writeln!(svg, "<clipPath id=\"c{i}\"><rect {}/></clipPath>", attrs(b)).unwrap();
        }
        svg.push_str("</defs>\n");
        svg.push_str(&self.body);
        svg.push_str("</svg>\n");
        svg
    }
}

/// A deterministic script for a synthetic GPUI window. Only Frame exports a snapshot.
pub enum SvgStep {
    /// Dispatch an actual left click at logical window coordinates.
    Click(Point<Pixels>),
    /// Move the pointer through GPUI hit testing.
    Move(Point<Pixels>),
    /// Advance the GPUI test dispatcher; does not sleep or advance OS/GPU time.
    Advance(std::time::Duration),
    /// Record the current paint, with a name assigned by the fixture.
    Frame(&'static str),
}

impl VisualTestContext {
    /// Replay events in order, quiescing the executor after each; emits only requested frames.
    /// Callbacks can write artifacts incrementally without retaining an entire animation.
    pub fn replay_svg(
        &mut self,
        labels: SvgLabels,
        steps: &[SvgStep],
        mut frame: impl FnMut(&'static str, std::time::Duration, String),
    ) {
        let mut elapsed = std::time::Duration::ZERO;
        self.run_until_parked();
        for step in steps {
            match *step {
                SvgStep::Click(p) => self.simulate_click(p, crate::Modifiers::none()),
                SvgStep::Move(p) => self.simulate_mouse_move(p, None, crate::Modifiers::none()),
                SvgStep::Advance(dt) => {
                    self.executor().advance_clock(dt);
                    elapsed += dt;
                }
                SvgStep::Frame(name) => {
                    frame(name, elapsed, self.snapshot_svg(labels));
                    continue;
                }
            }
            self.run_until_parked();
        }
    }

    /// Force a full, headless paint of this test window. Synthetic events/clock advancement use
    /// the normal VisualTestContext API between samples. Redacted mode omits text and app IDs.
    pub fn snapshot_svg(&mut self, labels: SvgLabels) -> String {
        self.update(|w, cx| {
            assert!(w.svg_snapshot.is_none(), "nested SVG capture");
            w.refresh();
            w.force_full_redraw.set(true);
            w.svg_snapshot = Some(Recorder {
                body: String::new(),
                clips: Vec::new(),
                next: 0,
                labels,
            });
            let drawn = catch_unwind(AssertUnwindSafe(|| w.draw(cx).clear()));
            let mut frame = w.svg_snapshot.take().unwrap();
            if let Err(err) = drawn {
                resume_unwind(err);
            }
            // Committed hitboxes, including translated scroll pages; never write unstable IDs.
            frame
                .body
                .push_str("<g id=\"hitboxes\" display=\"none\">\n");
            let hits = &w.rendered_frame.hitboxes;
            for (slice, translation) in hits.slices(0..hits.len()) {
                for h in slice {
                    writeln!(
                        frame.body,
                        "<rect {}/>",
                        attrs(
                            translation
                                .bounds(h.bounds)
                                .intersect(&h.content_mask.bounds)
                        )
                    )
                    .unwrap();
                }
            }
            frame.body.push_str("</g>\n");
            frame.finish(w.viewport_size())
        })
    }
}

impl Window {
    pub(crate) fn svg_element<E>(&mut self, id: Option<&ElementId>, bounds: Bounds<Pixels>) {
        let b = self.visual_bounds(bounds);
        let f = self.svg_snapshot.as_mut().unwrap();
        let name = std::any::type_name::<E>()
            .split('<')
            .next()
            .unwrap_or("Element")
            .rsplit("::")
            .next()
            .unwrap_or("Element");
        write!(f.body, "<g id=\"n{}\" data-kind=\"", f.next).unwrap();
        f.next += 1;
        escape(name, &mut f.body);
        write!(
            f.body,
            "\" data-bounds=\"{} {} {} {}\"",
            b.origin.x.0, b.origin.y.0, b.size.width.0, b.size.height.0
        )
        .unwrap();
        if f.labels == SvgLabels::FixtureText {
            let selector = match id {
                Some(ElementId::Name(n)) => Some(n.to_string()),
                Some(ElementId::NamedInteger(n, i)) => Some(format!("{n}-{i}")),
                _ => None,
            };
            if let Some(s) = selector {
                f.body.push_str(" data-id=\"");
                escape(&s, &mut f.body);
                f.body.push('"');
            }
        }
        f.body.push_str(">\n");
    }

    pub(crate) fn svg_quad(&mut self, quad: &PaintQuad) {
        let b = self.visual_bounds(quad.bounds);
        let mask = self.visual_content_mask().bounds;
        if b.intersect(&mask).is_empty() {
            return;
        }
        let opacity = self.element_opacity();
        let scale = self.visual_scale();
        let f = self.svg_snapshot.as_mut().unwrap();
        let c = f.clip(mask);
        if !matches!(quad.background.tag, BackgroundTag::Solid) {
            writeln!(f.body, "<desc data-unsupported=\"non-solid-fill\"/>").unwrap();
        } else if quad.background.solid.a * opacity > 0. {
            let col = quad.background.solid;
            writeln!(
                f.body,
                "<rect {} rx=\"{}\" fill=\"{}\" fill-opacity=\"{}\" clip-path=\"url(#c{})\"/>",
                attrs(b),
                quad.corner_radii.top_left.0 * scale,
                color(col),
                col.a * opacity,
                c
            )
            .unwrap();
        }
        let e = quad.border_widths;
        if e.top == e.bottom
            && e.top == e.left
            && e.top == e.right
            && e.top.0 > 0.
            && quad.border_color.a > 0.
        {
            let sw = (e.top.0 * scale).min(b.size.width.0).min(b.size.height.0);
            writeln!(f.body,"<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\" stroke-opacity=\"{}\" clip-path=\"url(#c{})\"/>",b.origin.x.0+sw/2.,b.origin.y.0+sw/2.,b.size.width.0-sw,b.size.height.0-sw,(quad.corner_radii.top_left.0*scale-sw/2.).max(0.),color(quad.border_color),sw,quad.border_color.a*opacity,c).unwrap();
        }
    }

    pub(crate) fn svg_line(
        &mut self,
        line: &WrappedLine,
        origin: Point<Pixels>,
        bounds: Bounds<Pixels>,
        height: Pixels,
        align: TextAlign,
    ) {
        let mask = self.visual_content_mask().bounds;
        let style = self.text_style();
        let col = style.color.to_rgb();
        let scale = self.visual_scale();
        let opacity = self.element_opacity();
        let (anchor, dx) = match align {
            TextAlign::Left => ("start", 0.),
            TextAlign::Center => ("middle", 0.5),
            TextAlign::Right => ("end", 1.),
        };
        let mut p = origin;
        p.x += bounds.size.width * dx;
        p.y += (height - line.ascent() - line.descent()) / 2. + line.ascent();
        let p = self.visual_point(p);
        let f = self.svg_snapshot.as_mut().unwrap();
        if f.labels == SvgLabels::Redacted {
            f.body.push_str("<desc data-text=\"redacted\"/>\n");
            return;
        }
        let c = f.clip(mask);
        let mut start = 0;
        let mut row = 0;
        let breaks = line.wrap_boundaries().iter().filter_map(|w| {
            line.runs()
                .get(w.run_ix)?
                .glyphs
                .get(w.glyph_ix)
                .map(|g| g.index)
        });
        for end in breaks.chain(std::iter::once(line.text.len())) {
            if let Some(s) = line.text.get(start..end) {
                write!(f.body,"<text x=\"{}\" y=\"{}\" text-anchor=\"{}\" font-family=\"sans-serif\" font-size=\"{}\" fill=\"{}\" fill-opacity=\"{}\" clip-path=\"url(#c{})\" xml:space=\"preserve\">",p.x.0,p.y.0+height.0*scale*row as f32,anchor,line.font_size().0*scale,color(col),opacity*col.a,c).unwrap();
                escape(s, &mut f.body);
                f.body.push_str("</text>\n");
                start = end;
                row += 1;
            }
        }
    }
}
