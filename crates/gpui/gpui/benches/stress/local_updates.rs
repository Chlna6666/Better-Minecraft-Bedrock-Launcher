//! Deterministic small mutations amongst real, non-virtual trees. No market data.
use crate::retained::{CountedDiv, Counter, Counts, record};
use gpui::{
    App, Bounds, Context, Entity, IntoElement, PathBuilder, Render, ScrollHandle, Window, canvas,
    div, point, prelude::*, px, quad, relative, rgb, size, transparent_black,
};
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, rc::Rc, sync::Arc, time::Instant};
#[path = "terminal_columns.rs"]
mod terminal_columns;
use terminal_columns::{Columns, Geometry, GeometryReport, Probe, stable_cells};

const STABLE_ROW_PX: f32 = 18.;

const LANES: usize = 4;
const ROWS: usize = 256;
#[cfg(target_os = "windows")]
const TABLE_FONT: &str = "Consolas";
#[cfg(target_os = "macos")]
const TABLE_FONT: &str = "Menlo";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const TABLE_FONT: &str = "monospace";
const ROW_PX: f32 = 14.;
const MAX_BATCHES_PER_DRAW: usize = 8;
const INSTRUMENTS: [&str; 8] = ["ALP", "BER", "CED", "DEL", "ELM", "FIR", "GES", "HAZ"];
const HEADERS: [&str; LANES] = ["行情 / WATCH", "买盘 / BID", "卖盘 / ASK", "逐笔 / TAPE"];

#[derive(Debug, Default, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mutation {
    #[default]
    SameWidth,
    Width,
    Color,
    Geometry,
    Animation,
    Mixed,
}

#[derive(Debug, Default, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Surrounding {
    #[default]
    Stable,
    Scroll,
    Width,
    Mixed,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct Options {
    pub mutation: Mutation,
    pub context: Surrounding,
    pub targets: usize,
    pub scattered: bool,
    pub rate: usize,
    pub novel_labels: bool,
    pub burst: usize,
    pub seed: u64,
    pub columns: Columns,
    pub geometry_check: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            mutation: Mutation::SameWidth,
            context: Surrounding::Stable,
            targets: 1,
            scattered: false,
            rate: 0,
            novel_labels: false,
            burst: 1,
            seed: 82,
            columns: Columns::ReflowStress,
            geometry_check: false,
        }
    }
}

impl Options {
    pub(crate) fn stable_workspace() -> Self {
        Self {
            columns: Columns::Stable,
            ..Self::default()
        }
    }

