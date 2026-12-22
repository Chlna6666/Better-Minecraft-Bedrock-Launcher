//! Deterministic, independent source, pane and foreground animation for blur stress.
use gpui::{
    App, Bounds, Context, Div, Entity, IntoElement, Render, Window, canvas, div, hsla, point,
    prelude::*, px, quad, relative, rgb, size, transparent_black,
};
use serde::{Deserialize, Serialize};
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Motion {
    Back,
    Front,
    Panes,
    BackFront,
    TopGlass,
    BottomGlass,
    #[default]
    All,
}
impl Motion {
    fn back(self) -> bool {
        matches!(self, Self::Back | Self::BackFront | Self::All)
    }
    fn front(self) -> bool {
        matches!(self, Self::Front | Self::BackFront | Self::All)
    }
    fn panes(self) -> bool {
        matches!(self, Self::Panes | Self::All)
    }
    fn glass_pane(self, layers: usize) -> Option<usize> {
        match self {
            Self::TopGlass => layers.checked_sub(1),
            Self::BottomGlass => Some(0),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Stacking {
    Disjoint,
    #[default]
    Overlap,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum PaneSize {
    Compact,
    #[default]
    Standard,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Options {
    pub layers: usize,
    pub motion: Motion,
    pub stacking: Stacking,
    pub size: PaneSize,
    pub sigma_tenths: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            layers: 4,
            motion: Motion::All,
            stacking: Stacking::Overlap,
            size: PaneSize::Standard,
            sigma_tenths: 120,
        }
    }
}

impl Options {
    pub(crate) fn parse(&mut self, key: &str, value: &str) -> anyhow::Result<bool> {
        use anyhow::{bail, ensure};
        match key {
            "--motion-panes" => {
                self.layers = value.parse()?;
                ensure!(
                    matches!(self.layers, 1 | 4),
                    "animated blur panes must be 1 or 4"
                );
            }
            "--motion-where" => {
                self.motion = match value {
                    "back" => Motion::Back,
                    "front" => Motion::Front,
                    "panes" => Motion::Panes,
                    "back-front" => Motion::BackFront,
                    "top-glass" => Motion::TopGlass,
                    "bottom-glass" => Motion::BottomGlass,
                    "all" => Motion::All,
                    _ => bail!("unknown blur motion {value}"),
                }
            }
            "--motion-stacking" => {
                self.stacking = match value {
                    "disjoint" => Stacking::Disjoint,
                    "overlap" => Stacking::Overlap,
                    _ => bail!("unknown blur stacking {value}"),
                }
            }
            "--motion-size" => {
                self.size = match value {
                    "compact" => PaneSize::Compact,
                    "standard" => PaneSize::Standard,
                    _ => bail!("unknown animated pane size {value}"),
                }
            }
            "--motion-sigma" => {
                let sigma: f32 = value.parse()?;
                let ten = sigma * 10.;
                ensure!(
                    (1. ..=320.).contains(&ten) && (ten.round() - ten).abs() < 0.001,
                    "animated blur sigma must be 0.1..=32.0 with one decimal at most"
                );
                self.sigma_tenths = ten.round() as u32;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn size(self) -> [f32; 2] {
        match self.size {
            PaneSize::Compact => [218., 150.],
            PaneSize::Standard => [332., 218.],
        }
    }
}

fn wave(frame: usize, phase: usize, period: usize) -> f32 {
    let x = (frame.wrapping_add(phase) % period) as f32 / period as f32;
    // Continuous out-and-back without requiring a wall clock or a shader-specific easing policy.
    1. - 4. * (x - 0.5).abs()
}

fn pane_origin(config: Options, index: usize, frame: usize) -> ([f32; 2], [f32; 2]) {
    let anchor = if config.layers == 1 {
        [0.28, 0.27]
    } else if config.stacking == Stacking::Disjoint {
        [[0.05, 0.06], [0.55, 0.06], [0.05, 0.55], [0.55, 0.55]][index]
    } else {
        [[0.23, 0.21], [0.35, 0.14], [0.27, 0.37], [0.39, 0.29]][index]
    };
    let offset = if config.motion.panes() {
        [
            18. * wave(frame, index * 17, 114),
            12. * wave(frame, index * 21, 94),
        ]
    } else {
        [0., 0.]
    };
    (anchor, offset)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Report {
    pub(crate) canvas_logical: [f32; 2],
    pub(crate) pane_logical: [f32; 2],
    pub(crate) geometry_samples: usize,
    pub(crate) moved_pane_frames: usize,
    pub(crate) moved_back_frames: usize,
    pub(crate) moved_front_frames: usize,
    #[serde(default)]
    pub(crate) changed_glass_frames: usize,
    pub(crate) background_quads_per_draw: usize,
    pub(crate) foreground_quads_per_draw: usize,
    pub(crate) min_full_panes: usize,
    pub(crate) max_overlap_pairs: usize,
    /// Axis-aligned pair overlap with multiplicity; separate from summed UI or GPU pixel work.
    pub(crate) max_pair_overlap_px2: f32,
    /// Guaranteed depth inside the pane rectangles inset by the corner radius.
    pub(crate) min_interior_depth: usize,
    pub(crate) max_interior_depth: usize,
    pub(crate) max_total_visible_area_px2: f32,
    pub(crate) geometric_digest: u64,
    pub(crate) scene_checks: usize,
    pub(crate) scene_transitions: usize,
}

#[derive(Clone, Copy)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn intersection(self, b: Self) -> Self {
        let x = self.x.max(b.x);
        let y = self.y.max(b.y);
        Self {
            x,
            y,
            w: ((self.x + self.w).min(b.x + b.w) - x).max(0.),
            h: ((self.y + self.h).min(b.y + b.h) - y).max(0.),
        }
    }
    fn inset(self, n: f32) -> Self {
        Self {
            x: self.x + n,
            y: self.y + n,
            w: (self.w - 2. * n).max(0.),
            h: (self.h - 2. * n).max(0.),
        }
    }
    fn area(self) -> f32 {
        self.w * self.h
    }
    fn contains(self, x: f32, y: f32) -> bool {
        self.w > 0.
            && self.h > 0.
            && self.x <= x
            && x < self.x + self.w
            && self.y <= y
            && y < self.y + self.h
    }
}

fn depth(rectangles: &[Rect]) -> usize {
    // Sweep the lower-left corner of each possible intersection cell. Counting
    // at excluding right/bottom edges avoids claiming overlap on touching edges.
    rectangles
        .iter()
        .flat_map(|a| rectangles.iter().map(move |b| (a.x, b.y)))
        .map(|(x, y)| rectangles.iter().filter(|r| r.contains(x, y)).count())
        .max()
        .unwrap_or(0)
}

struct Field {
    front: bool,
    load: usize,
    phase: usize,
}
impl Field {
    fn count(front: bool, load: usize) -> usize {
        if front { 28 * load } else { 112 * load }
    }
}

impl Render for Field {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let Field { front, load, phase } = *self;
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let cols = if front { 8 } else { 14 };
                let rows = Field::count(front, load).div_ceil(cols);
                for i in 0..Field::count(front, load) {
                    let x = (i % cols) as f32 / cols as f32;
                    let y = (i / cols) as f32 / rows as f32;
                    let dx = wave(phase, 7 * i, 72 + (i % 9) * 3);
                    let dy = wave(phase, 13 * i, 97 + (i % 7) * 5);
                    let hue = (i * 47 % 256) as f32 / 256.;
                    let origin = bounds.origin
                        + point(
                            bounds.size.width * (0.026 + x * 0.96)
                                + px(dx * if front { 21. } else { 19. }),
                            bounds.size.height * (0.029 + y * 0.93)
                                + px(dy * if front { 13. } else { 18. }),
                        );
                    let rect = size(
                        px(if front {
                            18. + (i % 7) as f32 * 3.
                        } else {
                            51. + (i % 8) as f32 * 5.
                        }),
                        px(if front {
                            8. + (i % 4) as f32 * 3.
                        } else {
                            34. + (i % 5) as f32 * 7.
                        }),
                    );
                    let alpha = if front {
                        0.67 + 0.12 * dx
                    } else {
                        0.74 + 0.16 * dy
                    };
                    window.paint_quad(quad(
                        Bounds::new(origin, rect),
                        px(if front { 3. } else { 12. }),
                        hsla(hue, 0.61, if front { 0.77 } else { 0.53 }, alpha),
                        px(0.),
                        transparent_black(),
                        Default::default(),
                    ));
                }
            },
        )
        .absolute()
        .size_full()
        .left_0()
        .top_0()
    }
}

struct Pane {
    options: Options,
    index: usize,
    phase: usize,
}

impl Render for Pane {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let ([rx, ry], [dx, dy]) = pane_origin(self.options, self.index, self.phase);
        let [w, h] = self.options.size();
        let tint = [0.59, 0.73, 0.50, 0.99][self.index];
        let title = ["Forecast", "Intervals", "Volume", "Control"][self.index];
        let mut glass = gpui::BackdropBlurStyle::new(px(self.options.sigma_tenths as f32 / 10.));
        if self.options.motion.glass_pane(self.options.layers) == Some(self.index) {
            let t = 0.5 + 0.5 * wave(self.phase, 0, 94);
            glass = glass.tint(hsla(tint, 0.62, 0.48, 0.12 + 0.46 * t))
                .saturation(0.6 + 1.2 * t);
        }
        div()
            .id(("motion-blur-pane", self.index))
            .absolute()
            .left(relative(rx))
            .top(relative(ry))
            .ml(px(dx))
            .mt(px(dy))
            .w(px(w))
            .h(px(h))
            .rounded(px(14.))
            .border_1()
            .border_color(hsla(tint, 0.68, 0.84, 0.46))
            .background_blur(glass)
            .bg(hsla(tint, 0.43, 0.22, 0.28))
            .text_color(rgb(0xeff5ff))
            .text_size(px(12.))
            .child(div().absolute().top(px(11.)).left(px(14.)).child(title))
            .child(
                div()
                    .absolute()
                    .right(px(14.))
                    .top(px(13.))
                    .w(px(22.))
                    .h(px(4.))
                    .rounded(px(2.))
                    .bg(hsla(tint, 0.54, 0.79, 0.6)),
            )
            .child(
                div()
                    .absolute()
                    .left(px(14.))
                    .bottom(px(14.))
                    .w(px(w * 0.37))
                    .h(px(5.))
                    .rounded(px(2.))
                    .bg(hsla(tint, 0.54, 0.69, 0.52)),
            )
    }
}

pub(crate) struct Workspace {
    options: Options,
    back: Entity<Field>,
    front: Entity<Field>,
    panes: Vec<Entity<Pane>>,
    viewport: Rc<Cell<[f32; 2]>>,
    frame: usize,
    measuring: bool,
    report: Report,
}

impl Workspace {
    pub(crate) fn new(options: Options, load: usize, cx: &mut App) -> Self {
        Self {
            options,
            frame: 0,
            measuring: false,
            viewport: Rc::default(),
            back: cx.new(|_| Field {
                front: false,
                load,
                phase: 0,
            }),
            front: cx.new(|_| Field {
                front: true,
                load,
                phase: 0,
            }),
            panes: (0..options.layers)
                .map(|index| {
                    cx.new(|_| Pane {
                        options,
                        index,
                        phase: 0,
                    })
                })
                .collect(),
            report: Report {
                pane_logical: options.size(),
                background_quads_per_draw: Field::count(false, load),
                foreground_quads_per_draw: Field::count(true, load),
                ..Default::default()
            },
        }
    }

