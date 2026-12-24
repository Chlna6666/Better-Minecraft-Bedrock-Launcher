use super::*;
use crate::core::version::game_info::GameInfo;
use crate::ui::components::skeleton::{static_block, text_lines};
use chrono::{Datelike, Days, NaiveDate, Utc};

mod calendar;
mod chart;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum StatisticsRange {
    #[default]
    Week,
    Fortnight,
}

impl StatisticsRange {
    fn days(self) -> u64 {
        match self {
            Self::Week => 7,
            Self::Fortnight => 14,
        }
    }
}

#[derive(Default)]
pub(super) struct StatisticsControls {
    range: StatisticsRange,
    metric: chart::Metric,
    selected: Option<StatisticsSelection>,
}

struct StatisticsSelection {
    path: SharedString,
    day: NaiveDate,
    // Selecting an already visible bar must not jump to another week.
    // Calendar selection deliberately computes its own week boundary.
    plot_end: Option<NaiveDate>,
}

impl StatisticsControls {
    fn selection_for(&self, path: &SharedString) -> Option<&StatisticsSelection> {
        self.selected
            .as_ref()
            .filter(|selection| &selection.path == path)
    }

    fn day_for(&self, path: &SharedString) -> Option<NaiveDate> {
        self.selection_for(path).map(|selection| selection.day)
    }

    fn plot_end_for(&self, path: &SharedString) -> Option<NaiveDate> {
        self.selection_for(path)
            .and_then(|selection| selection.plot_end)
    }

    fn select(&mut self, path: &SharedString, day: Option<NaiveDate>) -> bool {
        self.select_with_end(path, day, None)
    }

    fn select_from_plot(&mut self, path: &SharedString, day: NaiveDate, end: NaiveDate) -> bool {
        self.select_with_end(path, Some(day), Some(end))
    }

    fn select_with_end(
        &mut self,
        path: &SharedString,
        day: Option<NaiveDate>,
        end: Option<NaiveDate>,
    ) -> bool {
        if self.day_for(path) == day && self.plot_end_for(path) == end {
            return false;
        }
        self.selected = day.map(|day| StatisticsSelection {
            path: path.clone(),
            day,
            plot_end: end,
        });
        true
    }
}

fn has_play_history(info: &GameInfo) -> bool {
    info.total_sessions > 0
        || info.total_play_time > 0
        || info.last_play_time.is_some()
        || info.first_play_time.is_some()
        || info
            .daily
            .values()
            .any(|day| day.sessions > 0 || day.play_time > 0)
}

#[derive(Debug, Eq, PartialEq)]
enum History {
    Loading,
    Failed,
    NoInstance,
    Empty,
    Ready,
}

fn history(info: Option<&GameInfo>, loading: bool, failed: bool) -> History {
    // A background catalog scan must not replace a usable snapshot with zeroes,
    // another spinner, or an empty state. A missing file is a first launch;
    // a malformed or unreadable one is not.
    match info {
        Some(info) if !info.load_failed && has_play_history(info) => History::Ready,
        _ if loading => History::Loading,
        _ if failed || info.is_some_and(|info| info.load_failed) => History::Failed,
        None => History::NoInstance,
        Some(_) => History::Empty,
    }
}

