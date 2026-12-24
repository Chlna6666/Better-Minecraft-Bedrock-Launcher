//! Daily aggregate projection and one focusable GPUI surface for the activity calendar.
use super::chart::Metric;
use super::{DailyPoint, day_detail, paint_day_detail, point_for, weekday_label};
use crate::core::version::game_info::GameInfo;
use crate::i18n::Locale;
use crate::ui::theme::ThemeColors;
use chrono::{Datelike, Days, Months, NaiveDate, Weekday};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

const WEEK: usize = 7;
const LABEL: f32 = 32.;
const GRID_TOP: f32 = 3.;
const MONTH_AXIS: f32 = 18.;
const ROW: f32 = 14.;

pub(super) fn height() -> Pixels {
    px(GRID_TOP + WEEK as f32 * ROW + MONTH_AXIS)
}

pub(super) fn first_day(today: NaiveDate) -> NaiveDate {
    today
        .checked_sub_months(Months::new(12))
        .and_then(|date| date.succ_opt())
        .unwrap_or(today)
}

pub(super) fn recent_day(info: &GameInfo, today: NaiveDate) -> NaiveDate {
    let start = today.checked_sub_days(Days::new(6)).unwrap_or(today);
    info.daily
        .range(start..=today)
        .rfind(|(_, day)| day.play_time > 0 || day.sessions > 0)
        .map_or(today, |(&date, _)| date)
}

pub(super) fn week_end(date: NaiveDate, today: NaiveDate) -> NaiveDate {
    let until_sunday = 6 - date.weekday().num_days_from_monday();
    date.checked_add_days(Days::new(u64::from(until_sunday)))
        .unwrap_or(today)
        .min(today)
}

struct DaysInView {
    first: NaiveDate,
    today: NaiveDate,
    leading: usize,
    weeks: usize,
    entries: Vec<DailyPoint>,
    active: usize,
    months: Vec<(usize, SharedString)>,
}

impl DaysInView {
    fn new(info: &GameInfo, today: NaiveDate, locale: Locale) -> Self {
        let first = first_day(today);
        let leading = first.weekday().num_days_from_monday() as usize;
        let count = (today - first).num_days() as usize + 1;
        let weeks = (leading + count).div_ceil(WEEK);
        let mut entries = Vec::with_capacity(count);
        let mut months = Vec::with_capacity(13);
        let mut active = 0;
        for (i, date) in first.iter_days().take(count).enumerate() {
            let entry = point_for(info, date);
            active += usize::from(entry.play_time > 0 || entry.sessions > 0);
            // Keep the leading partial month in the data and in the date-range
            // caption, not as a duplicate tick displacing the next full month.
            if date.day() == 1 {
                let label = match locale {
                    Locale::EnUs => date.format("%b").to_string(),
                    Locale::KoKr => format!("{}월", date.month()),
                    _ => format!("{}月", date.month()),
                };
                months.push(((leading + i) / WEEK, label.into()));
            }
            entries.push(entry);
        }
        Self {
            first,
            today,
            leading,
            weeks,
            entries,
            active,
            months,
        }
    }

    fn slot(&self, date: NaiveDate) -> Option<usize> {
        self.entry(date)
            .map(|entry| self.leading + (entry.date - self.first).num_days() as usize)
    }

    fn entry(&self, date: NaiveDate) -> Option<&DailyPoint> {
        let index = usize::try_from((date - self.first).num_days()).ok()?;
        self.entries.get(index)
    }

    fn date_at(&self, slot: usize) -> Option<NaiveDate> {
        self.entries
            .get(slot.checked_sub(self.leading)?)
            .map(|entry| entry.date)
    }

    fn shift(&self, date: NaiveDate, amount: i64) -> NaiveDate {
        let i = (date - self.first).num_days();
        let next = (i + amount).clamp(0, self.entries.len() as i64 - 1);
        self.entries[next as usize].date
    }
}

#[derive(Clone, Copy)]
struct Grid {
    bounds: Bounds<Pixels>,
    weeks: usize,
    pitch: Pixels,
    cell: Pixels,
}

impl Grid {
    fn new(bounds: Bounds<Pixels>, weeks: usize) -> Self {
        let pitch = ((bounds.size.width - px(LABEL)).max(px(0.)) / weeks as f32).min(px(18.));
        Self {
            bounds,
            weeks,
            pitch,
            cell: (pitch - px(3.)).clamp(px(0.), px(12.)),
        }
    }

