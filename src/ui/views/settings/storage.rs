use super::overview::{group, group_stack, surface};
use super::state::{SettingsPageState, SettingsTab};
use crate::core::version::launch_versions::LaunchVersionEntry;
use crate::core::version::storage::{Report, inspect, load_cached, save_cached};
use crate::ui::components::button::{command, icon_action_with_hover, selectable};
use crate::ui::components::icon::themed_icon;
use crate::ui::components::tooltip::Tooltip;
use crate::ui::hooks::local_versions::{self, VersionRefresh};
use crate::ui::theme::ThemeColors;
use crate::utils::format_bytes::format;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::sync::Arc;
use std::time::{Duration, Instant};

const REFRESH_INTERVAL: Duration = Duration::from_secs(300);
const REPORT_REVEAL: Duration = Duration::from_millis(180);
type SourceKey = Vec<(Arc<str>, Arc<str>)>;

#[derive(Default)]
pub(super) struct Storage {
    report: Option<Report>,
    cache_ready: bool,
    pending: bool,
    last_attempt: Option<(SourceKey, Instant)>,
    selected: Option<usize>,
    error: Option<SharedString>,
    reveal: Option<(usize, Instant, bool)>,
}

impl Storage {
    fn publish(&mut self, report: Report) {
        if self.report.as_ref() != Some(&report) {
            let generation = self.reveal.map_or(0, |(id, _, _)| id.wrapping_add(1));
            self.reveal = Some((generation, Instant::now(), self.report.is_none()));
            self.report = Some(report);
        }
    }
}

pub(super) fn visit(cx: &mut App) {
    local_versions::ensure_loaded(VersionRefresh::IfNeeded, cx);
    start(cx, false, true);
}

pub(super) fn refresh(cx: &mut App) {
    let source = local_versions::snapshot(cx);
    if !source.loading {
        let refresh = if source.error.is_some() {
            VersionRefresh::Force
        } else {
            VersionRefresh::IfNeeded
        };
        local_versions::ensure_loaded(refresh, cx);
    }
    start(cx, true, true);
}

fn source_key(versions: &[LaunchVersionEntry]) -> SourceKey {
    let mut key: Vec<_> = versions
        .iter()
        .map(|entry| (entry.path.clone(), entry.folder.clone()))
        .collect();
    key.sort_unstable();
    key.dedup();
    key
}

pub(super) fn scan(cx: &mut App) {
    start(cx, false, false);
}