pub(super) fn render_statistics_tab(
    colors: &ThemeColors,
    state: &ManagePageState,
    scroll_handle: &ScrollHandle,
    controls: &StatisticsControls,
    window: &mut Window,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let version = state.selected();
    let viewport = window.viewport_size();
    let plot_height = chart::plot_height(viewport);
    let phase = history(
        version.map(|v| &*v.game_info),
        state.loading,
        state.error.is_some(),
    );
    match phase {
        History::Failed => {
            return gpui::center()
                .size_full()
                .child(
                    v_stack()
                        .items_center()
                        .gap(px(12.))
                        .child(common::card_title(
                            colors,
                            t!("ManagePage.stats_load_failed"),
                        ))
                        .child(
                            common::secondary_button(
                                colors,
                                "statistics-retry",
                                t!("common.retry"),
                            )
                            .on_click(|_, _, cx| ensure_loaded(VersionRefresh::Force, cx)),
                        ),
                )
                .into_any_element();
        }
        History::NoInstance | History::Empty => {
            let (title, description) = if phase == History::NoInstance {
                (
                    t!("ManagePage.select_version"),
                    t!("ManagePage.select_version_hint"),
                )
            } else {
                (
                    t!("AssetManager.empty_statistics"),
                    t!("AssetManager.empty_statistics_hint"),
                )
            };
            return empty_state(colors, "images/manage/empty.svg", title, description)
                .text_center()
                .into_any_element();
        }
        History::Loading | History::Ready => {}
    }

    let ready = version.filter(|_| phase == History::Ready);
    let info = ready.map(|version| &*version.game_info);
    let locale = cx.global::<I18n>().locale();
    let today = Utc::now().date_naive();
    let range = controls.range;
    let metric = controls.metric;
    let date = ready
        .and_then(|version| controls.day_for(&version.path))
        .filter(|date| (calendar::first_day(today)..=today).contains(date));
    let selected = date.or_else(|| info.map(|info| calendar::recent_day(info, today)));
    let end = date.map_or(today, |date| {
        ready
            .and_then(|version| controls.plot_end_for(&version.path))
            .filter(|end| {
                *end >= date && *end <= today && (*end - date).num_days() < range.days() as i64
            })
            .unwrap_or_else(|| calendar::week_end(date, today))
    });
    let days = info
        .map(|info| recent_days(info, end, range))
        .unwrap_or_default();

    let summary = StatisticsSummary {
        metrics: [
            summary_metric(
                colors,
                t!("ManagePage.stats_total_play_time"),
                info.map(|info| format_duration(info.total_play_time)),
                112.,
            ),
            summary_metric(
                colors,
                t!("ManagePage.stats_launch_count"),
                info.map(|info| t!("ManagePage.stats_count", count = info.total_sessions)),
                82.,
            ),
            summary_metric(
                colors,
                t!("ManagePage.stats_last_launch"),
                info.map(|info| {
                    info.last_play_time.map_or_else(
                        || "—".into(),
                        |time| time.format("%Y-%m-%d %H:%M").to_string().into(),
                    )
                }),
                174.,
            ),
        ],
    };

    let activity = match (ready, selected) {
        (Some(version), Some(selected)) => {
            let (grid, active_days) = calendar::mount(
                calendar::Source {
                    path: &version.path,
                    info: &version.game_info,
                    today,
                    selected,
                    metric,
                    locale,
                },
                colors,
                window,
                cx,
            );
            activity_panel(
                colors,
                t!(
                    "ManagePage.stats_activity_window",
                    start = calendar::first_day(today),
                    end = today,
                    days = active_days
                ),
                metric_selector(colors, metric, cx),
                grid,
            )
        }
        _ => activity_panel(
            colors,
            div().h(px(17.)).items_center().flex().child(static_block(
                px(133.),
                px(10.),
                px(3.),
                colors.text_secondary,
                0.10,
            )),
            metric_selector(colors, metric, cx),
            div()
                .h(calendar::height() + px(30.))
                .w_full()
                .pt(px(12.))
                .pb(px(12.))
                .child(div().size_full().rounded(px(6.)).bg(colors.surface)),
        ),
    };

    let weak = cx.entity().downgrade();
    let recent = ready.filter(|_| end != today).map(|version| {
        let path = version.path.clone();
        common::ghost_button(
            colors,
            "statistics-latest",
            t!("ManagePage.stats_activity_latest"),
        )
        .on_click(move |_, _, cx| {
            let _ = weak.update(cx, |page, cx| {
                if page.statistics_controls.select(&path, None) {
                    page.tab_body_view.update(cx, |_, cx| cx.notify());
                }
            });
        })
    });
    let plot = metric.prepare(&days, range, locale);
    let empty_range = ready.is_some() && plot.is_none();
    let trend_caption = match (days.first(), plot.as_ref()) {
        (Some(first), total) => h_stack()
            .min_w(px(0.))
            .flex_wrap()
            .gap(px(8.))
            .items_center()
            .child(div().child(format!("{} – {} UTC", first.date, end)))
            .when_some(total, |row, plot| {
                row.child(div().child("·")).child(
                    div()
                        .text_color(colors.text_primary)
                        .child(t!("ManagePage.stats_range_total", value = &plot.total)),
                )
            })
            .into_any_element(),
        _ => h_stack()
            .h(px(18.))
            .items_center()
            .child(static_block(
                px(144.),
                px(10.),
                px(3.),
                colors.text_secondary,
                0.10,
            ))
            .into_any_element(),
    };
    let trend = h_stack()
        .w_full()
        .min_w(px(0.))
        .min_h(px(36.))
        .flex_wrap()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            v_stack()
                .min_w(px(0.))
                .child(section_title(colors, metric.title()))
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(colors.text_secondary)
                        .child(trend_caption),
                ),
        )
        .child(
            h_stack()
                .items_center()
                .gap(px(6.))
                .children(recent)
                .child(range_selector(colors, range, cx)),
        );
    let chart_view = match (ready, plot, selected) {
        (Some(version), Some(plot), Some(selected)) => plot
            .mount(&version.path, colors, state, selected, window, cx)
            .into_any_element(),
        (Some(_), _, _) => gpui::center()
            .size_full()
            .text_size(px(13.))
            .text_color(colors.text_secondary)
            .child(t!("ManagePage.stats_empty_range"))
            .into_any_element(),
        _ => div()
            .size_full()
            .py(px(11.))
            .child(div().size_full().rounded(px(8.)).bg(colors.surface))
            .into_any_element(),
    };
    let stack = v_stack()
        .w_full()
        .min_w(px(0.))
        .flex_none()
        .gap(px(10.))
        .pb(px(6.))
        .child(summary)
        .child(activity)
        .child(
            v_stack().w_full().child(trend).child(
                div()
                    .debug_selector(|| "statistics-trend-plot".into())
                    .w_full()
                    .h(if empty_range { px(74.) } else { plot_height })
                    .flex_none()
                    .child(chart_view),
            ),
        );
    div()
        .id("manage-statistics-scroll")
        .size_full()
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_y_scrollbar()
        .track_scroll(scroll_handle)
        .scrollbar_width(px(0.))
        .child(stack)
        .into_any_element()
}

