//! Selected coverage/radius points from the existing GPUI visual blur fixtures.
use gpui::{App, Context, Div, Entity, Render, Window, canvas, div, hsla, prelude::*, px, rgb};
use serde::{Deserialize, Serialize};
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Coverage {
    Small,
    #[default]
    Panel,
    Titlebar,
    Full,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Kind {
    #[default]
    Backdrop,
    Filter,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Damage {
    #[default]
    Inside,
    Outside,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Options {
    pub sigma_tenths: u32,
    pub coverage: Coverage,
    pub kind: Kind,
    pub damage: Damage,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            sigma_tenths: 40,
            coverage: Coverage::Panel,
            kind: Kind::Backdrop,
            damage: Damage::Inside,
        }
    }
}

impl Options {
    pub(crate) fn parse(&mut self, key: &str, value: &str) -> anyhow::Result<bool> {
        use anyhow::{bail, ensure};
        match key {
            "--blur-sigma" => {
                let sigma: f32 = value.parse()?;
                let tenths = sigma * 10.;
                ensure!(
                    (0. ..=320.).contains(&tenths) && (tenths.round() - tenths).abs() < 0.001,
                    "blur sigma must be 0..=32 with at most one decimal"
                );
                self.sigma_tenths = tenths.round() as u32;
            }
            "--blur-coverage" => {
                self.coverage = match value {
                    "small" => Coverage::Small,
                    "panel" => Coverage::Panel,
                    "titlebar" => Coverage::Titlebar,
                    "full" => Coverage::Full,
                    _ => bail!("unknown blur coverage {value}"),
                }
            }
            "--blur-kind" => {
                self.kind = match value {
                    "backdrop" => Kind::Backdrop,
                    "filter" => Kind::Filter,
                    _ => bail!("unknown blur kind {value}"),
                }
            }
            "--blur-damage" => {
                self.damage = match value {
                    "inside" => Damage::Inside,
                    "outside" => Damage::Outside,
                    _ => bail!("unknown blur damage {value}"),
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn bounds(self) -> (f32, f32, Option<f32>, Option<f32>) {
        match self.coverage {
            Coverage::Small => (96., 72., Some(230.), Some(140.)),
            Coverage::Panel => (96., 72., Some(560.), Some(340.)),
            Coverage::Titlebar => (0., 0., None, Some(42.)),
            Coverage::Full => (0., 0., None, None),
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Stats {
    pub(crate) backdrop_work_frames: usize,
    pub(crate) descriptor_peak: usize,
    pub(crate) source_pixels_peak: usize,
    pub(crate) target_pixels_peak: usize,
    pub(crate) target_groups_peak: usize,
    pub(crate) level_pixel_peaks: [usize; 6],
    pub(crate) upload_bytes_peak: usize,
    pub(crate) mask_pass_peak: usize,
    pub(crate) canvas_logical: [f32; 2],
    pub(crate) visible_filter_logical: [f32; 2],
    pub(crate) main_pass_peak: usize,
    pub(crate) composite_pass_peak: usize,
    #[serde(skip)]
    before: usize,
}

impl Stats {
    pub(crate) fn start(&mut self, before: usize) {
        self.before = before;
    }

    pub(crate) fn observe(
        &mut self,
        s: &gpui::diagnostics::performance_metrics::PerformanceMetricsSnapshot,
    ) {
        self.backdrop_work_frames = s.backdrop_blur_frame_count.saturating_sub(self.before);
        self.descriptor_peak = self.descriptor_peak.max(s.backdrop_blur_primitives);
        self.source_pixels_peak = self.source_pixels_peak.max(s.backdrop_blur_source_pixels);
        self.target_pixels_peak = self.target_pixels_peak.max(s.backdrop_blur_target_pixels);
        self.target_groups_peak = self.target_groups_peak.max(s.backdrop_blur_target_groups);
        for (p, n) in self
            .level_pixel_peaks
            .iter_mut()
            .zip(s.backdrop_blur_level_pixels)
        {
            *p = (*p).max(n);
        }
        self.upload_bytes_peak = self.upload_bytes_peak.max(s.backdrop_blur_upload_bytes);
        self.mask_pass_peak = self.mask_pass_peak.max(s.mask_pass_count);
        self.main_pass_peak = self.main_pass_peak.max(s.main_pass_count);
        self.composite_pass_peak = self.composite_pass_peak.max(s.composite_pass_count);
    }
}

pub(crate) struct Blur {
    motion: Entity<Motion>,
    options: Options,
    load: usize,
    canvas_bounds: Rc<Cell<[f32; 2]>>,
}

struct Motion {
    options: Options,
    seq: usize,
}

impl Render for Motion {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let x = (self.seq % 32) as f32;
        let (left, top, _, _) = self.options.bounds();
        // The outside control is at least 3σ from the tested panel: above it
        // would not be outside the captured halo at σ24.
        let (x, y) = match (
            self.options.kind,
            self.options.damage,
            self.options.coverage,
        ) {
            (_, Damage::Outside, Coverage::Titlebar) => (12. + x, 175.),
            (_, Damage::Outside, Coverage::Small) => (12. + x, 353.),
            (_, Damage::Outside, _) => (12. + x, 523.),
            (Kind::Filter, Damage::Inside, _) => (12. + x, 12.),
            (Kind::Backdrop, Damage::Inside, _) => (left + 12. + x, top + 12.),
        };
        div()
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(14.))
            .h(px(12.))
            .rounded(px(3.))
            .bg(rgb(if self.seq.is_multiple_of(2) {
                0x71e9c6
            } else {
                0xf28caa
            }))
    }
}

impl Blur {
    pub(crate) fn new(options: Options, load: usize, cx: &mut App) -> Self {
        Self {
            motion: cx.new(|_| Motion { options, seq: 0 }),
            options,
            load,
            canvas_bounds: Rc::default(),
        }
    }

    pub(crate) fn advance(&mut self, cx: &mut App) {
        self.motion.update(cx, |m, cx| {
            m.seq += 1;
            cx.notify();
        });
    }

    pub(crate) fn finalize(&self, stats: &mut Stats) {
        let [width, height] = self.canvas_bounds.get();
        let (x, y, w, h) = self.options.bounds();
        stats.canvas_logical = [width, height];
        let width = (width - x).max(0.);
        let height = (height - y).max(0.);
        stats.visible_filter_logical = [
            width.min(w.unwrap_or(width)),
            height.min(h.unwrap_or(height)),
        ];
    }

    pub(crate) fn render(&self) -> Div {
        let (x, y, w, h) = self.options.bounds();
        let sigma = px(self.options.sigma_tenths as f32 / 10.);
        let filtered = self.options.kind == Kind::Filter;
        let inside_filter = filtered && self.options.damage == Damage::Inside;
        let layer = div()
            .absolute()
            .left(px(x))
            .top(px(y))
            .when_some(w, |d, w| d.w(px(w)))
            .when(w.is_none(), |d| d.w_full())
            .when_some(h, |d, h| d.h(px(h)))
            .when(h.is_none(), |d| d.h_full())
            .rounded(px(12.))
            .bg(hsla(0.56, 0.33, 0.24, 0.42))
            .when(filtered, |d| d.filter_blur(sigma))
            .when(!filtered, |d| d.background_blur(sigma))
            .when(inside_filter, |d| d.child(self.motion.clone()))
            .child(div().m(px(6.)).child("Gaussian / blur diagnostics"));
        let measure = self.canvas_bounds.clone();
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgb(0x155e75))
            .children((0..32 * self.load).map(|i| {
                div()
                    .absolute()
                    .top(px((i % 8) as f32 * 58. + (i / 32) as f32 * 11.))
                    .left(px(((i / 8) % 4) as f32 * 178. + (i / 32) as f32 * 14.))
                    .w(px(92.))
                    .h(px(69.))
                    .rounded(px(9.))
                    .bg(hsla((i % 11) as f32 / 16., 0.63, 0.53, 0.8))
            }))
            .when(!inside_filter, |d| d.child(self.motion.clone()))
            .child(layer)
            .child(
                canvas(
                    move |bounds, _, _| {
                        measure.set([bounds.size.width.into(), bounds.size.height.into()])
                    },
                    |_, _, _, _| (),
                )
                .absolute()
                .left_0()
                .top_0()
                .size_full(),
            )
    }
}
