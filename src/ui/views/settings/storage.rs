use super::overview::{group, group_stack, icon, row, surface};
use super::state::{SettingsPageState, SettingsTab};
use crate::core::version::launch_versions::LaunchVersionEntry;
use crate::core::version::storage::{
    Instance, Report, downloads, inspect, load_cached, save_cached,
};
use crate::ui::components::button::{
    IconButton, disabled_command, ghost_button, selectable, tinted_action,
};
use crate::ui::components::icon::themed_icon;
use crate::ui::components::tooltip::Tooltip;
use crate::ui::components::{dialog, modal, skeleton, toast};
use crate::ui::hooks::local_versions::{self, VersionRefresh};
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::download::state::DownloadPageState;
use crate::utils::format_bytes::format;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const REFRESH_INTERVAL: Duration = Duration::from_secs(300);
const VISIBLE_INSTANCES: usize = 4;
type SourceKey = Vec<(Arc<str>, Arc<str>)>;

#[derive(Default)]
pub(super) struct Storage {
    report: Option<Report>,
    cache_ready: bool,
    pending: bool,
    last_attempt: Option<(SourceKey, Instant)>,
    downloads: Option<downloads::Snapshot>,
    cleaning: bool,
    selected: Option<Arc<str>>,
    show_all: bool,
    error: Option<SharedString>,
    reveal: Option<Instant>,
}

impl Storage {
    fn scanning(&self) -> bool {
        self.pending || (self.last_attempt.is_none() && self.error.is_none())
    }

    fn can_clear(&self) -> bool {
        !self.scanning()
            && !self.cleaning
            && self.error.is_none()
            && self.downloads.as_ref().is_some_and(|cache| cache.bytes > 0)
    }

    fn publish(&mut self, report: Report) {
        if self.report.as_ref() != Some(&report) {
            self.reveal = Some(Instant::now());
            self.selected = self
                .selected
                .take()
                .filter(|path| report.versions.iter().any(|entry| entry.path == *path));
            self.report = Some(report);
        }
    }
}

pub(super) fn visit(cx: &mut App) {
    local_versions::ensure_loaded(VersionRefresh::IfNeeded, cx);
    start(cx, false, true);
}