    fn row_height(self) -> f32 {
        if self.columns == Columns::Stable {
            STABLE_ROW_PX
        } else {
            ROW_PX
        }
    }
    pub(crate) fn parse(&mut self, key: &str, value: &str) -> anyhow::Result<bool> {
        use anyhow::{bail, ensure};
        match key {
            "--local-columns" => {
                self.columns = match value {
                    "stable" => Columns::Stable,
                    "reflow-stress" => Columns::ReflowStress,
                    _ => bail!("unknown local column mode {value}"),
                }
            }
            "--local-geometry-check" => {
                self.geometry_check = match value {
                    "on" => true,
                    "off" => false,
                    _ => bail!("local geometry check must be on or off"),
                }
            }
            "--local-mutation" => {
                self.mutation = match value {
                    "same-width" => Mutation::SameWidth,
                    "width" => Mutation::Width,
                    "color" => Mutation::Color,
                    "geometry" => Mutation::Geometry,
                    "animation" => Mutation::Animation,
                    "mixed" => Mutation::Mixed,
                    _ => bail!("unknown local mutation {value}"),
                }
            }
            "--local-context" => {
                self.context = match value {
                    "stable" => Surrounding::Stable,
                    "scroll" => Surrounding::Scroll,
                    "width" => Surrounding::Width,
                    "mixed" => Surrounding::Mixed,
                    _ => bail!("unknown local context {value}"),
                }
            }
            "--local-targets" => {
                self.targets = value.parse()?;
                ensure!(
                    matches!(self.targets, 1 | 4 | 16),
                    "local targets must be 1, 4 or 16"
                );
            }
            "--local-pattern" => {
                self.scattered = match value {
                    "cluster" => false,
                    "spread" => true,
                    _ => bail!("unknown local pattern {value}"),
                }
            }
            "--local-rate" => {
                self.rate = value.parse()?;
                ensure!(self.rate <= 4000, "local rate must be 0..=4000");
            }
            "--local-burst" => {
                self.burst = value.parse()?;
                ensure!((1..=32).contains(&self.burst), "local burst must be 1..=32");
            }
            "--local-seed" => self.seed = value.parse()?,
            "--local-labels" => {
                self.novel_labels = match value {
                    "repeated" => false,
                    "novel" => true,
                    _ => bail!("unknown local label mode {value}"),
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

#[derive(Clone, Copy, Default, Debug, Serialize, Deserialize)]
pub(crate) struct Totals {
    pub offered: usize,
    pub consumed: usize,
    pub mutations: usize,
    pub geometry: usize,
    pub scroll: usize,
    pub resize: usize,
    pub reorder: usize,
    pub chart: usize,
    pub digest: u64,
}

impl Totals {
    fn since(self, before: Self) -> Self {
        Self {
            offered: self.offered - before.offered,
            consumed: self.consumed - before.consumed,
            mutations: self.mutations - before.mutations,
            geometry: self.geometry - before.geometry,
            scroll: self.scroll - before.scroll,
            resize: self.resize - before.resize,
            reorder: self.reorder - before.reorder,
            chart: self.chart - before.chart,
            digest: self.digest,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Report {
    pub(crate) mounted_rows: usize,
    inactive_spares: usize,
    pub(crate) warmup_callbacks: Counts,
    pub(crate) offered_since_warmup: Totals,
    pub(crate) pending_start: usize,
    pub(crate) pending_end: usize,
    pub(crate) max_pending: usize,
    pub(crate) input_age_us: crate::metrics::Distribution,
    callbacks: Counts,
    pub(crate) scene_checks: usize,
    pub(crate) scene_transitions: usize,
    pub(crate) geometry: Option<GeometryReport>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Visual {
    value: bool,
    wide: bool,
    highlight: bool,
    tall: bool,
    animation: u8,
}

impl Visual {
    fn resolved(mutation: Mutation, seq: usize, ordinal: usize) -> Mutation {
        if mutation == Mutation::Mixed {
            [
                Mutation::SameWidth,
                Mutation::Width,
                Mutation::Color,
                Mutation::Geometry,
                Mutation::Animation,
            ][(seq + ordinal) % 5]
        } else {
            mutation
        }
    }

    fn apply(&mut self, mutation: Mutation) {
        match mutation {
            Mutation::SameWidth => self.value = !self.value,
            Mutation::Width => self.wide = !self.wide,
            Mutation::Color => self.highlight = !self.highlight,
            Mutation::Geometry => self.tall = !self.tall,
            Mutation::Animation => self.animation = (self.animation + 1) % 24,
            Mutation::Mixed => unreachable!("packet resolves the individual mutation"),
        }
    }
}

struct Quote {
    id: usize,
    lane: usize,
    name: gpui::SharedString,
    size: gpui::SharedString,
    visual: Visual,
    price_cents: usize,
    live_price: Option<gpui::SharedString>,
    columns: Columns,
    probe: Option<Probe>,
    counter: Counter,
}

impl Render for Quote {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        record(&self.counter, |c| c.rebuilt += 1);
        let v = self.visual;
        let repeated = match (v.wide, v.value) {
            (false, false) => "101.21",
            (false, true) => "109.97",
            (true, false) => "48,101.21",
            (true, true) => "48,109.97",
        };
        if self.columns == Columns::Stable {
            let price = self
                .live_price
                .clone()
                .unwrap_or_else(|| match (v.wide, v.value) {
                    (false, false) => "101.21".into(),
                    (false, true) => "109.97".into(),
                    (true, false) => "-48,101.21".into(),
                    (true, true) => "148,109.97".into(),
                });
            let price_tone = if price.starts_with('-') {
                0xff9da8
            } else if self.lane == 0 {
                0xe2ebf6
            } else {
                [0xe2ebf6, 0x88ddb7, 0xf5a4ae, 0x8fc9ff][self.lane]
            };
            let depth_tone = [0x8bb9ff, 0x4fdca2, 0xef8292, 0x79aefa][self.lane];
            let ratio = 0.16 + ((self.id * 53 + usize::from(v.animation) * 3) % 73) as f32 / 100.;
            let depth = div()
                .relative()
                .flex_1()
                .min_w_0()
                .h(px(7.))
                .rounded(px(2.))
                .overflow_hidden()
                .bg(rgb(0x17283b))
                .child(
                    div()
                        .absolute()
                        .right_0()
                        .top_0()
                        .h_full()
                        .w(relative(ratio))
                        .rounded(px(2.))
                        .bg(rgb(depth_tone))
                        .opacity(0.54),
                );
            let mut inner = stable_cells(
                self.name.clone(),
                price,
                self.size.clone(),
                depth,
                price_tone,
            )
            .h(px(STABLE_ROW_PX + if v.tall { 3. } else { 0. }))
            .bg(rgb(if v.highlight {
                0x224151
            } else if self.id.is_multiple_of(2) {
                0x101c2b
            } else {
                0x122030
            }));
            if let Some(probe) = self.probe.clone() {
                let lane = self.lane;
                inner = inner.on_children_prepainted(move |bounds, _, _| {
                    probe.borrow_mut().columns(&bounds, lane, false);
                });
            }
            return CountedDiv {
                counter: self.counter.clone(),
                inner,
            };
        }
        let price = self.live_price.clone().unwrap_or_else(|| repeated.into());
        let bg = if v.highlight {
            0x2e515b
        } else if self.id.is_multiple_of(2) {
            0x142334
        } else {
            0x192b3e
        };
        let position = if v.animation < 12 {
            v.animation
        } else {
            24 - v.animation
        };
        let fill = 9. + (self.id % 18) as f32;
        let tone = if self.lane == 2 { 0xe895a0 } else { 0x83dec0 };
        CountedDiv {
            counter: self.counter.clone(),
            inner: div()
                .flex()
                .items_center()
                .flex_none()
                .w_full()
                .h(px(if v.tall { ROW_PX + 3. } else { ROW_PX }))
                .px(px(3.))
                .gap(px(3.))
                .whitespace_nowrap()
                .overflow_hidden()
                .bg(rgb(bg))
                .child(
                    div()
                        .w(px(46.))
                        .flex_none()
                        .text_color(rgb(0xa5b6cc))
                        .child(self.name.clone()),
                )
                // No fixed width: the width mutation repositions the sibling size column.
                .child(div().flex_none().text_color(rgb(tone)).child(price))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_right()
                        .child(self.size.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(39.))
                        .h(px(6.))
                        .overflow_hidden()
                        .child(
                            div()
                                .ml(px(f32::from(position)))
                                .w(px(fill))
                                .h(px(5.))
                                .rounded(px(2.))
                                .bg(rgb(tone))
                                .opacity(0.48),
                        ),
                ),
        }
    }
}

struct Panel {
    index: usize,
    rows: Vec<Entity<Quote>>,
    reserve: Entity<Quote>,
    scroll: ScrollHandle,
    columns: Columns,
    probe: Option<Probe>,
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.columns == Columns::Stable {
            let mut labels = stable_cells(
                "代码".into(),
                "价格".into(),
                "数量".into(),
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .overflow_hidden()
                    .child("深度"),
                0x90a3b9,
            )
            .h(px(18.))
            .text_color(rgb(0x90a3b9));
            if let Some(probe) = self.probe.clone() {
                let lane = self.index;
                labels = labels.on_children_prepainted(move |bounds, _, _| {
                    probe.borrow_mut().columns(&bounds, lane, true);
                });
            }
            let header = div()
                .flex_none()
                .bg(rgb(0x18273a))
                .child(
                    div()
                        .h(px(25.))
                        .px(px(7.))
                        .flex()
                        .items_center()
                        .justify_between()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(0xe1ebf7))
                        .child(HEADERS[self.index])
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::NORMAL)
                                .text_color(rgb(0x8aa1bb))
                                .child(["08 LIST", "BUY", "SELL", "LAST"][self.index]),
                        ),
                )
                .child(labels);
            let body = div()
                .id(("local-scroll", self.index))
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .children(self.rows.iter().cloned());
            let mut panel = div()
                .size_full()
                .min_w_0()
                .flex()
                .flex_col()
                .rounded(px(7.))
                .overflow_hidden()
                .border_1()
                .border_color(rgb(0x23354b))
                .bg(rgb(0x101c2b))
                .child(header)
                .child(body);
            if let Some(probe) = self.probe.clone() {
                let panel_index = self.index;
                panel = panel.on_children_prepainted(move |bounds, _, _| {
                    probe.borrow_mut().panel(panel_index, bounds);
                });
            }
            return panel;
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x17273a))
            .rounded(px(4.))
            .child(
                div()
                    .h(px(22.))
                    .flex_none()
                    .px(px(5.))
                    .child(HEADERS[self.index]),
            )
            .child(
                div()
                    .id(("local-scroll", self.index))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(self.rows.iter().cloned()),
            )
    }
}

#[derive(Clone, Copy)]
struct PanelSelection {
    anchor: [usize; LANES],
}

impl PanelSelection {
    fn targets(
        self,
        rows: usize,
        options: Options,
        seq: usize,
    ) -> impl Iterator<Item = (usize, usize)> {
        // A single animated row follows a continuous out-and-back cycle before moving to another identity.
        let target_seq = if options.mutation == Mutation::Animation {
            seq / 24
        } else {
            seq
        };
        let mix = scrambled(options.seed, target_seq);
        let lane = (mix as usize) % LANES;
        let first = ((mix >> 24) as usize) % 8;
        (0..options.targets).map(move |ordinal| {
            let (panel, relative) = if options.scattered {
                ((lane + ordinal) % LANES, 2 + ((first + 11 * ordinal) % 24))
            } else {
                (lane, 2 + first + ordinal)
            };
            (panel, (self.anchor[panel] + relative).min(rows - 1))
        })
    }
}

fn scrambled(seed: u64, seq: usize) -> u64 {
    let n = seed ^ ((seq as u64).wrapping_mul(0x9e3779b97f4a7c15));
    let n = (n ^ (n >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    let n = (n ^ (n >> 27)).wrapping_mul(0x94d049bb133111eb);
    n ^ (n >> 31)
}

struct TapeChart {
    step: usize,
    seed: u64,
}

impl Render for TapeChart {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let step = self.step;
        let seed = self.seed;
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let pos = |x: f32, y: f32| {
                    bounds.origin + point(bounds.size.width * x, bounds.size.height * y)
                };
                for i in 0..4 {
                    window.paint_quad(quad(
                        Bounds::new(
                            pos(0., (i as f32 + 1.) / 5.),
                            size(bounds.size.width, px(1.)),
                        ),
                        px(0.),
                        rgb(0x34485f),
                        px(0.),
                        transparent_black(),
                        Default::default(),
                    ));
                }
                let mut path = PathBuilder::stroke(px(1.3));
                for i in 0..128 {
                    let phase = (i + step) as f32;
                    let noise = ((scrambled(seed, i + step) & 127) as f32 / 127. - 0.5) * 0.1;
                    let p = pos(
                        i as f32 / 127.,
                        0.47 + 0.19 * (phase * 0.059).sin() + 0.13 * (phase * 0.197).sin() + noise,
                    );
                    if i == 0 {
                        path.move_to(p);
                    } else {
                        path.line_to(p);
                    }
                }
                window.paint_path(path.build().expect("fixed graph"), rgb(0x84dab8));
                let x = 0.12 + (step % 79) as f32 / 100.;
                window.paint_quad(quad(
                    Bounds::new(pos(x, 0.), size(px(1.), bounds.size.height)),
                    px(0.),
                    rgb(0xcdb9fd),
                    px(0.),
                    transparent_black(),
                    Default::default(),
                ));
            },
        )
        .w_full()
        .h(px(78.))
        .flex_none()
    }
}

pub(crate) struct Dashboard {
    panels: [Entity<Panel>; LANES],
    chart: Option<Entity<TapeChart>>,
    expanded: bool,
    columns: Columns,
}

impl Render for Dashboard {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let charts = self.chart.iter().cloned();
        let stable = self.columns == Columns::Stable;
        let title = stable.then(|| {
            div()
                .flex_none()
                .h(px(33.))
                .px(px(8.))
                .flex()
                .items_center()
                .justify_between()
                .rounded(px(7.))
                .bg(rgb(0x18273a))
                .text_color(rgb(0xdce7f5))
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_size(px(12.))
                        .child("行情工作台"),
                )
                .child(div().text_color(rgb(0x9bb1c9)).child("SIM · 模拟行情"))
        });
        static FEATURES: std::sync::LazyLock<gpui::FontFeatures> = std::sync::LazyLock::new(|| {
            gpui::FontFeatures(Arc::new(vec![("tnum".into(), 1), ("calt".into(), 0)]))
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(5.))
            .min_h_0()
            .text_size(px(10.))
            .line_height(px(12.))
            .font_family(TABLE_FONT)
            .text_color(rgb(0xe6edf8))
            .when(stable, |d| {
                let mut font = gpui::font(TABLE_FONT);
                font.features = (*FEATURES).clone();
                d.font(font).bg(rgb(0x0c1521)).p(px(7.)).gap(px(7.))
            })
            .children(title)
            .children(charts)
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap(px(4.))
                    .children(self.panels.iter().enumerate().map(|(i, panel)| {
                        div()
                            .h_full()
                            .min_w_0()
                            .when(i == 0 && self.expanded, |d| d.w(px(205.)).flex_none())
                            .when(i != 0 || !self.expanded, |d| d.flex_1())
                            .child(panel.clone())
                    })),
            )
    }
}

