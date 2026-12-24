//! One local paint surface per metric. Grid, bars, and the active annotation
//! share a baseline and one frame timestamp; annotations never create hitboxes.
use super::{
    DailyPoint, ManagePageView, StatisticsRange, day_label, format_duration, paint_day_detail,
};
use crate::i18n::Locale;
use crate::ui::animation::statistics_entrance_spec;
use crate::ui::theme::ThemeColors;
use crate::ui::views::manage::state::ManagePageState;
use chrono::NaiveDate;
use gpui::*;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

const AXIS: f32 = 68.;
const DATES: f32 = 28.;
// A local annotation stays inside the chart without reserving a large empty
// strip above every bar. Leave enough headroom for the upper tick and label.
const CAP: f32 = 24.;
const MAX_DAYS: usize = 14;

pub(super) fn plot_height(viewport: Size<Pixels>) -> Pixels {
    // Leave room for the calendar and its two toolbars in the normal window.
    // At very short heights the enclosing tab scrolls, never the plot.
    let chrome = crate::ui::components::page_shell::compact_chrome_extra(viewport.width);
    (viewport.height - chrome - px(540.)).clamp(px(116.), px(216.))
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Metric {
    #[default]
    Duration,
    Launches,
}

impl Metric {
    pub(super) fn title(self) -> SharedString {
        match self {
            Self::Duration => t!("ManagePage.stats_daily_play_time"),
            Self::Launches => t!("ManagePage.stats_daily_launches"),
        }
    }

    pub(super) fn value(self, day: &DailyPoint) -> u64 {
        match self {
            Self::Duration => day.play_time,
            Self::Launches => day.sessions,
        }
    }

    fn label(self, value: u64) -> SharedString {
        match self {
            Self::Duration => format_duration(value),
            Self::Launches => t!("ManagePage.stats_count", count = value),
        }
    }

    fn tick(self, value: u64, step: u64) -> SharedString {
        match self {
            _ if value == 0 => "0".into(),
            Self::Duration if step < 60 => t!("ManagePage.stats_seconds", seconds = value),
            Self::Duration if step < 3600 || !step.is_multiple_of(3600) => {
                t!("ManagePage.stats_minutes", minutes = value / 60)
            }
            Self::Duration => t!("ManagePage.stats_hours", hours = value / 3600),
            Self::Launches => self.label(value),
        }
    }

    /// A small integer scale with natural time boundaries and no fractional launches.
    fn scale(self, maximum: u64) -> (u64, u64) {
        let minimum = maximum.div_ceil(3).max(1);
        let step = match self {
            Self::Duration => [
                1, 2, 5, 10, 15, 20, 30, 60, 120, 300, 600, 900, 1200, 1800, 3600, 7200, 10800,
                14400, 21600, 28800, 43200, 86400,
            ]
            .into_iter()
            .find(|step| *step >= minimum)
            .unwrap_or(minimum),
            Self::Launches => {
                let base = 10u64.pow(minimum.ilog10());
                [1, 2, 3, 5, 10]
                    .into_iter()
                    .map(|m| base.saturating_mul(m))
                    .find(|step| *step >= minimum)
                    .unwrap_or(minimum)
            }
        };
        (step, maximum.div_ceil(step).max(1))
    }

    pub(super) fn prepare(
        self,
        days: &[DailyPoint],
        range: StatisticsRange,
        locale: Locale,
    ) -> Option<Plot> {
        let maximum = days.iter().map(|day| self.value(day)).max()?;
        if maximum == 0
            && days
                .iter()
                .all(|day| day.play_time == 0 && day.sessions == 0)
        {
            return None;
        }
        let (step, divisions) = self.scale(maximum);
        let ceiling = step.saturating_mul(divisions);
        let ticks = (0..=divisions)
            .map(|i| self.tick(i.saturating_mul(step), step))
            .collect();
        let mut total = 0u64;
        let marks = days
            .iter()
            .map(|day| {
                let value = self.value(day);
                total = total.saturating_add(value);
                Mark {
                    day: *day,
                    ratio: value as f32 / ceiling as f32,
                    label: day_label(day.date, range, locale).into(),
                }
            })
            .collect();
        Some(Plot {
            metric: self,
            locale,
            total: self.label(total),
            ticks,
            marks,
        })
    }
}

#[derive(PartialEq)]
struct Mark {
    day: DailyPoint,
    ratio: f32,
    label: SharedString,
}

#[derive(PartialEq)]
pub(super) struct Plot {
    metric: Metric,
    locale: Locale,
    pub(super) total: SharedString,
    ticks: Vec<SharedString>,
    marks: Vec<Mark>,
}

impl Plot {
    pub(super) fn mount(
        self,
        path: &SharedString,
        colors: &ThemeColors,
        state: &ManagePageState,
        day: NaiveDate,
        window: &mut Window,
        cx: &mut Context<ManagePageView>,
    ) -> impl IntoElement + use<> {
        let owner = cx.entity().downgrade();
        let id = match self.metric {
            Metric::Duration => "statistics-duration-plot",
            Metric::Launches => "statistics-launches-plot",
        };
        let now = window.animation_time();
        let motion = !crate::core::ui_prefs::reduced_motion();
        let enter = motion && state.tab_animation_active(now);
        let colors = colors.system_actions();
        // Use an independent owner: animating this plot must not invalidate the
        // tab body, rebuild the summary, or replay the parent entrance.
        window.with_global_id(id.into(), |id, window| {
            window.with_element_state(id, |prior: Option<Entity<PlotView>>, window| {
                let view = match prior {
                    Some(view) => {
                        view.update(cx, |this, cx| {
                            this.owner = owner.clone();
                            if this.path != *path || this.sequence != state.tab_anim_seq {
                                this.path = path.clone();
                                this.sequence = state.tab_anim_seq;
                                this.transition = Transition::start(now, enter);
                                this.hover = None;
                                this.cursor = None;
                            } else if *this.plot != self {
                                this.transition =
                                    this.transition.retarget(&this.plot, &self, now, motion);
                                this.hover = None;
                                this.cursor = None;
                            } else if this.colors == colors
                                && this.day == day
                                && (motion || this.transition.started.is_none())
                            {
                                return;
                            }
                            if !motion {
                                this.transition.started = None;
                            }
                            this.colors = colors;
                            this.day = day;
                            this.plot = Rc::new(self);
                            cx.notify();
                        });
                        view
                    }
                    None => cx.new(|cx| {
                        let focus = cx.focus_handle().tab_stop(true);
                        let blur = cx.on_blur(&focus, window, |this: &mut PlotView, _, cx| {
                            if this.cursor.take().is_some() | this.hover.take().is_some() {
                                cx.notify();
                            }
                        });
                        PlotView {
                            owner,
                            path: path.clone(),
                            sequence: state.tab_anim_seq,
                            plot: Rc::new(self),
                            colors,
                            transition: Transition::start(now, enter),
                            hover: None,
                            cursor: None,
                            day,
                            focus,
                            _blur: blur,
                        }
                    }),
                };
                (view.clone(), view)
            })
        })
    }
}

struct Transition {
    started: Option<Instant>,
    from: [f32; MAX_DAYS],
}

impl Transition {
    fn start(now: Instant, animate: bool) -> Self {
        Self {
            started: animate.then_some(now),
            from: [0.; MAX_DAYS],
        }
    }

    fn sample(&self, plot: &Plot, now: Instant) -> ([f32; MAX_DAYS], bool) {
        let t = self.started.map_or(1., |start| {
            statistics_entrance_spec()
                .sample_elapsed(now.saturating_duration_since(start))
                .eased_progress
        });
        let mut ratios = [0.; MAX_DAYS];
        for (i, mark) in plot.marks.iter().enumerate() {
            ratios[i] = self.from[i] + (mark.ratio - self.from[i]) * t;
        }
        (ratios, t < 1.)
    }

    fn retarget(&self, old: &Plot, next: &Plot, now: Instant, motion: bool) -> Self {
        // The last seven dates are shared by both ranges. Changes to their
        // scale or a live checkpoint start from the visible height, never zero.
        let (shown, _) = self.sample(old, now);
        let mut result = Self::start(now, false);
        for (i, mark) in next.marks.iter().enumerate() {
            let from = old
                .marks
                .iter()
                .position(|prev| prev.day.date == mark.day.date)
                .map_or(0., |j| shown[j]);
            result.from[i] = from;
            if motion && from != mark.ratio {
                result.started = Some(now);
            }
        }
        result
    }
}

struct PlotView {
    owner: WeakEntity<ManagePageView>,
    path: SharedString,
    sequence: u64,
    plot: Rc<Plot>,
    colors: ThemeColors,
    transition: Transition,
    hover: Option<usize>,
    cursor: Option<usize>,
    day: NaiveDate,
    focus: FocusHandle,
    _blur: Subscription,
}

impl PlotView {
    fn inspect(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let pointer_takes_over = index.is_some() && self.cursor.take().is_some();
        if self.hover != index || pointer_takes_over {
            self.hover = index;
            cx.notify();
        }
    }

    fn activate(&self, index: usize, cx: &mut Context<Self>) {
        let Some(mark) = self.plot.marks.get(index) else {
            return;
        };
        let Some(last) = self.plot.marks.last() else {
            return;
        };
        let date = mark.day.date;
        let end = last.day.date;
        let _ = self.owner.update(cx, |page, cx| {
            if page
                .statistics_controls
                .select_from_plot(&self.path, date, end)
            {
                page.tab_body_view.update(cx, |_, cx| cx.notify());
            }
        });
    }

    fn navigate(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let last = self.plot.marks.len() - 1;
        let current = self
            .cursor
            .or_else(|| {
                self.plot
                    .marks
                    .iter()
                    .position(|mark| mark.day.date == self.day)
            })
            .unwrap_or(last);
        let next = match key {
            "left" => current.saturating_sub(1),
            "right" => (current + 1).min(last),
            "home" => 0,
            "end" => last,
            "enter" | "space" => {
                self.activate(current, cx);
                return true;
            }
            "escape" => {
                self.cursor = None;
                self.hover = None;
                cx.notify();
                return true;
            }
            _ => return false,
        };
        if self.cursor != Some(next) || self.hover.is_some() {
            self.cursor = Some(next);
            self.hover = None;
            cx.notify();
        }
        true
    }
}

impl Render for PlotView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if crate::core::ui_prefs::reduced_motion() {
            self.transition.started = None;
        }
        let (ratios, running) = self.transition.sample(&self.plot, window.animation_time());
        if running {
            window.request_animation_frame();
        } else {
            self.transition.started = None;
        }
        let data = self.plot.clone();
        let colors = self.colors;
        let inspected = self
            .hover
            .or(self.cursor.filter(|_| self.focus.is_focused(window)));
        let day = self.day;
        let bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
        let capture = bounds.clone();
        let pointer = bounds.clone();
        // The single native canvas owns one stable hit region. Bar height,
        // tooltips and animation never move or cover the hit columns.
        div()
            .on_children_prepainted(move |children, _, _| capture.set(children.first().copied()))
            .id("daily-plot")
            .debug_selector(|| "statistics-daily-cells".into())
            .size_full()
            .track_focus(&self.focus)
            .cursor_pointer()
            .focus_visible(|s| s.bg(colors.accent.alpha(0.045)))
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                let index = pointer.get().and_then(|bounds| {
                    Geometry::new(bounds, this.plot.marks.len()).hit(event.position)
                });
                this.inspect(index, cx);
            }))
            .on_hover(cx.listener(|this, inside: &bool, _, cx| {
                if !*inside {
                    this.inspect(None, cx);
                }
            }))
            .on_scroll_wheel(cx.listener(|this, _, _, cx| this.inspect(None, cx)))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if let Some(index) = bounds.get().and_then(|bounds| {
                    Geometry::new(bounds, this.plot.marks.len()).hit(event.position())
                }) {
                    this.cursor = None;
                    this.inspect(Some(index), cx);
                    this.focus.focus(window, cx);
                    this.activate(index, cx);
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if this.navigate(event.keystroke.key.as_str(), cx) {
                    cx.stop_propagation();
                }
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        data.paint(bounds, &colors, &ratios, inspected, day, window, cx);
                    },
                )
                .size_full(),
            )
    }
}