fn section_title(colors: &ThemeColors, title: SharedString) -> Div {
    div()
        .text_size(px(16.))
        .line_height(px(22.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_primary)
        .child(title)
}

fn activity_panel(
    colors: &ThemeColors,
    caption: impl IntoElement,
    control: impl IntoElement,
    body: impl IntoElement,
) -> Div {
    v_stack()
        .w_full()
        .min_w(px(0.))
        .flex_none()
        .px(px(14.))
        .pt(px(10.))
        .pb(px(8.))
        .gap(px(5.))
        .rounded(px(11.))
        .border_1()
        .border_color(colors.border)
        .bg(colors.paper)
        .child(
            h_stack()
                .w_full()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    v_stack()
                        .child(section_title(
                            colors,
                            t!("ManagePage.stats_activity_calendar"),
                        ))
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .text_color(colors.text_secondary)
                                .child(caption),
                        ),
                )
                .child(control),
        )
        .child(body)
}

fn metric_selector(
    colors: &ThemeColors,
    metric: chart::Metric,
    cx: &Context<ManagePageView>,
) -> Tabs {
    let item = |id, label: SharedString, target| {
        let view = cx.entity().downgrade();
        TabItem::new(id, label, metric == target, move |_, cx| {
            let _ = view.update(cx, |page, cx| {
                if page.statistics_controls.metric != target {
                    page.statistics_controls.metric = target;
                    page.tab_body_view.update(cx, |_, cx| cx.notify());
                }
            });
        })
    };
    Tabs::new(
        "manage-statistics-metric",
        &library_segmented_colors(colors),
        vec![
            item(
                "manage-statistics-duration",
                t!("ManagePage.stats_activity_duration"),
                chart::Metric::Duration,
            ),
            item(
                "manage-statistics-launches",
                t!("ManagePage.stats_activity_launches"),
                chart::Metric::Launches,
            ),
        ],
    )
    .height(px(32.))
    .reference_segment()
    .embedded()
}

fn range_selector(
    colors: &ThemeColors,
    range: StatisticsRange,
    cx: &Context<ManagePageView>,
) -> Tabs {
    let item = |id, label: SharedString, target| {
        let view = cx.entity().downgrade();
        TabItem::new(id, label, range == target, move |_, cx| {
            let _ = view.update(cx, |page, cx| {
                if page.statistics_controls.range != target {
                    page.statistics_controls.range = target;
                    page.tab_body_view.update(cx, |_, cx| cx.notify());
                }
            });
        })
    };
    Tabs::new(
        "manage-statistics-range",
        &library_segmented_colors(colors),
        vec![
            item(
                "manage-statistics-week",
                t!("ManagePage.stats_last_7_days"),
                StatisticsRange::Week,
            ),
            item(
                "manage-statistics-fortnight",
                t!("ManagePage.stats_last_14_days"),
                StatisticsRange::Fortnight,
            ),
        ],
    )
    .height(px(32.))
    .reference_segment()
    .embedded()
}