pub(crate) struct Workspace {
    options: Options,
    workspace: Entity<Dashboard>,
    panels: [Entity<Panel>; LANES],
    chart: Option<Entity<TapeChart>>,
    per_lane: usize,
    selection: PanelSelection,
    counter: Counter,
    totals: Totals,
    measured_from: Totals,
    measured_callbacks: Counts,
    age_samples: Vec<u64>,
    measuring: bool,
    max_pending: usize,
    scene_checks: usize,
    scene_transitions: usize,
    started_at: Option<Instant>,
    geometry: Option<Probe>,
}

impl Workspace {
    pub(crate) fn new(options: Options, load: usize, combined: bool, cx: &mut App) -> Self {
        let per_lane = ROWS * load;
        let counter = Counter::default();
        let geometry = options
            .geometry_check
            .then(|| Rc::new(RefCell::new(Geometry::default())));
        let panels = std::array::from_fn(|lane| {
            let mut make = |position: usize| {
                let id = lane * (per_lane + 1) + position;
                cx.new(|_| Quote {
                    id,
                    lane,
                    name: format!("{}{:02}", INSTRUMENTS[id % 8], (id / 8) % 100).into(),
                    size: format!("{:04}", 50 + id * 43 % 9321).into(),
                    visual: Visual::default(),
                    price_cents: 0,
                    live_price: None,
                    columns: options.columns,
                    probe: (position % 32 < 10).then(|| geometry.clone()).flatten(),
                    counter: counter.clone(),
                })
            };
            let rows = (0..per_lane).map(&mut make).collect();
            let reserve = make(per_lane);
            cx.new(|_| Panel {
                index: lane,
                rows,
                reserve,
                scroll: ScrollHandle::new(),
                columns: options.columns,
                probe: geometry.clone(),
            })
        });
        let chart = combined.then(|| {
            cx.new(|_| TapeChart {
                step: 0,
                seed: options.seed,
            })
        });
        let workspace = cx.new(|_| Dashboard {
            panels: panels.clone(),
            chart: chart.clone(),
            expanded: false,
            columns: options.columns,
        });
        Self {
            options,
            workspace,
            panels,
            chart,
            per_lane,
            selection: PanelSelection { anchor: [0; LANES] },
            counter,
            totals: Totals::default(),
            measured_from: Totals::default(),
            measured_callbacks: Counts::default(),
            age_samples: Vec::new(),
            measuring: false,
            max_pending: 0,
            scene_checks: 0,
            scene_transitions: 0,
            started_at: None,
            geometry,
        }
    }