struct Geometry {
    area: Bounds<Pixels>,
    baseline: Pixels,
    height: Pixels,
    pitch: Pixels,
}

impl Geometry {
    fn new(area: Bounds<Pixels>, days: usize) -> Self {
        Self {
            area,
            baseline: area.bottom() - px(DATES),
            height: (area.size.height - px(DATES + CAP)).max(px(0.)),
            pitch: (area.size.width - px(AXIS)).max(px(0.)) / days as f32,
        }
    }

    fn mark(&self, i: usize, ratio: f32) -> Bounds<Pixels> {
        let center = self.area.left() + self.pitch * (i as f32 + 0.5);
        let width = (self.pitch * 0.54).min(px(34.));
        let height = if ratio <= 0. {
            px(0.)
        } else {
            (self.height * ratio)
                .round()
                .clamp(px(1.), self.height.max(px(1.)))
        };
        Bounds::new(
            point((center - width / 2.).round(), self.baseline - height),
            size(width.round(), height),
        )
    }

    fn hit(&self, position: Point<Pixels>) -> Option<usize> {
        if self.pitch < px(1.)
            || position.x < self.area.left()
            || position.x >= self.area.right() - px(AXIS)
            || position.y < self.area.top()
            || position.y >= self.area.bottom()
        {
            return None;
        }
        Some(((position.x - self.area.left()) / self.pitch).floor() as usize)
    }
}