fn start(cx: &mut App, force: bool, refresh_if_old: bool) {
    let state = cx.global::<SettingsPageState>();
    if state.tab != SettingsTab::Storage
        || state.storage.pending
        || crate::ui::navigation::current_route(cx) != crate::ui::navigation::AppRoute::Settings
    {
        return;
    }
    if !state.storage.cache_ready {
        cx.update_global(|s: &mut SettingsPageState, _| s.storage.pending = true);
        cx.spawn(async move |cx| {
            let cached = crate::tasks::runtime::blocking::run_io(load_cached)
                .await
                .ok()
                .flatten();
            let _ = cx.update_global(|s: &mut SettingsPageState, cx| {
                s.storage.cache_ready = true;
                s.storage.pending = false;
                if let Some(report) = cached {
                    s.storage.publish(report);
                }
                // Publish the cached summary before allowing the recursive scan.
                cx.defer(scan);
            });
        })
        .detach();
        return;
    }

    let source = local_versions::snapshot(cx);
    if source.loading {
        return;
    }
    if let Some(error) = source.error {
        if state.storage.error.as_ref() != Some(&error) {
            cx.update_global(|s: &mut SettingsPageState, _| s.storage.error = Some(error));
        }
        return;
    }
    if !source.loaded {
        return;
    }
    let key = source_key(&source.versions);
    if !force
        && state
            .storage
            .last_attempt
            .as_ref()
            .is_some_and(|(old, when)| {
                *old == key && (!refresh_if_old || when.elapsed() < REFRESH_INTERVAL)
            })
    {
        return;
    }
    let previous = state.storage.report.clone();
    cx.update_global(|s: &mut SettingsPageState, _| {
        s.storage.pending = true;
        s.storage.error = None;
        s.storage.last_attempt = Some((key.clone(), Instant::now()));
    });
    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_io(move || {
            let report = inspect(&source.versions);
            if !report.partial
                && previous.as_ref() != Some(&report)
                && let Err(error) = save_cached(&report)
            {
                tracing::debug!(%error, "could not save storage usage cache");
            }
            report
        })
        .await;
        let _ = cx.update_global(|s: &mut SettingsPageState, cx| {
            let storage = &mut s.storage;
            storage.pending = false;
            let latest = local_versions::snapshot(cx);
            if !latest.loading && latest.error.is_none() && source_key(&latest.versions) == key {
                match result {
                    Ok(report) => {
                        storage.selected = storage.selected.and_then(|index| {
                            let (name, usage) = storage.report.as_ref()?.versions.get(index)?;
                            let mut candidates = report
                                .versions
                                .iter()
                                .enumerate()
                                .filter(|(_, (current, _))| current == name);
                            let (first_index, _) = candidates.next()?;
                            if candidates.next().is_none() {
                                Some(first_index)
                            } else {
                                let mut exact = report.versions.iter().enumerate().filter(
                                    |(_, (current, current_usage))| {
                                        current == name && current_usage == usage
                                    },
                                );
                                let (match_index, _) = exact.next()?;
                                exact.next().is_none().then_some(match_index)
                            }
                        });
                        storage.publish(report);
                    }
                    Err(err) => storage.error = Some(err.to_string().into()),
                }
            } else {
                storage.last_attempt = None;
            }
            cx.defer(scan);
        });
    })
    .detach();
}

fn category_sizes(report: &Report) -> [u64; 4] {
    report
        .versions
        .iter()
        .fold([0, 0, 0, report.downloads], |mut sizes, (_, usage)| {
            sizes[0] = sizes[0].saturating_add(usage.files);
            sizes[1] = sizes[1].saturating_add(usage.worlds);
            sizes[2] = sizes[2].saturating_add(usage.packs);
            sizes
        })
}

fn size(count: Option<u64>) -> SharedString {
    count
        .map(|bytes| format(bytes).to_string())
        .unwrap_or_else(|| "—".into())
        .into()
}

fn category_labels() -> [SharedString; 4] {
    [
        t!("Storage.files"),
        t!("Storage.worlds"),
        t!("Storage.packs"),
        t!("Storage.downloads"),
    ]
}

fn text_state(storage: &Storage) -> SharedString {
    let has_report = storage.report.is_some();
    if storage.pending && has_report {
        t!("Storage.updating_cached")
    } else if storage.pending || (!has_report && storage.error.is_none()) {
        t!("common.loading")
    } else if let Some(error) = &storage.error {
        if has_report {
            t!("Storage.update_failed_cached")
        } else {
            error.clone()
        }
    } else if storage.last_attempt.is_none() {
        t!("Storage.updating_cached")
    } else if storage.report.as_ref().is_some_and(|report| report.partial) {
        t!("Storage.partial")
    } else {
        t!("Storage.folders")
    }
}