fn summary_metric(
    colors: &ThemeColors,
    label: SharedString,
    value: Option<SharedString>,
    width: f32,
) -> AnyElement {
    let body = match value {
        Some(value) => div()
            .text_size(px(22.))
            .line_height(px(28.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(colors.text_primary)
            .truncate()
            .child(value),
        None => div().h(px(28.)).flex().items_center().child(text_lines(
            colors,
            &[(width, 17.)],
            px(0.),
        )),
    };
    v_stack()
        .min_w(px(0.))
        .gap(px(2.))
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(18.))
                .text_color(colors.text_secondary)
                .child(label),
        )
        .child(body)
        .into_any_element()
}

#[derive(IntoElement)]
struct StatisticsSummary {
    metrics: [AnyElement; 3],
}

fn summary_columns(content: Pixels) -> u16 {
    // Leave room for a full date and time. Never orphan the last metric in a 2+1 grid.
    if content >= px(3. * 196. + 2. * 12.) {
        3
    } else {
        1
    }
}

impl RenderOnce for StatisticsSummary {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let viewport = window.viewport_size().width;
        let content = viewport.min(crate::ui::components::page_shell::PAGE_MAX_WIDTH)
            - (crate::ui::components::page_shell::PAGE_INSET_X
                + crate::ui::components::tabs::section_content_inset(viewport))
                * 2.;
        let horizontal = summary_columns(content) == 3;
        div()
            .flex()
            .when(horizontal, |summary| summary.flex_row())
            .when(!horizontal, |summary| summary.flex_col())
            .w_full()
            .flex_none()
            .gap(px(12.))
            .py(px(4.))
            .children(self.metrics.into_iter().map(|metric| {
                div()
                    .min_w(px(0.))
                    .when(horizontal, |cell| cell.flex_1())
                    .child(metric)
            }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DailyPoint {
    date: chrono::NaiveDate,
    sessions: u64,
    play_time: u64,
}

fn recent_days(
    info: &crate::core::version::game_info::GameInfo,
    today: NaiveDate,
    range: StatisticsRange,
) -> Vec<DailyPoint> {
    (0..range.days())
        .rev()
        .filter_map(|offset| today.checked_sub_days(Days::new(offset)))
        .map(|date| point_for(info, date))
        .collect()
}

fn point_for(info: &GameInfo, date: NaiveDate) -> DailyPoint {
    let (sessions, play_time) = info
        .daily
        .get(&date)
        .map_or((0, 0), |day| (day.sessions, day.play_time));
    DailyPoint {
        date,
        sessions,
        play_time,
    }
}

fn day_label(date: NaiveDate, range: StatisticsRange, locale: crate::i18n::Locale) -> String {
    if range == StatisticsRange::Fortnight {
        return date.format("%m/%d").to_string();
    }
    weekday_label(date.weekday(), locale).into()
}

fn weekday_label(weekday: chrono::Weekday, locale: crate::i18n::Locale) -> &'static str {
    use crate::i18n::Locale;
    let day = weekday.num_days_from_monday() as usize;
    match locale {
        Locale::ZhCn => ["周一", "周二", "周三", "周四", "周五", "周六", "周日"][day],
        Locale::ZhTw => ["週一", "週二", "週三", "週四", "週五", "週六", "週日"][day],
        Locale::EnUs => ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][day],
        Locale::JaJp => ["月", "火", "水", "木", "金", "土", "日"][day],
        Locale::KoKr => ["월", "화", "수", "목", "금", "토", "일"][day],
    }
}

fn format_duration(seconds: u64) -> SharedString {
    if seconds >= 3_600 {
        t!(
            "ManagePage.stats_hours",
            hours = format!("{:.1}", seconds as f64 / 3_600.0)
        )
    } else if (1..60).contains(&seconds) {
        t!("ManagePage.stats_seconds", seconds = seconds)
    } else {
        t!("ManagePage.stats_minutes", minutes = seconds / 60)
    }
}

/// The same authoritative daily sample is used by the persistent readout and
/// by the two chart annotations. Only the inspected day is formatted/shaped.
struct DayDetail {
    date: SharedString,
    duration: SharedString,
    launches: SharedString,
}

fn day_detail(day: DailyPoint, locale: crate::i18n::Locale) -> DayDetail {
    DayDetail {
        date: format!("{} {}", day.date, weekday_label(day.date.weekday(), locale)).into(),
        duration: format!(
            "{}  {}",
            t!("ManagePage.stats_activity_duration"),
            format_duration(day.play_time)
        )
        .into(),
        launches: t!(
            "ManagePage.stats_activity_launch_value",
            count = day.sessions
        ),
    }
}

fn detail_card_bounds(
    area: Bounds<Pixels>,
    anchor: Bounds<Pixels>,
    desired: Size<Pixels>,
) -> Option<Bounds<Pixels>> {
    let inset = px(2.);
    let gap = px(6.);
    let width = desired.width.min(area.size.width - inset * 2.);
    let height = desired.height;
    if width < px(60.) || height > area.size.height - inset * 2. {
        return None;
    }
    let left = area.left() + inset;
    let right = area.right() - inset - width;
    let top = area.top() + inset;
    let bottom = area.bottom() - inset - height;
    let centered_x = (anchor.center().x - width / 2.).clamp(left, right);
    let centered_y = (anchor.center().y - height / 2.).clamp(top, bottom);
    let position = if anchor.top() - gap - height >= top {
        point(centered_x, anchor.top() - gap - height)
    } else if anchor.bottom() + gap <= bottom {
        point(centered_x, anchor.bottom() + gap)
    } else if anchor.right() + gap <= right {
        point(anchor.right() + gap, centered_y)
    } else if anchor.left() - gap - width >= left {
        point(anchor.left() - gap - width, centered_y)
    } else {
        // Extremely narrow layout: preserve the largest visual gap and clip
        // only if the viewport cannot fit the entire translated label.
        point(
            centered_x,
            if anchor.top() - top > area.bottom() - anchor.bottom() {
                top
            } else {
                bottom
            },
        )
    };
    Some(Bounds::new(position, size(width, height)))
}

fn paint_day_detail(
    area: Bounds<Pixels>,
    anchor: Bounds<Pixels>,
    day: DailyPoint,
    locale: crate::i18n::Locale,
    colors: &ThemeColors,
    window: &mut Window,
    cx: &mut App,
) {
    let area = area.intersect(&window.content_mask().bounds);
    let detail = day_detail(day, locale);
    let lines = [
        chart::line(
            window,
            &detail.date,
            colors.text_primary,
            12.,
            FontWeight::MEDIUM,
        ),
        chart::line(
            window,
            &detail.duration,
            colors.text_secondary,
            12.,
            FontWeight::NORMAL,
        ),
        chart::line(
            window,
            &detail.launches,
            colors.text_secondary,
            12.,
            FontWeight::NORMAL,
        ),
    ];
    let pad = px(9.);
    let row = px(16.);
    let width = lines
        .iter()
        .map(|line| line.width)
        .fold(px(0.), |a, b| a.max(b))
        .ceil()
        + pad * 2.;
    let Some(card) = detail_card_bounds(area, anchor, size(width, px(60.))) else {
        return;
    };
    window.paint_shadows(
        card,
        px(7.).into(),
        &[BoxShadow {
            color: rgba(0x0b17351a).into(),
            offset: point(px(0.), px(3.)),
            blur_radius: px(10.),
            spread_radius: px(0.),
        }],
    );
    window.paint_quad(
        fill(card, colors.paper)
            .corner_radii(px(7.))
            .border_widths(px(1.))
            .border_color(colors.text_muted.alpha(0.32)),
    );
    window.with_content_mask(Some(ContentMask::new(card)), |window| {
        for (index, line) in lines.into_iter().enumerate() {
            let _ = line.paint(
                point(card.left() + pad, card.top() + px(6.) + row * index as f32),
                row,
                window,
                cx,
            );
        }
    });
}

/// Real native ManageTabBodyView/input path, with deterministic, in-memory
/// GameInfo only. This does not use the launcher startup or account services.
#[cfg(all(windows, debug_assertions))]
pub(crate) fn native_statistics_fixture() -> anyhow::Result<()> {
    use crate::core::version::game_info::DailyGameInfo;
    use std::sync::atomic::{AtomicBool, Ordering};
    let sandbox = std::path::PathBuf::from(
        std::env::var_os("BMCBL_STATS_TEST_PROFILE")
            .ok_or_else(|| anyhow::anyhow!("isolated test profile required"))?,
    );
    anyhow::ensure!(
        sandbox.join("stats-probe-only.marker").is_file()
            && std::env::var_os("APPDATA").as_deref() == Some(sandbox.as_os_str()),
        "refuse non-isolated profile"
    );
    crate::tasks::runtime::initialize_app_runtime()?;
    struct Probe {
        _owner: Entity<ManagePageView>,
        tab: Entity<ManageTabBodyView>,
    }
    impl Render for Probe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let colors = cx.global::<ThemeState>().colors(window.animation_time());
            v_stack()
                .size_full()
                .bg(colors.bg)
                .text_color(colors.text_primary)
                // Match the production page's chrome height and outer gutters
                // without mounting unrelated account or navigation services.
                .child(
                    div()
                        .h(px(182.))
                        .flex_none()
                        .px(px(32.))
                        .pt(px(22.))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(17.))
                                .child("BMCBL · 统计交互测试（合成数据）"),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(colors.text_secondary)
                                .child("F9 切换明暗主题 · 原生统计组件"),
                        ),
                )
                .child(
                    v_stack()
                        .flex_1()
                        .min_h(px(0.))
                        .w_full()
                        .px(crate::ui::components::page_shell::PAGE_INSET_X)
                        .pb(px(16.))
                        .child(self.tab.clone()),
                )
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "f9" {
                        cx.update_global(|theme: &mut ThemeState, _| {
                            theme.target_dark = !theme.target_dark;
                            theme.from = if theme.target_dark { 1. } else { 0. };
                            theme.to = theme.from;
                            theme.started_at = None;
                        });
                        this.tab.update(cx, |_, cx| cx.notify());
                        cx.notify();
                        cx.stop_propagation();
                    } else if event.keystroke.key == "tab" {
                        let mut plain = event.keystroke.modifiers;
                        plain.shift = false;
                        if !plain.modified() {
                            if event.keystroke.modifiers.shift {
                                window.focus_prev(cx)
                            } else {
                                window.focus_next(cx)
                            }
                            cx.stop_propagation();
                        }
                    }
                }))
        }
    }
    let today = Utc::now().date_naive();
    let mut info = GameInfo::default();
    for offset in 0..120u64 {
        if offset > 6 && offset % 3 == 0 {
            let date = today - Days::new(offset);
            info.daily.insert(
                date,
                DailyGameInfo {
                    play_time: 180 + offset * 37,
                    sessions: offset % 13 + 1,
                },
            );
        }
    }
    for (offset, time, count) in [
        (0, 0, 0),
        (1, 5400, 12),
        (2, 240, 3),
        (3, 0, 0),
        (4, 3660, 11),
        (5, 0, 0),
        (6, 1800, 10),
    ] {
        info.daily.insert(
            today - Days::new(offset),
            DailyGameInfo {
                play_time: time,
                sessions: count,
            },
        );
    }
    info.total_sessions = info.daily.values().map(|day| day.sessions).sum();
    info.total_play_time = info.daily.values().map(|day| day.play_time).sum();
    info.last_play_time = Some(
        (today - Days::new(1))
            .and_hms_opt(9, 57, 0)
            .unwrap()
            .and_utc(),
    );
    let opened = Arc::new(AtomicBool::new(false));
    let result = opened.clone();
    gpui_platform::application_with_renderer_options(RendererOptions {
        backend: RendererBackend::NovaDx11,
        fallback: RendererFallback::Disabled,
        power_preference: GpuPowerPreference::HighPerformance,
        ..RendererOptions::default()
    })
    .with_assets(crate::assets::asset_source::AppAssets)
    .with_platform_default_font(gpui::DefaultFontConfig::system_family("Microsoft YaHei UI"))
    .run(move |cx| {
        crate::utils::ui_thread::mark_event_loop_thread();
        let mut i18n = I18n::new();
        i18n.set_locale(crate::i18n::Locale::ZhCn);
        assert!(i18n.clone().register_global().is_ok());
        cx.set_global(i18n);
        cx.set_global(ThemeState::default());
        crate::ui::components::input::init(cx);
        cx.default_global::<crate::ui::state::bedrock_auth::BedrockAuthState>();
        cx.default_global::<crate::ui::state::import::AssetChangeState>();
        cx.set_global(ManagePageState {
            tab: ManageTab::Statistics,
            loaded: true,
            selected_folder: Some("fixture".into()),
            versions: Arc::from([ManagedVersionEntry {
                folder: "fixture".into(),
                name: "统计测试".into(),
                version: "1.26.40.5".into(),
                manifest_version: "1.26.40.5".into(),
                path: sandbox
                    .join("fixture")
                    .to_string_lossy()
                    .into_owned()
                    .into(),
                kind: "gdk".into(),
                icon_path: None,
                mod_loaders: Arc::from([]),
                game_info: Arc::new(info),
            }]),
            ..ManagePageState::default()
        });
        let title = SharedString::from("BMCBL - statistics native smoke");
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(size(px(1069.), px(660.)), cx)),
            window_min_size: Some(size(px(460.), px(500.))),
            titlebar: Some(TitlebarOptions {
                title: Some(title.clone()),
                appears_transparent: false,
                ..Default::default()
            }),
            window_background: WindowBackgroundAppearance::Opaque,
            ..Default::default()
        };
        match cx.open_window(options, move |window, cx| {
            window.set_title(&title);
            window.on_window_should_close(cx, |_, cx| {
                cx.quit();
                true
            });
            window.activate_window();
            let owner = cx.new(ManagePageView::new);
            let tab = owner.read(cx).tab_body_view.clone();
            cx.new(|_| Probe { _owner: owner, tab })
        }) {
            Ok(_) => result.store(true, Ordering::Release),
            Err(error) => {
                eprintln!("statistics native fixture: {error:#}");
                cx.quit();
            }
        }
        cx.activate(true);
    });
    anyhow::ensure!(
        opened.load(Ordering::Acquire),
        "statistics fixture did not open"
    );
    Ok(())
}

