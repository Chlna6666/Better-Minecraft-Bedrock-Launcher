use std::{cell::RefCell, rc::Rc, time::Instant};

use gpui::{
    ContentMask, FontId, GlyphTransform, IntoElement, Radians, ShapedGlyph, ShapedGlyphPaint,
    Styled, TextRun, canvas, font, point, px, white,
};

#[derive(Clone, Default)]
pub(super) struct Fixture(Rc<RefCell<Timings>>);

#[derive(Default)]
struct Timings {
    frame: usize,
    batch: Vec<f64>,
    singles: Vec<f64>,
}

impl Fixture {
    pub(super) fn finished(&self) -> bool {
        self.0.borrow().batch.len() >= 64
    }

    pub(super) fn canvas(self) -> impl IntoElement {
        canvas(
            |bounds, window, _| {
                let text = "Shaping: e\u{301} ffi | \u{4e2d}\u{6587} | \u{1f3b5} | \u{05e9}\u{05dc}\u{05d5}\u{05dd} | 12345678";
                let run = TextRun {
                    len: text.len(),
                    font: font(".SystemUIFont"),
                    color: white(),
                    background_color: None,
                    background_corner_radius: None,
                    background_padding: None,
                    underline: None,
                    strikethrough: None,
                };
                let line = window.text_system().shape_line(text.into(), px(18.0), &[run], None);
                assert!(!line.runs.is_empty(), "the smoke fixture requires shaped text");
                let baseline = bounds.origin.y + px(8.0) + line.ascent;
                let dpi = window.scale_factor();
                let baseline = px((f32::from(baseline) * dpi).round() / dpi);
                let glyphs: Vec<(FontId, ShapedGlyph)> = line
                    .runs
                    .iter()
                    .flat_map(|run| run.glyphs.iter().cloned().map(|glyph| (run.font_id, glyph)))
                    .collect();
                (baseline, glyphs)
            },
            move |bounds, (baseline, glyphs), window, _| {
                let mut timings = self.0.borrow_mut();
                let frame = timings.frame;
                let origin = point(bounds.origin.x, baseline);
                let positions: Vec<_> = glyphs.iter().map(|(_, glyph)| {
                    origin + point(glyph.position.x, px(0.0)) + glyph.render_offset
                }).collect();
                let entries: Vec<_> = glyphs.iter().zip(&positions).map(|((font, glyph), &position)| {
                    ShapedGlyphPaint::new(*font, glyph, position, white())
                }).collect();

                let batched = matches!(frame % 4, 0 | 3);
                let started = Instant::now();
                if batched {
                    window.paint_shaped_glyphs(&entries).expect("batch smoke paint");
                } else {
                    for ((font, glyph), &position) in glyphs.iter().zip(&positions) {
                        if glyph.is_emoji {
                            window.paint_emoji(position, *font, glyph.id, glyph.font_size)
                        } else {
                            window.paint_glyph(position, *font, glyph.id, glyph.font_size, white(), glyph.is_cjk)
                        }.expect("single smoke paint");
                    }
                }
                let elapsed_us = started.elapsed().as_secs_f64() * 1e6;
                timings.record(batched, elapsed_us);

                let phase = frame as f32 * 0.12;
                let animated: Vec<_> = glyphs.iter().zip(positions).map(|((font, glyph), mut position)| {
                    position.y += px(42.0);
                    ShapedGlyphPaint::new(*font, glyph, position, white()).transform(GlyphTransform {
                        translation: point(px(0.25), px(phase.cos() * 2.0)),
                        scale: 1.0 + phase.sin() * 0.16,
                        rotation: Radians(phase.sin() * 0.20),
                        ..Default::default()
                    })
                }).collect();
                window.with_content_mask(Some(ContentMask::new(bounds)), |window| {
                    window.paint_shaped_glyphs(&animated).expect("animated smoke paint");
                });
                if timings.batch.len() < 64 {
                    window.request_animation_frame();
                }
            },
        )
        .w_full()
        .h(px(84.0))
    }
}

impl Timings {
    fn record(&mut self, batched: bool, elapsed_us: f64) {
        self.frame += 1;
        if self.frame <= 16 || self.batch.len() >= 64 {
            return;
        }
        let samples = if batched {
            &mut self.batch
        } else {
            &mut self.singles
        };
        samples.push(elapsed_us);
        if self.batch.len() == 64 && self.singles.len() == 64 {
            for (name, samples) in [("batch", &mut self.batch), ("single", &mut self.singles)] {
                samples.sort_by(f64::total_cmp);
                println!(
                    "shaped_glyphs_{name}_n={} p50_us={:.3} p95_us={:.3}",
                    samples.len(),
                    samples[31],
                    samples[60]
                );
            }
        }
    }
}