fn summary(c: &ThemeColors, storage: &Storage) -> Div {
    let report = storage.report.as_ref();
    let total = report.map(Report::total);
    let bytes = report.map(category_sizes);
    let tones = [0x76ba94, 0x6a9ae3, 0xa58bdf, 0xe2a657];
    let bar = h_stack().size_full().children(
        bytes
            .unwrap_or_default()
            .into_iter()
            .zip(tones)
            .filter(|(bytes, _)| *bytes > 0)
            .map(|(bytes, tint)| {
                div()
                    .h_full()
                    .flex_none()
                    .w(relative(bytes as f32 / total.unwrap_or(1).max(1) as f32))
                    .bg(rgb(tint))
            }),
    );
    let bar = if report.is_none() && (storage.pending || storage.error.is_none()) {
        crate::ui::components::skeleton::skeleton_text(
            "storage-cold-placeholder".into(),
            div()
                .h_full()
                .w(relative(0.28))
                .rounded(px(8.))
                .bg(c.text_muted.alpha(0.18)),
        )
    } else if let Some((generation, _, first)) = storage
        .reveal
        .filter(|(_, started, _)| started.elapsed() < REPORT_REVEAL)
        .filter(|_| {
            total.is_some_and(|bytes| bytes > 0) && !crate::core::ui_prefs::reduced_motion()
        })
    {
        bar.with_visual_animation(
            ("storage-category-reveal", generation),
            crate::ui::animation::ease_out_cubic_motion(REPORT_REVEAL)
                .fill_mode(FillMode::Both)
                .with_property(AnimationProperty::opacity(
                    if first { 0.18 } else { 0.78 },
                    1.,
                )),
        )
        .expect("storage summary reveal uses only opacity")
        .into_any_element()
    } else {
        bar.into_any_element()
    };
    let legend = h_stack().flex_wrap().gap(px(16.)).children(
        category_labels()
            .into_iter()
            .zip(tones)
            .enumerate()
            .map(|(index, (label, tint))| {
                h_stack()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(13.))
                    .text_color(c.text_secondary)
                    .child(div().size(px(8.)).flex_none().rounded_full().bg(rgb(tint)))
                    .child(label)
                    .child(size(bytes.map(|sizes| sizes[index])))
            }),
    );
    surface(c)
        .px(px(22.))
        .py(px(17.))
        .gap(px(13.))
        .child(
            h_stack()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    h_stack()
                        .items_center()
                        .gap(px(8.))
                        .text_size(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(t!("Storage.total"))
                        .child(size(total)),
                )
                .child(
                    Tooltip::new(t!("common.refresh")).attach(
                        icon_action_with_hover(
                            c,
                            "rescan-storage",
                            lucide_gpui::icon!(refresh_cw),
                            Some(c.surface_hover),
                        )
                        .tab_index(0)
                        .opacity(if storage.pending { 0.6 } else { 1. })
                        .on_click(|event, _, cx| {
                            if event.standard_click() {
                                refresh(cx);
                            }
                        }),
                    ),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(14.))
                .rounded_full()
                .overflow_hidden()
                .bg(c.surface)
                .child(bar),
        )
        .child(legend)
        .child(
            div()
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(c.text_secondary)
                .child(text_state(storage)),
        )
}

fn locations(c: &ThemeColors, report: Option<&Report>) -> Div {
    let data = SharedString::from(
        crate::utils::file_ops::bmcbl_dir()
            .to_string_lossy()
            .into_owned(),
    );
    group(
        t!("Storage.locations"),
        surface(c)
            .child(super::game_directories::storage_library_row(c))
            .child(
                super::rows::form_row(c)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(t!("Storage.launcher_data")),
                    )
                    .child(
                        Tooltip::new(data.clone()).attach(
                            div()
                                .id("storage-location")
                                .min_w(px(0.))
                                .max_w(relative(0.58))
                                .truncate()
                                .text_color(c.text_secondary)
                                .text_size(px(13.))
                                .child(data),
                        ),
                    ),
            )
            .child(
                super::rows::form_row(c)
                    .child(
                        v_stack()
                            .flex_1()
                            .min_w(px(0.))
                            .gap(px(3.))
                            .child(t!("Storage.downloads"))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(c.text_secondary)
                                    .child(size(report.map(|report| report.downloads))),
                            ),
                    )
                    .child(
                        command(c, "download-cache", false)
                            .child(t!("Storage.manage"))
                            .on_click(|event, _, cx| {
                                if event.standard_click() {
                                    crate::ui::main_window::show_tasks(cx);
                                }
                            }),
                    ),
            ),
    )
}