#[cfg(test)]
mod statistics_tests {
    use super::{StatisticsRange, day_label, has_play_history, recent_days, summary_columns};
    use crate::core::version::game_info::{DailyGameInfo, GameInfo};
    use chrono::{Days, NaiveDate};

    #[::core::prelude::v1::test]
    fn plot_selection_pins_the_current_range_without_changing_calendar_semantics() {
        let path = gpui::SharedString::from("fixture/a");
        let other = gpui::SharedString::from("fixture/b");
        let end = NaiveDate::from_ymd_opt(2026, 12, 24).unwrap();
        let date = end.checked_sub_days(Days::new(10)).unwrap();
        let mut controls = super::StatisticsControls::default();
        assert!(controls.select_from_plot(&path, date, end));
        assert_eq!(controls.day_for(&path), Some(date));
        assert_eq!(controls.plot_end_for(&path), Some(end));
        assert_eq!(controls.day_for(&other), None);
        assert!(!controls.select_from_plot(&path, date, end));
        assert!(controls.select(&path, Some(date)));
        assert_eq!(controls.day_for(&path), Some(date));
        assert_eq!(controls.plot_end_for(&path), None);
        assert!(controls.select(&path, None));
        assert_eq!(controls.day_for(&path), None);
    }

    #[::core::prelude::v1::test]
    fn statistics_summary_keeps_the_timestamp_on_the_same_row_at_desktop_widths() {
        assert_eq!(summary_columns(gpui::px(611.)), 1);
        assert_eq!(summary_columns(gpui::px(612.)), 3);
        assert_eq!(summary_columns(gpui::px(724.)), 3);
    }