    fn left(self) -> Pixels {
        self.bounds.left() + px(LABEL)
    }

    fn top(self) -> Pixels {
        self.bounds.top() + px(GRID_TOP)
    }

    fn center(self, row: usize, week: usize) -> Point<Pixels> {
        point(
            self.left() + self.pitch * (week as f32 + 0.5),
            self.top() + px(ROW * (row as f32 + 0.5)),
        )
    }

    fn cell(self, slot: usize) -> Bounds<Pixels> {
        let center = self.center(slot % WEEK, slot / WEEK);
        Bounds::new(
            point(
                (center.x - self.cell / 2.).round(),
                (center.y - self.cell / 2.).round(),
            ),
            size(self.cell, self.cell),
        )
    }

    fn hit(self, position: Point<Pixels>) -> Option<usize> {
        if self.cell < px(1.) {
            return None;
        }
        let x = position.x - self.left();
        let y = position.y - self.top();
        if x < px(0.)
            || x >= self.pitch * self.weeks as f32
            || y < px(0.)
            || y >= px(ROW * WEEK as f32)
        {
            return None;
        }
        let week = (x / self.pitch).floor() as usize;
        let row = (y / px(ROW)).floor() as usize;
        Some(week * WEEK + row)
    }
}

fn intensity(metric: Metric, day: &DailyPoint) -> usize {
    let steps = match metric {
        Metric::Duration => [15 * 60, 45 * 60, 90 * 60],
        Metric::Launches => [2, 5, 9],
    };
    let value = metric.value(day);
    if value == 0 {
        0
    } else {
        1 + steps.partition_point(|&step| step < value)
    }
}

fn palette(colors: &ThemeColors) -> [Hsla; 5] {
    let base = colors.surface_hover;
    let accent = colors.system_actions().accent;
    [
        base,
        base.blend(accent.alpha(0.21)),
        base.blend(accent.alpha(0.42)),
        base.blend(accent.alpha(0.69)),
        accent,
    ]
}

fn legend(colors: &ThemeColors) -> Div {
    let [empty, a, b, c, d] = palette(colors);
    h_stack()
        .min_w(px(0.))
        .gap(px(4.))
        .items_center()
        .text_size(px(11.))
        .text_color(colors.text_secondary)
        .child(t!("ManagePage.stats_activity_less"))
        .children(
            [empty, a, b, c, d]
                .into_iter()
                .map(|tone| div().size(px(9.)).rounded(px(2.)).bg(tone)),
        )
        .child(t!("ManagePage.stats_activity_more"))
}

pub(super) struct Source<'a> {
    pub(super) path: &'a SharedString,
    pub(super) info: &'a Arc<GameInfo>,
    pub(super) today: NaiveDate,
    pub(super) selected: NaiveDate,
    pub(super) metric: Metric,
    pub(super) locale: Locale,
}

pub(super) fn mount(
    source: Source<'_>,
    colors: &ThemeColors,
    window: &mut Window,
    cx: &mut Context<super::ManagePageView>,
) -> (Entity<CalendarView>, usize) {
    let owner = cx.entity().downgrade();
    let colors = *colors;
    window.with_global_id("statistics-activity-calendar".into(), |id, window| {
        window.with_element_state(id, |previous: Option<Entity<CalendarView>>, window| {
            let mut active = 0;
            let view = match previous {
                Some(view) => {
                    view.update(cx, |this, cx| {
                        this.owner = owner.clone();
                        let changed_instance = this.path != *source.path;
                        let changed_projection = changed_instance
                            || this.data.today != source.today
                            || this.locale != source.locale
                            || !Arc::ptr_eq(&this.info, source.info);
                        if changed_projection {
                            this.info = source.info.clone();
                            this.data =
                                Rc::new(DaysInView::new(source.info, source.today, source.locale));
                            this.hover = this.hover.filter(|date| this.data.entry(*date).is_some());
                            this.cursor =
                                this.cursor.filter(|date| this.data.entry(*date).is_some());
                        }
                        active = this.data.active;
                        if !changed_projection
                            && this.selected == source.selected
                            && this.metric == source.metric
                            && this.colors == colors
                        {
                            return;
                        }
                        if changed_instance {
                            this.path = source.path.clone();
                            this.hover = None;
                            this.cursor = None;
                        }
                        this.metric = source.metric;
                        this.selected = source.selected;
                        this.locale = source.locale;
                        this.colors = colors;
                        cx.notify();
                    });
                    view
                }
                None => cx.new(|cx| {
                    let focus = cx.focus_handle().tab_stop(true);
                    let blur = cx.on_blur(&focus, window, |this: &mut CalendarView, _, cx| {
                        if this.cursor.take().is_some() | this.hover.take().is_some() {
                            cx.notify();
                        }
                    });
                    let data = Rc::new(DaysInView::new(source.info, source.today, source.locale));
                    active = data.active;
                    CalendarView {
                        owner,
                        path: source.path.clone(),
                        info: source.info.clone(),
                        data,
                        colors,
                        metric: source.metric,
                        locale: source.locale,
                        selected: source.selected,
                        hover: None,
                        cursor: None,
                        focus,
                        _blur: blur,
                    }
                }),
            };
            ((view.clone(), active), view)
        })
    })
}

