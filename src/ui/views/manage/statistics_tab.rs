use super::*;
use crate::core::version::game_info::GameInfo;
use crate::ui::components::skeleton::{static_block, text_lines};
use chrono::{Datelike, Days, NaiveDate, Utc};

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
    range: StatisticsRange,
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
    // Use one bounded, date-keyed projection for both plots. Only daily
    // aggregates exist, and the writer splits sessions at UTC midnight.
    let today = Utc::now().date_naive();
    let days = info
        .map(|info| recent_days(info, today, range))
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
    let header = h_stack()
        .w_full()
        .min_w(px(0.))
        .flex_none()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.))
        .mt(px(10.))
        .mb(px(9.))
        .child(
            h_stack()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .text_size(px(17.))
                        .line_height(px(24.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(t!("ManagePage.stats_play_trends")),
                )
                .when_some(days.first(), |title, first| {
                    title.child(
                        div()
                            .text_size(px(12.))
                            .text_color(colors.text_secondary)
                            .child(format!(
                                "{} – {} UTC",
                                first.date.format("%m/%d"),
                                today.format("%m/%d")
                            )),
                    )
                }),
        )
        .child(range_selector(colors, range, cx));

    let mut stack = v_stack()
        .w_full()
        .min_w(px(0.))
        .flex_none()
        .child(summary)
        .child(header);
    if let Some(version) = ready {
        let mut plots = v_stack().w_full().gap(px(12.)).flex_none();
        let mut count = 0;
        for metric in [chart::Metric::Duration, chart::Metric::Launches] {
            let Some(plot) = metric.prepare(&days, range, locale) else {
                continue;
            };
            count += 1;
            let total = t!("ManagePage.stats_range_total", value = &plot.total);
            let title = metric.title();
            let view = plot.mount(&version.path, colors, state, window, cx);
            plots = plots.child(plot_section(
                title,
                div()
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .text_color(colors.text_secondary)
                    .child(total),
                plot_height,
                view,
            ));
        }
        stack = if count == 0 {
            stack.child(
                div()
                    .py(px(36.))
                    .text_center()
                    .text_size(px(14.))
                    .text_color(colors.text_secondary)
                    .child(t!("ManagePage.stats_empty_range")),
            )
        } else {
            stack.child(plots)
        };
    } else {
        // Do not fabricate bars while the initial snapshot or a retry is pending.
        stack = stack.child(
            v_stack().gap(px(12.)).children(
                [chart::Metric::Duration, chart::Metric::Launches]
                    .into_iter()
                    .map(|metric| {
                        plot_section(
                            metric.title(),
                            static_block(px(82.), px(12.), px(4.), colors.text_secondary, 0.10),
                            plot_height,
                            div().size_full().py(px(10.)).child(
                                div()
                                    .size_full()
                                    .rounded(px(8.))
                                    .bg(colors.text_secondary.alpha(0.045)),
                            ),
                        )
                    }),
            ),
        );
    }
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

fn plot_section(
    title: SharedString,
    total: impl IntoElement,
    height: Pixels,
    plot: impl IntoElement,
) -> Div {
    v_stack()
        .w_full()
        .min_w(px(0.))
        .flex_none()
        .child(
            h_stack()
                .w_full()
                .h(px(20.))
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(total),
        )
        .child(div().w_full().h(height).flex_none().child(plot))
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
                if page.statistics_range != target {
                    page.statistics_range = target;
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
    .height(px(36.))
    .item_width(px(82.))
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
            .text_size(px(20.))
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
        .map(|date| {
            let daily = info.daily.get(&date).cloned().unwrap_or_default();
            DailyPoint {
                date,
                sessions: daily.sessions,
                play_time: daily.play_time,
            }
        })
        .collect()
}

fn day_label(date: NaiveDate, range: StatisticsRange, locale: crate::i18n::Locale) -> String {
    use crate::i18n::Locale;
    if range == StatisticsRange::Fortnight {
        return date.format("%m/%d").to_string();
    }
    let day = date.weekday().num_days_from_monday() as usize;
    match locale {
        Locale::ZhCn => ["周一", "周二", "周三", "周四", "周五", "周六", "周日"][day],
        Locale::ZhTw => ["週一", "週二", "週三", "週四", "週五", "週六", "週日"][day],
        Locale::EnUs => ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][day],
        Locale::JaJp => ["月", "火", "水", "木", "金", "土", "日"][day],
        Locale::KoKr => ["월", "화", "수", "목", "금", "토", "일"][day],
    }
    .to_owned()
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