    pub(crate) fn render(&self) -> Entity<Dashboard> {
        self.workspace.clone()
    }

    pub(crate) fn start_measurement(&mut self) {
        self.measuring = true;
        self.measured_from = self.totals;
        self.measured_callbacks = self.counter.get();
        self.max_pending = self.totals.offered - self.totals.consumed;
        self.age_samples.clear();
    }

    fn packet(&mut self, seq: usize, cx: &mut App) {
        for (ordinal, (lane, row)) in self
            .selection
            .targets(self.per_lane, self.options, seq)
            .enumerate()
        {
            let row = self.panels[lane].read(cx).rows[row].clone();
            let mutation = Visual::resolved(self.options.mutation, seq, ordinal);
            let state = row.update(cx, |row, cx| {
                row.visual.apply(mutation);
                if self.options.novel_labels
                    && matches!(mutation, Mutation::SameWidth | Mutation::Width)
                {
                    let next = 10_000
                        + scrambled(self.options.seed ^ row.id as u64, seq) as usize % 90_000;
                    let next = if next == row.price_cents {
                        10_000 + (next - 10_000 + 1) % 90_000
                    } else {
                        next
                    };
                    row.price_cents = next;
                    let suffix = format!("{:03}.{:02}", next / 100, next % 100);
                    row.live_price = Some(if row.visual.wide {
                        if row.columns == Columns::Stable {
                            match (row.visual.value, seq % 7) {
                                (_, 0) => format!("-1,204,009,{suffix}").into(),
                                (true, _) => format!("48,{suffix}").into(),
                                (false, _) => format!("-48,{suffix}").into(),
                            }
                        } else {
                            format!("48,{suffix}").into()
                        }
                    } else {
                        if row.columns == Columns::Stable
                            && mutation == Mutation::Width
                            && row.visual.value
                        {
                            format!("-{suffix}").into()
                        } else {
                            suffix.into()
                        }
                    });
                }
                cx.notify();
                let v = row.visual;
                (
                    row.id,
                    u64::from(v.value)
                        | (u64::from(v.wide) << 1)
                        | (u64::from(v.highlight) << 2)
                        | (u64::from(v.tall) << 3)
                        | (u64::from(v.animation) << 4)
                        | ((row.price_cents as u64) << 12),
                )
            });
            self.totals.mutations += 1;
            self.totals.geometry += usize::from(mutation == Mutation::Geometry);
            self.totals.digest =
                self.totals.digest.rotate_left(13) ^ scrambled(state.1, state.0 + seq);
        }
        let lane = (seq / 24) % LANES;
        if matches!(
            self.options.context,
            Surrounding::Scroll | Surrounding::Mixed
        ) && seq > 0
            && seq.is_multiple_of(24)
        {
            let anchor = (self.selection.anchor[lane] + 13) % (self.per_lane - 40);
            self.selection.anchor[lane] = anchor;
            self.panels[lane].update(cx, |panel, cx| {
                panel.scroll.set_offset(point(
                    px(0.),
                    px(-(anchor as f32) * self.options.row_height()),
                ));
                cx.notify();
            });
            self.totals.scroll += 1;
        }
        if matches!(
            self.options.context,
            Surrounding::Width | Surrounding::Mixed
        ) && seq > 0
            && seq.is_multiple_of(19)
        {
            self.workspace.update(cx, |dashboard, cx| {
                dashboard.expanded = !dashboard.expanded;
                cx.notify();
            });
            self.totals.resize += 1;
        }
        if let Some(chart) = &self.chart {
            if seq.is_multiple_of(3) {
                chart.update(cx, |chart, cx| {
                    chart.step = seq + 1;
                    cx.notify();
                });
                self.totals.chart += 1;
            }
            if seq > 0 && seq.is_multiple_of(29) {
                let lane = 1 + (seq / 29) % 2;
                let row = self.selection.anchor[lane] + 8;
                self.panels[lane].update(cx, |panel, cx| {
                    panel.rows.swap(row, row + 1);
                    std::mem::swap(&mut panel.rows[row], &mut panel.reserve);
                    cx.notify();
                });
                self.totals.reorder += 1;
            }
        }
    }