    #[::core::prelude::v1::test]
    fn activity_captions_expand_dates_and_counts_in_every_shipped_locale() {
        use crate::i18n::{I18nKey, Locale};
        use crate::ui::state::i18n::I18n;
        let mut i18n = I18n::new();
        for locale in Locale::all() {
            i18n.set_locale(*locale);
            let header = i18n.t_key_args(
                I18nKey::new("ManagePage.stats_activity_window"),
                crate::i18n_args![("start", "2025-12-23"), ("end", "2026-12-22"), ("days", 37)],
            );
            let detail = i18n.t_key_args(
                I18nKey::new("ManagePage.stats_activity_launch_value"),
                crate::i18n_args![("count", 18)],
            );
            assert!(
                header.contains("2025-12-23")
                    && header.contains("2026-12-22")
                    && header.contains("37")
            );
            assert!(detail.contains("18"));
            assert!(!header.contains('{') && !detail.contains('{'));
        }
    }

    #[::core::prelude::v1::test]
    fn zero_days_are_not_history_but_a_launch_before_the_first_checkpoint_is() {
        let mut info = GameInfo::default();
        let today = NaiveDate::from_ymd_opt(2026, 10, 2).unwrap();
        assert!(!has_play_history(&info));
        info.daily.insert(today, DailyGameInfo::default());
        assert!(!has_play_history(&info));
        info.total_sessions = 1;
        assert!(has_play_history(&info));
    }