pub(super) struct CalendarView {
    owner: WeakEntity<super::ManagePageView>,
    path: SharedString,
    info: Arc<GameInfo>,
    data: Rc<DaysInView>,
    colors: ThemeColors,
    metric: Metric,
    locale: Locale,
    selected: NaiveDate,
    hover: Option<NaiveDate>,
    cursor: Option<NaiveDate>,
    focus: FocusHandle,
    _blur: Subscription,
}

impl CalendarView {
    fn inspect(&mut self, date: Option<NaiveDate>, cx: &mut Context<Self>) {
        let pointer_takes_over = date.is_some() && self.cursor.take().is_some();
        if self.hover != date || pointer_takes_over {
            self.hover = date;
            cx.notify();
        }
    }

    fn activate(&self, date: NaiveDate, cx: &mut Context<Self>) {
        let _ = self.owner.update(cx, |page, cx| {
            if page.statistics_controls.select(&self.path, Some(date)) {
                page.tab_body_view.update(cx, |_, cx| cx.notify());
            }
        });
    }

    fn navigate(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let current = self.cursor.unwrap_or(self.selected);
        let next = match key {
            "left" => self.data.shift(current, -7),
            "right" => self.data.shift(current, 7),
            "up" => self.data.shift(current, -1),
            "down" => self.data.shift(current, 1),
            "home" => self.data.first,
            "end" => self.data.today,
            "enter" | "space" => {
                self.activate(current, cx);
                return true;
            }
            "escape" if self.cursor.is_some() || self.hover.is_some() => {
                self.cursor=None;
                self.hover=None;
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

impl Render for CalendarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors;
        let locale = self.locale;
        let metric = self.metric;
        let selected = self.selected;
        let hover = self.hover;
        let cursor = self.cursor.filter(|_| self.focus.is_focused(window));
        let inspected = hover.or(cursor);
        let detail = self
            .data
            .entry(inspected.unwrap_or(selected))
            .map(|day| day_detail(*day, locale));
        // One mouse/focus region shared by the whole grid. Hover invalidates
        // only this widget, not the surrounding tab or the animated bar plot.
        let bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
        let capture = bounds.clone();
        let pointer = bounds.clone();
        let data = self.data.clone();
        let plot = div()
            .on_children_prepainted(move |children, _, _| capture.set(children.first().copied()))
            .id("manage-activity-days")
            .debug_selector(|| "statistics-activity-cells".into())
            .size_full()
            .track_focus(&self.focus)
            .cursor_pointer()
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                let date = pointer
                    .get()
                    .and_then(|bounds| Grid::new(bounds, this.data.weeks).hit(event.position))
                    .and_then(|slot| this.data.date_at(slot));
                this.inspect(date, cx);
            }))
            .on_hover(cx.listener(|this, inside: &bool, _, cx| {
                if !*inside {
                    this.inspect(None, cx);
                }
            }))
            .on_scroll_wheel(cx.listener(|this, _, _, cx| this.inspect(None, cx)))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if let Some(date) = bounds
                    .get()
                    .and_then(|bounds| Grid::new(bounds, this.data.weeks).hit(event.position()))
                    .and_then(|slot| this.data.date_at(slot))
                {
                    // Lock the actual day, not the popup. Pointer leave must
                    // dismiss the transient annotation while keeping the date.
                    this.cursor = None;
                    this.inspect(Some(date), cx);
                    this.focus.focus(window, cx);
                    this.activate(date, cx);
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
                        paint(
                            &data,
                            Grid::new(bounds, data.weeks),
                            metric,
                            selected,
                            inspected,
                            &colors,
                            locale,
                            window,
                            cx,
                        );
                    },
                )
                .size_full(),
            );
        v_stack()
            .w_full()
            .min_w(px(0.))
            .gap(px(3.))
            .child(div().w_full().h(height()).flex_none().child(plot))
            .child(
                h_stack()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(5.))
                    .min_h(px(26.))
                    .pt(px(4.))
                    .border_t_1()
                    .border_color(colors.border)
                    .child(
                        h_stack()
                            .items_center()
                            .gap(px(7.))
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(colors.text_secondary)
                            .flex_wrap()
                            .min_w(px(0.))
                            .when_some(detail, |row, detail| {
                                row.child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.text_primary)
                                        .child(detail.date),
                                )
                                .child("·")
                                .child(detail.duration)
                                .child("·")
                                .child(detail.launches)
                            }),
                    )
                    .child(legend(&colors)),
            )
    }
}