pub(super) fn line(
    window: &Window,
    text: &SharedString,
    color: Hsla,
    size: f32,
    weight: FontWeight,
) -> ShapedLine {
    let mut style = window.text_style();
    style.color = color;
    style.font_weight = weight;
    window
        .text_system()
        .shape_line(text.clone(), px(size), &[style.to_run(text.len())], None)
}

impl Plot {
    fn paint(
        &self,
        bounds: Bounds<Pixels>,
        colors: &ThemeColors,
        ratios: &[f32; MAX_DAYS],
        inspected: Option<usize>,
        day: NaiveDate,
        window: &mut Window,
        cx: &mut App,
    ) {
        let geo = Geometry::new(bounds, self.marks.len());
        if geo.pitch < px(1.) || geo.height < px(1.) {
            return;
        }
        let right = bounds.right() - px(AXIS);
        let tick_count = self.ticks.len() - 1;
        for (i, tick) in self.ticks.iter().enumerate() {
            let y = geo.baseline - (geo.height * i as f32 / tick_count as f32).round();
            let guide = Bounds::new(point(bounds.left(), y), size(right - bounds.left(), px(1.)));
            window.paint_quad(fill(guide, colors.border));
            let text = line(window, tick, colors.text_secondary, 12., FontWeight::NORMAL);
            let _ = text.paint(point(right + px(9.), y - px(8.)), px(16.), window, cx);
        }
        // Thin date labels on narrow charts; all data and hit targets remain present.
        let every = (px(42.) / geo.pitch).ceil().max(1.) as usize;
        let last = self.marks.len() - 1;
        for (i, mark) in self.marks.iter().enumerate() {
            let bar = geo.mark(i, ratios[i]);
            let locked = mark.day.date == day;
            let active = inspected == Some(i);
            let highlighted = locked || active;
            if bar.size.height > px(0.) {
                let color = if locked {
                    colors.accent
                } else if active {
                    colors.accent.alpha(0.72)
                } else {
                    colors.accent.alpha(0.40)
                };
                let radius = (bar.size.height / 2.).min(bar.size.width / 2.).min(px(5.));
                window.paint_quad(fill(bar, color).corner_radii(Corners {
                    top_left: radius,
                    top_right: radius,
                    bottom_left: radius.min(px(1.)),
                    bottom_right: radius.min(px(1.)),
                }));
            }
            if highlighted && bar.size.height == px(0.) {
                let dot = Bounds::new(
                    point(bar.center().x - px(2.5), geo.baseline - px(2.5)),
                    size(px(5.), px(5.)),
                );
                window.paint_quad(
                    fill(
                        dot,
                        if locked {
                            colors.text_muted
                        } else {
                            colors.text_muted.alpha(0.72)
                        },
                    )
                    .corner_radii(px(2.5)),
                );
            }
            if (last - i).is_multiple_of(every) {
                let ink = if highlighted {
                    colors.text_primary
                } else {
                    colors.text_secondary
                };
                let text = line(window, &mark.label, ink, 12., FontWeight::NORMAL);
                let x = (bar.center().x - text.width / 2.)
                    .max(bounds.left())
                    .round();
                let _ = text.paint(point(x, geo.baseline + px(4.)), px(17.), window, cx);
            }
        }

        // Paint last, inside the existing chart. The marker uses the exact
        // animated top, including a day with zero starts or zero play time.
        if let Some(i) = inspected
            && let Some(mark) = self.marks.get(i)
        {
            let bar = geo.mark(i, ratios[i]);
            let anchor = Bounds::new(
                point(bar.center().x - px(1.), bar.top()),
                size(px(2.), px(1.)),
            );
            paint_day_detail(bounds, anchor, mark.day, self.locale, colors, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn plot(range: StatisticsRange, seconds: &[u64]) -> Plot {
        let first = NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
        let entries = (0..range.days())
            .rev()
            .map(|offset| DailyPoint {
                date: first.checked_sub_days(chrono::Days::new(offset)).unwrap(),
                sessions: 1,
                play_time: seconds.get(offset as usize).copied().unwrap_or_default(),
            })
            .collect::<Vec<_>>();
        Metric::Duration
            .prepare(&entries, range, Locale::ZhCn)
            .unwrap()
    }

    #[::core::prelude::v1::test]
    fn interrupted_date_range_transition_keeps_visible_heights_and_finishes() {
        let week = plot(StatisticsRange::Week, &[0, 0, 0, 709, 5114]);
        let fortnight = plot(
            StatisticsRange::Fortnight,
            &[0, 0, 0, 709, 5114, 0, 0, 0, 8200],
        );
        let start = Instant::now();
        let first = Transition::start(start, true);
        let middle = start + Duration::from_millis(57);
        let shown = first.sample(&week, middle).0;
        assert!(shown[3] > 0. && shown[3] < week.marks[3].ratio);
        let widen = first.retarget(&week, &fortnight, middle, true);
        assert_eq!(shown[3], widen.sample(&fortnight, middle).0[10]);
        let again = middle + Duration::from_millis(41);
        let narrow = widen.retarget(&fortnight, &week, again, true);
        assert_eq!(
            widen.sample(&fortnight, again).0[9],
            narrow.sample(&week, again).0[2]
        );
        assert!(!narrow.sample(&week, again + Duration::from_millis(300)).1);
        let reduced = first.retarget(&week, &fortnight, middle, false);
        let (immediate, running) = reduced.sample(&fortnight, middle);
        assert!(!running);
        assert!((immediate[10] - fortnight.marks[10].ratio).abs() < f32::EPSILON);
    }

    #[::core::prelude::v1::test]
    fn full_day_card_fits_the_plot_and_hit_columns_are_stable_through_growth() {
        use super::super::detail_card_bounds;
        for n in [7, 14] {
            for width in [320., 680., 1003., 1120.] {
                for height in [116., 138., 228.] {
                    let bounds = Bounds::new(point(px(33.), px(147.)), size(px(width), px(height)));
                    let geo = Geometry::new(bounds, n);
                    for index in 0..n {
                        for step in 0..=100 {
                            let bar = geo.mark(index, step as f32 * 0.01);
                            let anchor = Bounds::new(
                                point(bar.center().x - px(1.), bar.top()),
                                size(px(2.), px(1.)),
                            );
                            let card = detail_card_bounds(bounds, anchor, size(px(160.), px(60.)))
                                .unwrap();
                            assert!(card.left() >= bounds.left() && card.right() <= bounds.right());
                            assert!(card.top() >= bounds.top() && card.bottom() <= bounds.bottom());
                            assert_eq!(
                                geo.hit(point(bar.center().x, geo.baseline + px(4.))),
                                Some(index)
                            );
                            assert_eq!(bar.bottom(), geo.baseline);
                            assert_eq!(bar.size.height > px(0.), step > 0);
                        }
                    }
                    assert_eq!(
                        geo.hit(point(bounds.right() - px(AXIS) + px(1.), geo.baseline)),
                        None
                    );
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn zero_launches_do_not_hide_recorded_play_duration() {
        let day = DailyPoint {
            date: NaiveDate::from_ymd_opt(2026, 12, 16).unwrap(),
            play_time: 240,
            sessions: 0,
        };
        let plot = Metric::Launches
            .prepare(&[day], StatisticsRange::Week, Locale::EnUs)
            .unwrap();
        assert_eq!(plot.marks[0].day, day);
        assert_eq!(plot.marks[0].ratio, 0.);
    }
    #[::core::prelude::v1::test]
    fn ticks_are_distinct_and_cover_all_positive_values() {
        for metric in [Metric::Duration, Metric::Launches] {
            for maximum in [1, 2, 3, 59, 60, 89, 90, 709, 5114, 90_000, u64::MAX] {
                let (step, n) = metric.scale(maximum);
                assert!((1..=3).contains(&n));
                assert!(step.saturating_mul(n) >= maximum);
                for i in 1..=n {
                    assert_ne!(
                        metric.tick(step.saturating_mul(i - 1), step),
                        metric.tick(step.saturating_mul(i), step)
                    );
                }
            }
        }
    }
}