    #[::core::prelude::v1::test]
    fn historical_records_keep_the_range_switch_available_when_the_week_is_empty() {
        let today = NaiveDate::from_ymd_opt(2026, 10, 2).unwrap();
        let mut info = GameInfo::default();
        info.daily.insert(
            today.checked_sub_days(Days::new(7)).unwrap(),
            DailyGameInfo {
                play_time: 240,
                sessions: 1,
            },
        );
        assert!(has_play_history(&info));
        assert!(
            recent_days(&info, today, StatisticsRange::Week)
                .iter()
                .all(|d| d.sessions == 0 && d.play_time == 0)
        );
        assert!(
            recent_days(&info, today, StatisticsRange::Fortnight)
                .iter()
                .any(|d| d.sessions > 0 && d.play_time > 0)
        );
    }

    #[::core::prelude::v1::test]
    fn weekday_labels_use_the_real_point_date_and_fortnight_keeps_dates() {
        use crate::i18n::Locale;
        let friday = NaiveDate::from_ymd_opt(2026, 10, 2).unwrap();
        assert_eq!(
            day_label(friday, StatisticsRange::Week, Locale::ZhCn),
            "周五"
        );
        assert_eq!(
            day_label(friday, StatisticsRange::Week, Locale::EnUs),
            "Fri"
        );
        assert_eq!(
            day_label(friday, StatisticsRange::Fortnight, Locale::ZhCn),
            "10/02"
        );
    }