fn refresh(cx: &mut App) {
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
        || state.storage.cleaning
        || state.storage_cleanup_confirmation.is_some()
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
        if force {
            cx.update_global(|state: &mut SettingsPageState, _| {
                state.storage.last_attempt = None;
                state.storage.error = None;
            });
        }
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
            let (report, downloads) = inspect(&source.versions);
            if !report.partial
                && previous.as_ref() != Some(&report)
                && let Err(error) = save_cached(&report)
            {
                tracing::debug!(%error, "could not save storage usage cache");
            }
            (report, downloads)
        })
        .await;
        let _ = cx.update_global(|s: &mut SettingsPageState, cx| {
            let storage = &mut s.storage;
            storage.pending = false;
            let latest = local_versions::snapshot(cx);
            if !latest.loading && latest.error.is_none() && source_key(&latest.versions) == key {
                match result {
                    Ok((report, downloads)) => {
                        storage.downloads = Some(downloads);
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
        .fold([0, 0, 0, report.downloads], |mut sizes, instance| {
            let usage = &instance.usage;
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

pub(super) fn confirm_cleanup(c: &ThemeColors, i18n: &I18n, bytes: u64) -> AnyElement {
    dialog::confirm_dialog(
        i18n,
        c,
        t!("Storage.confirm_title"),
        t!("Storage.confirm_detail", size = format(bytes)),
        t!("Storage.clear"),
        true,
        false,
        modal::DismissHandle::new(),
        std::rc::Rc::new(|cx| {
            cx.update_global(|s: &mut SettingsPageState, cx| {
                s.storage_cleanup_confirmation = None;
                cx.defer(scan);
            });
        }),
        move |event, _, cx| {
            if event.standard_click() {
                clear_downloads(bytes, cx);
            }
        },
    )
}

fn clear_downloads(bytes: u64, cx: &mut App) {
    let preview = cx.update_global(|state: &mut SettingsPageState, _| {
        if state.tab != SettingsTab::Storage || state.storage_cleanup_confirmation != Some(bytes) {
            return None;
        }
        state.storage_cleanup_confirmation = None;
        let storage = &mut state.storage;
        if !storage.can_clear() {
            return None;
        }
        let report = storage.report.clone()?;
        let downloads = storage.downloads.take()?;
        storage.cleaning = true;
        Some((report, downloads))
    });
    let Some((mut report, downloads)) = preview else {
        return;
    };
    cx.spawn(async move |cx| {
        let result = crate::tasks::runtime::blocking::run_io(move || {
            // Multi-stage installs also use the cache after their transfer has finished.
            if crate::tasks::task_manager::snapshot_arcs()
                .iter()
                .any(|task| !task.is_terminal())
            {
                return (report, downloads, None);
            }
            let outcome = downloads.clear();
            let updated = downloads::inspect(&mut report.partial);
            report.downloads = updated.bytes;
            if let Err(error) = save_cached(&report) {
                tracing::debug!(%error, "could not save storage usage after cleanup");
            }
            (report, updated, Some(outcome))
        })
        .await;
        let _ = cx.update_global(|s: &mut SettingsPageState, cx| {
            s.storage.cleaning = false;
            match result {
                Ok((report, downloads, outcome)) => {
                    s.storage.publish(report);
                    s.storage.downloads = Some(downloads);
                    if let Some(outcome) = outcome {
                        if outcome.games_changed {
                            cx.update_global(|s: &mut DownloadPageState, _| {
                                s.invalidate_downloads_index()
                            });
                        }
                        let freed = format(outcome.removed);
                        if outcome.skipped > 0 {
                            toast::error(
                                cx,
                                t!("Storage.skipped", size = freed, count = outcome.skipped),
                            );
                        } else {
                            toast::success(cx, t!("Storage.cleared", size = freed));
                        }
                    } else {
                        toast::error(cx, t!("Storage.busy"));
                    }
                }
                Err(error) => {
                    s.storage.last_attempt = None;
                    toast::error(cx, t!("Storage.clear_failed", error = error.to_string()));
                }
            }
            cx.defer(scan);
        });
    })
    .detach();
}

fn open_folder(path: SharedString, cx: &mut App) {
    let task = cx.background_executor().spawn(async move {
        let folder = Path::new(path.as_ref());
        if !folder.is_absolute() || !folder.is_dir() {
            return Err(t!("Library.location_unavailable"));
        }
        crate::utils::open_path::open(path.to_string())
            .await
            .map_err(SharedString::from)
    });
    cx.spawn(async move |cx| {
        if let Err(error) = task.await {
            let _ = cx.update(|cx| toast::error(cx, error));
        }
    })
    .detach();
}

fn text_state(storage: &Storage) -> SharedString {
    if storage.cleaning {
        t!("Storage.cleaning")
    } else if storage.scanning() {
        if storage.report.is_some() {
            t!("Storage.updating_cached")
        } else {
            t!("Storage.scanning")
        }
    } else if let Some(error) = &storage.error {
        if storage.report.is_some() {
            t!("Storage.update_failed_cached")
        } else {
            error.clone()
        }
    } else if storage.report.as_ref().is_some_and(|report| report.partial) {
        t!("Storage.partial")
    } else {
        t!("Storage.folders")
    }
}

fn tones(c: &ThemeColors) -> [Hsla; 4] {
    [
        c.storage_game,
        c.storage_worlds,
        c.storage_packs,
        c.storage_downloads,
    ]
}

fn usage_bar(c: &ThemeColors, sizes: &[u64], id: &'static str, busy: bool) -> Div {
    let total = sizes.iter().copied().fold(0u64, u64::saturating_add).max(1);
    let labels = category_labels();
    let segments = sizes
        .iter()
        .copied()
        .zip(tones(c))
        .enumerate()
        .filter(|(_, (bytes, _))| *bytes != 0)
        .map(|(index, (bytes, tint))| {
            // Let flex reserve a visible sliver for subpixel categories, without
            // overflowing the track or rounding the displayed byte counts.
            let mut segment = div().h_full().flex_basis(px(0.)).min_w(px(5.)).bg(tint);
            segment.style().flex_grow = Some(100. * bytes as f32 / total as f32);
            Tooltip::new(format!("{}  {}", labels[index], format(bytes)))
                .attach(segment.id((id, index)))
        });
    h_stack()
        .relative()
        .w_full()
        .h(px(18.))
        .flex_none()
        .gap(px(2.))
        .rounded(px(6.))
        .overflow_hidden()
        .bg(if sizes.iter().all(|&v| v == 0) {
            c.text_muted.alpha(0.14)
        } else {
            c.paper
        })
        .children(segments)
        .when(busy && !crate::core::ui_prefs::reduced_motion(), |bar| {
            bar.child(
                div()
                    .absolute()
                    .h_full()
                    .left(relative(-0.25))
                    .w(relative(0.25))
                    .rounded_full()
                    .bg(c.paper.alpha(0.32))
                    .with_visual_animation(
                        "storage-scan-highlight",
                        crate::ui::animation::repeating_linear_motion(Duration::from_millis(1400))
                            .with_property(AnimationProperty::relative_translation(
                                Point::default(),
                                point(5., 0.),
                            )),
                    )
                    .expect("scan highlight only translates"),
            )
        })
}

fn legend(c: &ThemeColors, sizes: &[u64], columns: usize) -> Div {
    let labels = category_labels();
    let colors = tones(c);
    v_stack()
        .w_full()
        .gap(px(12.))
        .children(sizes.chunks(columns).enumerate().map(|(row, values)| {
            h_stack()
                .w_full()
                .gap(px(12.))
                .children(values.iter().enumerate().map(|(col, bytes)| {
                    let index = row * columns + col;
                    v_stack()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(3.))
                        .child(
                            h_stack()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .size(px(8.))
                                        .flex_none()
                                        .rounded_full()
                                        .bg(colors[index]),
                                )
                                .child(
                                    div()
                                        .min_w(px(0.))
                                        .truncate()
                                        .text_size(px(12.))
                                        .line_height(px(17.))
                                        .text_color(c.text_secondary)
                                        .child(labels[index].clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(14.))
                                .line_height(px(20.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(format(*bytes)),
                        )
                }))
        }))
}

fn summary(c: &ThemeColors, storage: &Storage, narrow: bool) -> Div {
    let busy = storage.scanning() || storage.cleaning;
    let status = text_state(storage);
    let total = storage.report.as_ref().map(Report::total);
    let state_color = if storage.error.is_some() {
        c.danger
    } else {
        c.text_secondary
    };
    let header = h_stack()
        .w_full()
        .items_center()
        .gap(px(12.))
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(2.))
                .child(
                    h_stack()
                        .items_baseline()
                        .gap(px(9.))
                        .child(
                            div()
                                .text_size(px(25.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .line_height(px(32.))
                                .child(size(total)),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(c.text_secondary)
                                .child(t!("Storage.total")),
                        ),
                )
                .child(
                    Tooltip::new(storage.error.clone().unwrap_or_else(|| status.clone())).attach(
                        div()
                            .id("storage-status")
                            .truncate()
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(state_color)
                            .child(status),
                    ),
                ),
        )
        .child(
            Tooltip::new(t!("common.refresh")).attach(
                div().id("storage-refresh-hint").child(
                    IconButton::new("rescan-storage", lucide_gpui::icon!(refresh_cw))
                        .icon_color(c.text_primary)
                        .icon_size(17.)
                        .size(px(34.))
                        .rounded_full()
                        .hover_fill(c.surface_hover)
                        .spinning(busy)
                        .disabled(busy)
                        .on_click(|event, _, cx| {
                            if event.standard_click() {
                                refresh(cx);
                            }
                        }),
                ),
            ),
        );
    let columns = if narrow { 2 } else { 4 };
    let chart = if storage.report.is_none() && busy {
        skeleton::skeleton_text(
            "storage-scan".into(),
            v_stack()
                .w_full()
                .gap(px(14.))
                .child(usage_bar(c, &[], "storage-segment", true))
                .children((0..4 / columns).map(|_| {
                    h_stack()
                        .w_full()
                        .gap(px(12.))
                        .children((0..columns).map(|_| {
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .h(px(40.))
                                .child(skeleton::text_lines(c, &[(84., 12.), (64., 15.)], px(8.)))
                        }))
                })),
        )
    } else {
        let sizes = storage
            .report
            .as_ref()
            .map(category_sizes)
            .unwrap_or_default();
        let bar = usage_bar(c, &sizes, "storage-segment", busy);
        let bar = if crate::core::ui_prefs::reduced_motion() || total.unwrap_or(0) == 0 {
            bar.into_any_element()
        } else {
            bar.with_visual_animation(
                "storage-bar-entry",
                crate::ui::animation::ease_out_cubic_motion(Duration::from_millis(260))
                    .fill_mode(FillMode::Both)
                    .with_property(AnimationProperty::horizontal_reveal(
                        HorizontalRevealEdge::Left,
                        0.,
                        1.,
                    )),
            )
            .expect("only the visible portion of the bar changes")
            .into_any_element()
        };
        let chart = v_stack()
            .w_full()
            .gap(px(14.))
            .child(bar)
            .when(storage.report.is_some(), |view| {
                view.child(legend(c, &sizes, columns))
            });
        crate::ui::animation::fade_tab_content(
            chart,
            "storage-chart",
            storage.reveal,
            Instant::now(),
        )
    };
    v_stack()
        .w_full()
        .px(px(20.))
        .py(px(18.))
        .gap(px(16.))
        .child(header)
        .child(chart)
}

fn cache_row(c: &ThemeColors, storage: &Storage) -> Div {
    let bytes = storage.report.as_ref().map(|report| report.downloads);
    let detail = match bytes {
        Some(0) => t!("Storage.empty_cache"),
        Some(bytes) => t!("Storage.reclaimable", size = format(bytes)),
        None => size(None),
    };
    let clear = if storage.can_clear() {
        tinted_action(&c.system_actions(), "storage-clear")
            .child(t!("Storage.clear"))
            .on_click(|event, _, cx| {
                if event.standard_click() {
                    cx.update_global(|s: &mut SettingsPageState, _| {
                        if s.storage.can_clear() {
                            s.storage_cleanup_confirmation =
                                s.storage.downloads.as_ref().map(|cache| cache.bytes);
                        }
                    });
                }
            })
            .into_any_element()
    } else {
        let label = if storage.cleaning {
            t!("Storage.cleaning")
        } else {
            t!("Storage.clear")
        };
        disabled_command(c, label, false, false).into_any_element()
    };
    super::rows::form_row(c)
        .child(
            v_stack()
                .flex_1()
                .min_w(px(120.))
                .gap(px(3.))
                .child(t!("Storage.downloads"))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(c.text_secondary)
                        .child(detail),
                ),
        )
        .child(
            h_stack()
                .items_center()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    ghost_button(c, "download-cache", t!("Storage.manage")).on_click(
                        |event, _, cx| {
                            if event.standard_click() {
                                crate::ui::main_window::show_tasks(cx);
                            }
                        },
                    ),
                )
                .child(clear),
        )
}

fn locations(c: &ThemeColors) -> Div {
    let data: SharedString = crate::utils::file_ops::bmcbl_dir()
        .display()
        .to_string()
        .into();
    group(
        t!("Storage.locations"),
        surface(c)
            .child(super::game_directories::storage_library_row(c))
            .child(Tooltip::new(data.clone()).attach(row(
                c,
                "storage-location",
                icon(c, lucide_gpui::icon!(hard_drive)),
                t!("Storage.launcher_data"),
                data.clone(),
                None,
                true,
                move |cx| open_folder(data.clone(), cx),
            ))),
    )
}

fn instance_detail(c: &ThemeColors, instance: &Instance, index: usize) -> AnyElement {
    let usage = &instance.usage;
    let sizes = [usage.files, usage.worlds, usage.packs];
    let path = SharedString::from(instance.path.clone());
    let detail = v_stack()
        .w_full()
        .px(px(19.))
        .pb(px(14.))
        .gap(px(12.))
        .child(usage_bar(c, &sizes, "storage-detail-bar", false).h(px(9.)))
        .child(legend(c, &sizes, sizes.len()))
        .child(
            h_stack()
                .w_full()
                .items_center()
                .gap(px(12.))
                .child(
                    Tooltip::new(path.clone()).attach(
                        div()
                            .id("storage-instance-path")
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(12.))
                            .text_color(c.text_secondary)
                            .child(path.clone()),
                    ),
                )
                .child(
                    ghost_button(c, "storage-open-instance", t!("PackDetails.folder"))
                        .text_color(c.accent_text)
                        .on_click(move |event, _, cx| {
                            if !event.standard_click() {
                                return;
                            }
                            // Paths restored from the usage cache are display-only until resolved.
                            if local_versions::snapshot(cx)
                                .versions
                                .iter()
                                .any(|v| v.path.as_ref() == path.as_ref())
                            {
                                open_folder(path.clone(), cx);
                            } else {
                                toast::error(cx, t!("Library.location_unavailable"));
                            }
                        }),
                ),
        );
    if crate::core::ui_prefs::reduced_motion() {
        return detail.into_any_element();
    }
    detail
        .with_visual_animation(
            ("storage-detail", index),
            crate::ui::animation::ease_out_cubic_motion(Duration::from_millis(180)).with_property(
                AnimationProperty::translation_opacity(
                    point(px(0.), px(-4.)),
                    Point::default(),
                    0.4,
                    1.,
                ),
            ),
        )
        .expect("storage disclosure only moves and fades")
        .into_any_element()
}

fn instances(c: &ThemeColors, storage: &Storage) -> Div {
    let mut list = surface(c);
    if let Some(report) = &storage.report {
        let limit = if storage.show_all {
            report.versions.len()
        } else {
            VISIBLE_INSTANCES
        };
        for (index, instance) in report.versions.iter().take(limit).enumerate() {
            let path = instance.path.clone();
            let is_open = storage.selected.as_ref() == Some(&path);
            let glyph = if is_open {
                lucide_gpui::icon!(chevron_down)
            } else {
                lucide_gpui::icon!(chevron_right)
            };
            let artwork: ImageSource = local_versions::icon(None, &instance.folder).into();
            let entry = selectable(c, ("storage-instance", index))
                .w_full()
                .h(px(60.))
                .px(px(19.))
                .flex()
                .items_center()
                .gap(px(12.))
                .when(index > 0, |row| row.border_t_1().border_color(c.border))
                .child(
                    img(artwork)
                        .size(px(32.))
                        .flex_none()
                        .rounded(px(7.))
                        .object_fit(ObjectFit::Contain),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(SharedString::from(instance.folder.clone())),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(13.))
                        .text_color(c.text_secondary)
                        .child(format(instance.usage.bytes())),
                )
                .child(themed_icon(glyph, 16., c.text_secondary))
                .on_click(move |event, _, cx| {
                    if event.standard_click() {
                        cx.update_global(|s: &mut SettingsPageState, _| {
                            s.storage.selected =
                                (s.storage.selected.as_ref() != Some(&path)).then(|| path.clone());
                        });
                    }
                });
            list =
                list.child(Tooltip::new(SharedString::from(instance.path.clone())).attach(entry));
            if is_open {
                list = list.child(instance_detail(c, instance, index));
            }
        }
        if report.versions.len() > VISIBLE_INSTANCES {
            let label = if storage.show_all {
                t!("common.collapse")
            } else {
                t!("Storage.show")
            };
            list = list.child(
                selectable(c, "storage-show-all")
                    .w_full()
                    .h(px(44.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_t_1()
                    .border_color(c.border)
                    .text_color(c.accent_text)
                    .text_size(px(13.))
                    .child(label)
                    .on_click(|event, _, cx| {
                        if event.standard_click() {
                            cx.update_global(|s: &mut SettingsPageState, _| {
                                s.storage.show_all = !s.storage.show_all
                            });
                        }
                    }),
            );
        }
        if report.versions.is_empty() {
            list = list.child(
                super::rows::form_row_with_divider(c, false)
                    .text_color(c.text_secondary)
                    .child(t!("Storage.empty_instances")),
            );
        }
    } else if storage.scanning() {
        list = list.child(skeleton::skeleton_text(
            "storage-instances".into(),
            v_stack().w_full().children((0..3).map(|index| {
                super::rows::form_row_with_divider(c, index > 0)
                    .child(skeleton::static_block(
                        px(32.),
                        px(32.),
                        px(7.),
                        c.text_secondary,
                        0.1,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .child(skeleton::text_lines(c, &[(120., 14.)], px(0.))),
                    )
                    .child(skeleton::static_block(
                        px(66.),
                        px(12.),
                        px(4.),
                        c.text_secondary,
                        0.1,
                    ))
            })),
        ));
    }
    group(t!("Storage.instances"), list)
}

pub(super) fn render(c: &ThemeColors, state: &SettingsPageState, width: Pixels) -> Div {
    let storage = &state.storage;
    let narrow = width <= px(760.);
    let page = group_stack()
        .child(
            surface(c)
                .child(summary(c, storage, narrow))
                .child(cache_row(c, storage))
                .child(super::game::keep_package_setting(c, state)),
        )
        .when(storage.report.is_some() || storage.scanning(), |page| {
            page.child(instances(c, storage))
        })
        .child(locations(c));
    #[cfg(target_os = "windows")]
    let page = page.child(group(
        t!("StorageMigration.manual_section"),
        surface(c)
            .child(row(
                c,
                "settings-storage-uwp-backup",
                icon(c, lucide_gpui::icon!(shield_check)),
                t!("Storage.backup"),
                t!("Diagnostics.center.uwp_description"),
                None,
                false,
                |cx| {
                    crate::ui::onboarding::uwp_safety::request_manual_release_backup(cx);
                },
            ))
            .child(row(
                c,
                "settings-storage-migration",
                icon(c, lucide_gpui::icon!(archive)),
                t!("StorageMigration.manual_title"),
                t!("Storage.migration_hint"),
                None,
                true,
                |cx| {
                    crate::ui::overlays::storage_migration::open_manual(cx);
                },
            )),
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
                Instance {
                    folder: Arc::from("first"),
                    path: Arc::from("first"),
                    usage: Usage {
                        files: 3,
                        worlds: 7,
                        packs: 5,
                    },
                },
                Instance {
                    folder: Arc::from("second"),
                    path: Arc::from("second"),
                    usage: Usage {
                        files: 2,
                        worlds: 11,
                        packs: 13,
                    },
                },
            ],
            downloads: 17,
            partial: false,
        };
        let parts = category_sizes(&report);
        assert_eq!(parts, [5, 18, 18, 17]);
        assert_eq!(parts.iter().sum::<u64>(), report.total());
    }
}