    pub(crate) fn advance(&mut self, begin_measurement: bool, cx: &mut App) {
        if begin_measurement {
            self.measuring = true;
        }
        self.frame = self.frame.wrapping_add(1);
        let phase = self.frame;
        if self.options.motion.back() {
            self.back.update(cx, |field, cx| {
                field.phase = phase;
                cx.notify();
            });
        }
        if self.options.motion.panes() {
            for pane in &self.panes {
                pane.update(cx, |pane, cx| {
                    pane.phase = phase;
                    cx.notify();
                });
            }
        }
        if self.options.motion.front() {
            self.front.update(cx, |field, cx| {
                field.phase = phase;
                cx.notify();
            });
        }
        if let Some(index) = self.options.motion.glass_pane(self.options.layers) {
            self.panes[index].update(cx, |pane, cx| {
                pane.phase = phase;
                cx.notify();
            });
        }
        if self.measuring {
            self.measure_geometry(phase);
        }
    }

    fn measure_geometry(&mut self, phase: usize) {
        let [vw, vh] = self.viewport.get();
        if vw <= 0. || vh <= 0. {
            return;
        }
        let [w, h] = self.options.size();
        let screen = Rect {
            x: 0.,
            y: 0.,
            w: vw,
            h: vh,
        };
        let mut rectangles = [screen; 4];
        let mut interior = [screen; 4];
        let mut full = 0;
        let mut sum = 0.;
        for index in 0..self.panes.len() {
            let ([rx, ry], [dx, dy]) = pane_origin(self.options, index, phase);
            let rect = Rect {
                x: rx * vw + dx,
                y: ry * vh + dy,
                w,
                h,
            };
            let clipped = rect.intersection(screen);
            full +=
                usize::from(rect.x >= 0. && rect.y >= 0. && rect.x + w <= vw && rect.y + h <= vh);
            sum += clipped.area();
            rectangles[index] = clipped;
            // Entire inset rectangle is inside the rounded pane, so the depth
            // excludes corner-only overlap and is a conservative paint guarantee.
            interior[index] = rect.inset(15.).intersection(screen);
            self.report.geometric_digest = self.report.geometric_digest.rotate_left(11)
                ^ ((rect.x.to_bits() as u64) << 32 | rect.y.to_bits() as u64);
        }
        let mut pairs = 0;
        let mut pair_area = 0.;
        for (i, r) in rectangles[..self.panes.len()].iter().enumerate() {
            for p in &rectangles[..i] {
                let overlap = r.intersection(*p).area();
                pairs += usize::from(overlap > 0.);
                pair_area += overlap;
            }
        }
        let depth = depth(&interior[..self.panes.len()]);
        let stats = &mut self.report;
        stats.canvas_logical = [vw, vh];
        stats.min_full_panes = if stats.geometry_samples == 0 {
            full
        } else {
            stats.min_full_panes.min(full)
        };
        stats.min_interior_depth = if stats.geometry_samples == 0 {
            depth
        } else {
            stats.min_interior_depth.min(depth)
        };
        stats.geometry_samples += 1;
        stats.moved_back_frames += usize::from(self.options.motion.back());
        stats.moved_front_frames += usize::from(self.options.motion.front());
        stats.moved_pane_frames += usize::from(self.options.motion.panes());
        stats.changed_glass_frames += usize::from(self.options.motion.glass_pane(self.options.layers).is_some());
        stats.max_overlap_pairs = stats.max_overlap_pairs.max(pairs);
        stats.max_pair_overlap_px2 = stats.max_pair_overlap_px2.max(pair_area);
        stats.max_total_visible_area_px2 = stats.max_total_visible_area_px2.max(sum);
        stats.max_interior_depth = stats.max_interior_depth.max(depth);
    }

    pub(crate) fn note_scene(&mut self, changed: bool) {
        self.report.scene_checks += 1;
        self.report.scene_transitions += usize::from(changed);
    }

    pub(crate) fn finish(&self) -> &Report {
        &self.report
    }

    pub(crate) fn render(&self) -> Div {
        let viewport = self.viewport.clone();
        // The source field is behind all blur capture commands. The separate
        // foreground field is emitted last and must not dirty their sources.
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgb(0x1b354a))
            .child(self.back.clone())
            .children(self.panes.iter().cloned())
            .child(self.front.clone())
            .child(
                canvas(
                    move |bounds, _, _| {
                        viewport.set([bounds.size.width.into(), bounds.size.height.into()])
                    },
                    |_, _, _, _| (),
                )
                .absolute()
                .size_full()
                .left_0()
                .top_0(),
            )
    }
}