    pub(crate) fn advance(&mut self, cx: &mut App) -> bool {
        let now = Instant::now();
        let start = *self.started_at.get_or_insert(now);
        let elapsed_us = now.saturating_duration_since(start).as_micros() as usize;
        let ready = if self.options.rate == 0 {
            self.totals.offered + 1
        } else {
            let regular = elapsed_us.saturating_mul(self.options.rate) / 1_000_000;
            (1 + regular / self.options.burst) * self.options.burst
        };
        self.totals.offered = ready;
        let debt = ready - self.totals.consumed;
        if self.measuring {
            self.max_pending = self.max_pending.max(debt);
        }
        for _ in 0..debt.min(MAX_BATCHES_PER_DRAW) {
            let seq = self.totals.consumed;
            self.packet(seq, cx);
            if self.measuring && self.options.rate != 0 {
                let due_us =
                    (seq / self.options.burst * self.options.burst) * 1_000_000 / self.options.rate;
                self.age_samples
                    .push(elapsed_us.saturating_sub(due_us) as u64);
            }
            self.totals.consumed += 1;
        }
        debt != 0
    }

    pub(crate) fn note_scene(&mut self, changed: bool) {
        self.scene_checks += 1;
        self.scene_transitions += usize::from(changed);
    }

    pub(crate) fn note_geometry(&mut self, cx: &App) -> anyhow::Result<()> {
        let Some(probe) = &self.geometry else {
            return Ok(());
        };
        anyhow::ensure!(
            self.options.columns == Columns::Stable,
            "geometry assertions require --local-columns=stable"
        );
        let mut probe = probe.borrow_mut();
        let scroll = std::array::from_fn(|lane| {
            let panel = self.panels[lane].read(cx);
            let handle = &panel.scroll;
            let top = handle.top_item();
            for row in top..=handle.bottom_item() {
                if let (Some(bounds), Some(quote)) =
                    (handle.bounds_for_item(row), panel.rows.get(row))
                {
                    probe.row_height(lane, row, bounds.size.height, quote.read(cx).visual.tall);
                }
            }
            (handle.offset(), top)
        });
        probe.observe(scroll, self.totals)
    }

    pub(crate) fn report(&self) -> Report {
        Report {
            mounted_rows: self.per_lane * LANES,
            inactive_spares: LANES,
            warmup_callbacks: self.measured_callbacks,
            offered_since_warmup: self.totals.since(self.measured_from),
            pending_start: self.measured_from.offered - self.measured_from.consumed,
            pending_end: self.totals.offered - self.totals.consumed,
            max_pending: self.max_pending,
            input_age_us: crate::metrics::distribution(self.age_samples.iter().copied()),
            callbacks: self.counter.get().since(self.measured_callbacks),
            scene_checks: self.scene_checks,
            scene_transitions: self.scene_transitions,
            geometry: self.geometry.as_ref().map(|value| value.borrow().report),
        }
    }
}