    #[::core::prelude::v1::test]
    fn both_ranges_end_today_apply_the_same_data_and_keep_missing_days_at_zero() {
        let today = NaiveDate::from_ymd_opt(2026, 10, 2).unwrap();
        let previous_week = today.checked_sub_days(Days::new(7)).unwrap();
        let oldest_fortnight = today.checked_sub_days(Days::new(13)).unwrap();
        let mut info = GameInfo::default();
        info.daily.insert(
            previous_week,
            DailyGameInfo {
                play_time: 90,
                sessions: 1,
            },
        );
        info.daily.insert(
            today,
            DailyGameInfo {
                play_time: 180,
                sessions: 2,
            },
        );
        let week = recent_days(&info, today, StatisticsRange::Week);
        let fortnight = recent_days(&info, today, StatisticsRange::Fortnight);
        assert_eq!(week.len(), 7);
        assert_eq!(fortnight.len(), 14);
        assert_eq!(fortnight[0].date, oldest_fortnight);
        assert!(week.iter().all(|day| day.date > previous_week));
        assert_eq!(week.last().unwrap().date, today);
        assert_eq!(week.iter().map(|day| day.sessions).sum::<u64>(), 2);
        assert_eq!(fortnight.iter().map(|day| day.sessions).sum::<u64>(), 3);
        assert_eq!(fortnight.iter().map(|day| day.play_time).sum::<u64>(), 270);
        assert_eq!((fortnight[0].sessions, fortnight[0].play_time), (0, 0));
    }

    #[::core::prelude::v1::test]
    fn loading_never_blanks_live_stats_or_conflates_invalid_with_missing() {
        use super::{History, history};
        let empty = GameInfo::default();
        let failed = GameInfo {
            load_failed: true,
            ..GameInfo::default()
        };
        let cached = GameInfo {
            total_sessions: 1,
            ..GameInfo::default()
        };
        assert_eq!(history(None, true, false), History::Loading);
        assert_eq!(history(Some(&cached), true, false), History::Ready);
        assert_eq!(history(Some(&cached), false, true), History::Ready);
        assert_eq!(history(Some(&failed), false, false), History::Failed);
        assert_eq!(history(Some(&failed), true, false), History::Loading);
        assert_eq!(history(Some(&empty), false, false), History::Empty);
        assert_eq!(history(None, false, true), History::Failed);
        assert_eq!(history(None, false, false), History::NoInstance);
    }
}