fn instances(c: &ThemeColors, storage: &Storage) -> Div {
    let rows = storage
        .report
        .iter()
        .flat_map(|report| report.versions.iter())
        .enumerate()
        .map(|(index, (name, usage))| {
            let is_open = storage.selected == Some(index);
            let glyph = if is_open {
                lucide_gpui::icon!(chevron_down)
            } else {
                lucide_gpui::icon!(chevron_right)
            };
            v_stack()
                .w_full()
                .when(index > 0, |r| r.border_t_1().border_color(c.border))
                .child(
                    selectable(c, ("storage-instance", index))
                        .h(px(66.))
                        .w_full()
                        .px(px(19.))
                        .rounded(px(0.))
                        .flex()
                        .items_center()
                        .gap(px(14.))
                        .tab_index(0)
                        .child(
                            div()
                                .size(px(36.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(8.))
                                .bg(c.surface)
                                .child(themed_icon(
                                    lucide_gpui::icon!(hard_drive),
                                    19.,
                                    c.text_secondary,
                                )),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(SharedString::from(name.clone())),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(13.))
                                .text_color(c.text_secondary)
                                .child(size(Some(usage.bytes()))),
                        )
                        .child(themed_icon(glyph, 17., c.text_secondary))
                        .on_click(move |event, _, cx| {
                            if event.standard_click() {
                                cx.update_global(|s: &mut SettingsPageState, _| {
                                    s.storage.selected =
                                        (s.storage.selected != Some(index)).then_some(index);
                                });
                            }
                        }),
                )
                .when(is_open, |r| {
                    r.child(
                        h_stack()
                            .w_full()
                            .flex_wrap()
                            .gap(px(20.))
                            .px(px(19.))
                            .pb(px(14.))
                            .children(
                                category_labels()
                                    .into_iter()
                                    .zip([usage.files, usage.worlds, usage.packs])
                                    .map(|(label, bytes)| {
                                        v_stack()
                                            .min_w(px(110.))
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .text_color(c.text_secondary)
                                                    .text_size(px(12.))
                                                    .child(label),
                                            )
                                            .child(
                                                div().text_size(px(13.)).child(size(Some(bytes))),
                                            )
                                    }),
                            ),
                    )
                })
        });
    group(t!("Storage.instances"), surface(c).children(rows))
}

pub(super) fn render(c: &ThemeColors, state: &SettingsPageState) -> Div {
    let storage = &state.storage;
    let page = group_stack()
        .child(summary(c, storage))
        .child(locations(c, storage.report.as_ref()))
        .when(
            storage
                .report
                .as_ref()
                .is_some_and(|report| !report.versions.is_empty()),
            |page| page.child(instances(c, storage)),
        );
    #[cfg(target_os = "windows")]
    let page = page.child(group(
        t!("StorageMigration.manual_section"),
        surface(c)
            .child(
                super::rows::form_row_with_divider(c, false)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(t!("Diagnostics.center.uwp_description")),
                    )
                    .child(
                        command(c, "settings-storage-uwp-backup", false)
                            .child(t!("SettingsOverview.view"))
                            .on_click(|_, _, cx| {
                                crate::ui::onboarding::uwp_safety::request_manual_release_backup(cx)
                            }),
                    ),
            )
            .child(
                super::rows::form_row(c)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(t!("StorageMigration.manual_title")),
                    )
                    .child(
                        command(c, "settings-storage-migration", false)
                            .child(t!("SettingsOverview.view"))
                            .on_click(|_, _, cx| {
                                crate::ui::overlays::storage_migration::open_manual(cx)
                            }),
                    ),
            ),
    ));
    page
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::version::storage::Usage;

    #[::core::prelude::v1::test]
    fn storage_summary_buckets_match_measured_total() {
        let report = Report {
            versions: vec![
                (
                    Arc::from("first"),
                    Usage {
                        files: 3,
                        worlds: 7,
                        packs: 5,
                    },
                ),
                (
                    Arc::from("second"),
                    Usage {
                        files: 2,
                        worlds: 11,
                        packs: 13,
                    },
                ),
            ],
            downloads: 17,
            partial: false,
        };
        let parts = category_sizes(&report);
        assert_eq!(parts, [5, 18, 18, 17]);
        assert_eq!(parts.iter().sum::<u64>(), report.total());
    }
}
