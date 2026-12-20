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
    selected: Option<(SharedString, NaiveDate)>,
}

impl StatisticsControls {
    fn day_for(&self, path: &SharedString) -> Option<NaiveDate> {
        self.selected
            .as_ref()
            .filter(|(instance, _)| instance == path)
            .map(|(_, date)| *date)
    }

    fn select(&mut self, path: &SharedString, day: Option<NaiveDate>) -> bool {
        if self.day_for(path) == day {
            return false;
        }
        self.selected = day.map(|date| (path.clone(), date));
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
    let end = date.map_or(today, |date| calendar::week_end(date, today));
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
                div()
                    .h(px(17.))
                    .child(t!("ManagePage.stats_activity_window", days = active_days)),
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
    let trend_caption = match (days.first(), plot.as_ref()) {
        (Some(first), total) => h_stack()
            .min_w(px(0.))
            .flex_wrap()
            .gap(px(8.))
            .items_center()
            .child(div().child(format!(
                "{} – {} UTC",
                first.date.format("%m/%d"),
                end.format("%m/%d")
            )))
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
                    .h(plot_height)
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

#[derive(Clone, Copy)]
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

#[cfg(test)]
mod statistics_tests {
    use super::{StatisticsRange, day_label, has_play_history, recent_days, summary_columns};
    use crate::core::version::game_info::{DailyGameInfo, GameInfo};
    use chrono::{Days, NaiveDate};

    #[::core::prelude::v1::test]
    fn statistics_summary_keeps_the_timestamp_on_the_same_row_at_desktop_widths() {
        assert_eq!(summary_columns(gpui::px(611.)), 1);
        assert_eq!(summary_columns(gpui::px(612.)), 3);
        assert_eq!(summary_columns(gpui::px(724.)), 3);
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