fn label_line(text: SharedString, color: Hsla, window: &Window) -> ShapedLine {
    let mut style = window.text_style();
    style.color = color;
    window
        .text_system()
        .shape_line(text.clone(), px(11.), &[style.to_run(text.len())], None)
}

#[allow(clippy::too_many_arguments)]
fn paint(
    data: &DaysInView,
    grid: Grid,
    metric: Metric,
    selected: NaiveDate,
    inspected: Option<NaiveDate>,
    colors: &ThemeColors,
    locale: Locale,
    window: &mut Window,
    cx: &mut App,
) {
    if grid.cell < px(1.) {
        return;
    }
    // Fit the trailing partial month's label inside the grid first. At narrow
    // widths nudge the preceding label instead of dropping a whole month.
    let mut right = grid.bounds.right();
    for (week, month) in data.months.iter().rev() {
        let x = grid.left() + grid.pitch * *week as f32 + (grid.pitch - grid.cell) / 2.;
        let line = label_line(month.clone(), colors.text_secondary, window);
        let x = x.min(right - line.width);
        if x < grid.left() {
            continue;
        }
        let y = grid.top() + px(ROW * WEEK as f32 + 2.);
        let _ = line.paint(point(x, y), px(14.), window, cx);
        right = x - px(3.);
    }
    for (row, name) in [
        (0, Weekday::Mon),
        (2, Weekday::Wed),
        (4, Weekday::Fri),
        (6, Weekday::Sun),
    ] {
        let line = label_line(
            weekday_label(name, locale).into(),
            colors.text_secondary,
            window,
        );
        let _ = line.paint(
            point(grid.bounds.left(), grid.center(row, 0).y - px(7.)),
            px(14.),
            window,
            cx,
        );
    }
    let colors_by_level = palette(colors);
    let selected = data.slot(selected);
    let inspected = inspected.and_then(|date| data.slot(date));
    for (index, day) in data.entries.iter().enumerate() {
        let slot = index + data.leading;
        let cell = grid.cell(slot);
        window.paint_quad(fill(cell, colors_by_level[intensity(metric, day)]).corner_radii(px(3.)));
        // Use a neutral, single-pixel outline. The locked date is stronger
        // than the transient hover, including when they share a cell.
        let ring = if selected == Some(slot) {
            Some(colors.text_muted)
        } else if inspected == Some(slot) {
            Some(colors.text_muted.alpha(0.72))
        } else {
            None
        };
        if let Some(ring) = ring {
            window.paint_quad(
                outline(cell.dilate(px(0.5)), ring, BorderStyle::default()).corner_radii(px(3.)),
            );
        }
    }
    if let Some(slot) = inspected
        && let Some(date) = data.date_at(slot)
        && let Some(day) = data.entry(date)
    {
        paint_day_detail(
            grid.bounds,
            grid.cell(slot),
            *day,
            locale,
            colors,
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::version::game_info::DailyGameInfo;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    #[::core::prelude::v1::test]
    fn calendar_uses_a_bounded_utc_year_with_gaps_and_leap_day() {
        let today = date(2024, 3, 1);
        let mut info = GameInfo::default();
        let leap = date(2024, 2, 29);
        let run = DailyGameInfo {
            play_time: 1_500,
            sessions: 0,
        };
        info.daily.insert(leap, run.clone());
        info.daily.insert(date(2023, 3, 1), run.clone());
        info.daily.insert(date(2024, 3, 2), run);
        let days = DaysInView::new(&info, today, Locale::ZhCn);
        assert_eq!(days.first, date(2023, 3, 2));
        assert_eq!(days.entries.len(), 366);
        assert_eq!(days.active, 1);
        assert_eq!(days.date_at(days.slot(leap).unwrap()), Some(leap));
        assert_eq!(days.entry(leap).unwrap().play_time, 1_500);
        assert_eq!(days.entry(today).unwrap().play_time, 0);
        assert_eq!(days.date_at(0), None);
        assert_eq!(recent_day(&info, today), leap);
        assert_eq!(week_end(leap, today), today);
        assert_eq!(week_end(date(2024, 2, 19), today), date(2024, 2, 25));
        assert_eq!(days.shift(days.first, -7), days.first);
        assert_eq!(days.shift(today, 7), today);
    }

    #[::core::prelude::v1::test]
    fn month_axis_starts_at_january_even_if_december_has_only_one_column() {
        for locale in Locale::all() {
            for today in [date(2026, 12, 22), date(2026, 12, 30), date(2026, 12, 31)] {
                let days = DaysInView::new(&GameInfo::default(), today, *locale);
                assert_eq!(days.months.len(), 12);
                let january = date(2026, 1, 1);
                assert_eq!(days.months[0].0, days.slot(january).unwrap() / WEEK);
                assert!(days.months.windows(2).all(|m| m[0].0 + 4 <= m[1].0));
            }
        }
    }

    #[::core::prelude::v1::test]
    fn cell_hits_follow_weekday_alignment_under_resize() {
        let days = DaysInView::new(&GameInfo::default(), date(2024, 3, 1), Locale::EnUs);
        for width in [460., 694., 1003., 1170.] {
            let grid = Grid::new(
                Bounds::new(point(px(17.), px(23.)), size(px(width), height())),
                days.weeks,
            );
            for day in &days.entries {
                let slot = days.slot(day.date).unwrap();
                let cell = grid.cell(slot);
                assert_eq!(grid.hit(cell.center()), Some(slot));
                assert!(
                    cell.right() <= grid.bounds.right() && cell.bottom() <= grid.bounds.bottom()
                );
                assert_eq!(
                    slot % WEEK,
                    day.date.weekday().num_days_from_monday() as usize
                );
            }
            assert_eq!(grid.hit(point(grid.left(), grid.top() - px(1.))), None);
        }
    }

    #[::core::prelude::v1::test]
    fn distinct_fixed_intensity_scales_keep_zero_separate() {
        let mut day = DailyPoint {
            date: date(2026, 12, 19),
            sessions: 0,
            play_time: 0,
        };
        assert_eq!(intensity(Metric::Duration, &day), 0);
        day.play_time = 15 * 60;
        day.sessions = 10;
        assert_eq!(intensity(Metric::Duration, &day), 1);
        assert_eq!(intensity(Metric::Launches, &day), 4);
        day.play_time += 1;
        assert_eq!(intensity(Metric::Duration, &day), 2);
        day.play_time = 90 * 60 + 1;
        assert_eq!(intensity(Metric::Duration, &day), 4);
    }

    #[gpui::test]
    fn statistics_entry_lays_out_the_grid_and_dispatches_date_selection(cx: &mut TestAppContext) {
        use super::super::super::tab_body::ManageTabBodyView;
        use super::super::super::{
            ManagePageState, ManagePageView, ManageTab, ManagedVersionEntry,
        };
        use crate::ui::state::{i18n::I18n, theme::ThemeState};
        use chrono::Utc;

        struct Probe {
            owner: Entity<ManagePageView>,
            tab: Entity<ManageTabBodyView>,
        }
        impl Render for Probe {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                v_stack()
                    .size_full()
                    .child(div().h(px(182.)).flex_none())
                    .child(
                        v_stack()
                            .flex_1()
                            .min_h(px(0.))
                            .w_full()
                            .child(self.tab.clone()),
                    )
            }
        }

        let today = Utc::now().date_naive();
        let older = today.checked_sub_days(Days::new(28)).unwrap();
        let mut info = GameInfo {
            total_sessions: 2,
            total_play_time: 7_200,
            ..GameInfo::default()
        };
        for date in [older, today] {
            info.daily.insert(
                date,
                DailyGameInfo {
                    play_time: 3_600,
                    sessions: 1,
                },
            );
        }
        let data = DaysInView::new(&info, today, Locale::EnUs);
        let path: SharedString = "statistics-fixture/alpha".into();
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(ThemeState::default());
            cx.set_global(ManagePageState {
                tab: ManageTab::Statistics,
                loaded: true,
                selected_folder: Some("alpha".into()),
                versions: Arc::from([ManagedVersionEntry {
                    folder: "alpha".into(),
                    name: "Fixture Alpha".into(),
                    version: "1.26.40.5".into(),
                    manifest_version: "1.26.40.5".into(),
                    path: path.clone(),
                    kind: "gdk".into(),
                    icon_path: None,
                    mod_loaders: Arc::from([]),
                    game_info: Arc::new(info),
                }]),
                ..ManagePageState::default()
            });
        });
        let (probe, visual) = cx.add_window_view(|_, cx| {
            let owner = cx.new(ManagePageView::new);
            let tab = owner.read(cx).tab_body_view.clone();
            Probe { owner, tab }
        });
        let owner = probe.read_with(visual, |probe, _| probe.owner.clone());
        for (width, scale, dark) in [
            (1069., 1., false),
            (764., 1.25, true),
            (460., 1., false),
            (1200., 1.5, true),
        ] {
            visual.update(|_, cx| {
                cx.update_global(|theme: &mut ThemeState, _| {
                    theme.target_dark = dark;
                    theme.from = if dark { 1. } else { 0. };
                    theme.to = theme.from;
                });
            });
            visual.simulate_scale_factor_change(scale);
            visual.simulate_resize(size(px(width), px(660.)));
            visual.run_until_parked();
            let bounds = visual
                .debug_bounds("statistics-activity-cells")
                .expect("calendar painted");
            assert!(bounds.right() <= px(width) && bounds.top() >= px(182.));
            // GPUI snaps logical bounds to device pixels at fractional DPI.
            assert!((bounds.size.height - height()).abs() <= px(1. / scale));
            let trend = visual
                .debug_bounds("statistics-trend-plot")
                .expect("trend painted");
            assert!(trend.top() > bounds.bottom(), "trend overlaps the calendar");
            if width == 1069. {
                assert!(
                    trend.bottom() <= px(660.),
                    "trend is clipped at the reference size"
                );
            }
            let grid = Grid::new(bounds, data.weeks);
            let click = grid.cell(data.slot(older).unwrap()).center();
            visual.simulate_mouse_move(click, None, Modifiers::default());
            visual.simulate_click(click, Modifiers::default());
            assert_eq!(
                owner.read_with(visual, |page, _| page.statistics_controls.day_for(&path)),
                Some(older)
            );
            visual.simulate_keystrokes("right enter");
            assert_eq!(
                owner.read_with(visual, |page, _| page.statistics_controls.day_for(&path)),
                older.checked_add_days(Days::new(7)),
            );
            assert!(owner.read_with(visual, |page, _| {
                page.statistics_controls
                    .day_for(&SharedString::from("statistics-fixture/beta"))
                    .is_none()
            }));
            if width == 1069. {
                // The active plot range is changed by the calendar, but selecting
                // an existing bar locks its date without jumping to another week.
                let today_cell = grid.cell(data.slot(today).unwrap()).center();
                visual.simulate_click(today_cell, Modifiers::default());
                visual.run_until_parked();
                let plot = visual
                    .debug_bounds("statistics-daily-cells")
                    .expect("interactive plot painted");
                let index = 2usize;
                let date = today.checked_sub_days(Days::new(6 - index as u64)).unwrap();
                let x = plot.left() + (plot.size.width - px(68.)) / 7. * (index as f32 + 0.5);
                let click = point(x, plot.top() + px(8.));
                visual.simulate_mouse_move(click, None, Modifiers::default());
                assert_eq!(
                    owner.read_with(visual, |page, _| page.statistics_controls.day_for(&path)),
                    Some(today)
                );
                visual.simulate_click(click, Modifiers::default());
                assert_eq!(
                    owner.read_with(visual, |page, _| page.statistics_controls.day_for(&path)),
                    Some(date)
                );
                assert_eq!(
                    owner.read_with(visual, |page, _| page
                        .statistics_controls
                        .plot_end_for(&path)),
                    Some(today)
                );
                visual.simulate_mouse_move(
                    point(plot.right() + px(2.), plot.top()),
                    None,
                    Modifiers::default(),
                );
                assert_eq!(
                    owner.read_with(visual, |page, _| page.statistics_controls.day_for(&path)),
                    Some(date)
                );
            }
        }
    }
}
