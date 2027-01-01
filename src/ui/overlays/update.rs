use crate::tasks::TaskStage;
use crate::tasks::task_manager::{self, TaskSnapshot};
use crate::ui::animation::repeating_linear_motion;
use crate::ui::components::markdown::{Document, Item, render_item, render_list};
use crate::ui::components::{
    button, dialog, modal, progress, scroll::ScrollableElement, tooltip::Tooltip,
};
use crate::ui::state::i18n::I18n;
use crate::ui::state::update::UpdateState;
use crate::ui::theme::ThemeColors;
use crate::utils::format_bytes::{format, per_second};
use crate::utils::updater::ReleaseSummary;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::sync::Arc;
use std::time::{Duration, Instant};

const UPDATE_MODAL_MAX_WIDTH_PX: f32 = 472.;
const UPDATE_INFO_MAX_HEIGHT_PX: f32 = 560.;

pub struct UpdateMarkdownView {
    release_tag: String,
    document: Arc<Document>,
    items: Arc<Vec<Item>>,
    colors: ThemeColors,
    dark: bool,
    active: bool,
    list_state: ListState,
}

impl UpdateMarkdownView {
    pub fn new(
        release_tag: String,
        document: Arc<Document>,
        colors: ThemeColors,
        dark: bool,
    ) -> Self {
        let items = Arc::new(document.linearize());
        let list_state = ListState::new(items.len(), ListAlignment::Top, px(120.));
        Self {
            release_tag,
            document,
            items,
            colors,
            dark,
            active: true,
            list_state,
        }
    }

    pub fn matches(
        &self,
        release_tag: &str,
        document: &Arc<Document>,
        colors: &ThemeColors,
        dark: bool,
    ) -> bool {
        self.release_tag == release_tag
            && Arc::ptr_eq(&self.document, document)
            && self.dark == dark
            && self.colors == *colors
    }

    pub fn sync(
        &mut self,
        release_tag: String,
        document: Arc<Document>,
        colors: ThemeColors,
        dark: bool,
    ) {
        let changed = self.release_tag != release_tag || !Arc::ptr_eq(&self.document, &document);
        self.release_tag = release_tag;
        self.document = document;
        self.colors = colors;
        self.dark = dark;
        self.active = true;
        if changed {
            let items = Arc::new(self.document.linearize());
            self.list_state.reset(items.len());
            self.items = items;
        }
    }

    pub fn set_active(&mut self, active: bool) -> bool {
        if self.active == active {
            return false;
        }

        self.active = active;
        true
    }
}

impl Render for UpdateMarkdownView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if self.items.is_empty() {
            return div()
                .py(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .text_color(self.colors.text_muted)
                .text_size(px(13.))
                .child(t!("UpdateModal.empty_log"))
                .into_any_element();
        }

        // Short notes can size the sheet naturally. Keep large releases virtualized.
        if self.items.len() <= 16 {
            return v_stack()
                .id("update-notes")
                .min_h(px(0.))
                .flex_shrink()
                .overflow_y_scrollbar()
                .scrollbar_width(px(5.))
                .children(self.items.iter().enumerate().map(|(index, item)| {
                    div()
                        .id(("update-note", index))
                        .flex_none()
                        .child(render_item(&self.document, *item, &self.colors, self.dark))
                }))
                .into_any_element();
        }
        div()
            .h(px(UPDATE_INFO_MAX_HEIGHT_PX))
            .min_h(px(0.))
            .flex_shrink()
            .child(render_list(
                self.document.clone(),
                self.items.clone(),
                self.list_state.clone(),
                self.colors,
                self.dark,
            ))
            .into_any_element()
    }
}

fn format_date(iso: Option<&str>) -> SharedString {
    use chrono::Datelike;
    let Some(date) = iso
        .and_then(|s| s.get(..10))
        .and_then(|s| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
    else {
        return t!("UpdateModal.date.unknown");
    };
    t!(
        "UpdateModal.date.full",
        year = date.year(),
        month = date.month(),
        day = date.day()
    )
}

pub(crate) fn dismiss_if_idle(cx: &mut App) {
    cx.update_global(|state: &mut UpdateState, _| {
        if !state.downloading {
            state.set_show_modal(false, Instant::now());
        }
    });
}

pub fn render_modal(
    release: ReleaseSummary,
    markdown_view: Option<Entity<UpdateMarkdownView>>,
    _changelog_scroll_handle: ScrollHandle,
    window_width: Pixels,
    window_height: Pixels,
    modal_visible: bool,
    downloading: bool,
    task_id: Option<String>,
    snapshot: Option<Arc<TaskSnapshot>>,
    download_error: Option<String>,
    theme_factor: f32,
    modal_duration: std::time::Duration,
    accent_override: Option<Hsla>,
    _i18n: &I18n,
) -> impl IntoElement + use<> {
    let tag = release.tag.clone();
    let title = release
        .name
        .clone()
        .unwrap_or_else(|| t!("UpdateModal.default_title", tag = &tag).to_string());
    let colors = crate::ui::theme::ThemeColors::new(theme_factor, accent_override);
    let card_w = px(UPDATE_MODAL_MAX_WIDTH_PX).min((window_width - px(32.)).max(px(0.)));
    let inset = if window_width <= px(760.) {
        px(16.)
    } else {
        px(24.)
    };
    let header = if downloading {
        dialog::header(&colors, title, None::<SharedString>).px(inset)
    } else {
        dialog::title_bar(&colors, title, dismiss_if_idle).pl(inset)
    };
    let card = dialog::container(&colors, card_w)
        .w(card_w)
        .max_h((window_height * 0.90).min(px(UPDATE_INFO_MAX_HEIGHT_PX)))
        .occlude()
        .child(header.flex_none());

    let card = if downloading {
        let snap = snapshot.as_deref();
        let is_extracting = snap.is_some_and(|task| task.stage == TaskStage::EXTRACTING);
        let percent = snap
            .and_then(|task| {
                task.percent.or_else(|| {
                    task.total
                        .filter(|n| *n > 0)
                        .map(|n| task.done as f64 * 100. / n as f64)
                })
            })
            .filter(|p| p.is_finite())
            .map(|p| p.clamp(0., 100.));
        let total = snap.and_then(|task| task.total).filter(|total| *total > 0);
        let (stage_title, stage_detail) = if is_extracting {
            (
                t!("UpdateModal.summary.extracting_title"),
                t!("UpdateModal.summary.extracting_detail", tag = &tag),
            )
        } else if total.is_none() && percent.is_none() {
            (
                t!("UpdateModal.summary.downloading_title"),
                t!("UpdateModal.progress.connecting_source"),
            )
        } else {
            (
                t!("UpdateModal.summary.downloading_title"),
                t!("UpdateModal.progress.install_after_download"),
            )
        };

        let cancel_btn = button::command(&colors, "update-cancel", false)
            .on_click({
                let id = task_id;
                move |_, _window, cx| {
                    if let Some(id) = id.clone() {
                        if let Err(error) = crate::tasks::runtime::spawn_io(async move {
                            task_manager::cancel_task(&id);
                        }) {
                            tracing::error!(%error, "failed to schedule update cancellation");
                        }
                    }
                    let now = Instant::now();
                    cx.update_global(|u: &mut UpdateState, _cx| {
                        u.cancel_download();
                        u.set_show_modal(false, now);
                    });
                }
            })
            .child(if is_extracting {
                t!("common.cancel")
            } else {
                t!("UpdateModal.cancel_download")
            });

        let meter = if let Some(p) = percent {
            progress::meter(&colors, p as f32 / 100., px(5.))
        } else {
            progress::track(&colors, px(5.)).relative().child(
                div()
                    .absolute()
                    .top(px(0.))
                    .bottom(px(0.))
                    .left(relative(-0.36))
                    .w(relative(0.36))
                    .rounded_full()
                    .bg(colors.progress_fill)
                    .with_visual_animation(
                        "update-download-indeterminate",
                        repeating_linear_motion(Duration::from_millis(1200)).with_property(
                            AnimationProperty::relative_translation(
                                Point::default(),
                                point(1.42 / 0.36, 0.),
                            ),
                        ),
                    )
                    .expect("animation declares presentation properties"),
            )
        };
        let body = v_stack()
            .px(inset)
            .pb(px(16.))
            .gap(px(10.))
            .child(
                h_stack()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .min_w(px(0.))
                            .flex_1()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(stage_title),
                    )
                    .when_some(percent, |row, p| {
                        row.child(
                            div()
                                .text_size(px(13.))
                                .text_color(colors.text_secondary)
                                .child(format!("{p:.0}%")),
                        )
                    }),
            )
            .child(meter)
            .when_some(
                snap.filter(|task| !is_extracting && (total.is_some() || task.done > 0)),
                |body, task| {
                    let done = format(task.done);
                    let amount = match total {
                        Some(total) => format!("{done} / {}", format(total)),
                        None => done,
                    };
                    body.child(
                        h_stack()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .text_size(px(12.))
                            .text_color(colors.text_secondary)
                            .child(div().flex_1().child(amount))
                            .when(task.speed_bytes_per_sec > 0., |row| {
                                row.child(per_second(task.speed_bytes_per_sec))
                            })
                            .when(
                                !task.eta.is_empty() && !task.eta.eq_ignore_ascii_case("unknown"),
                                |row| {
                                    row.child(format!(
                                        "{} {}",
                                        t!("UpdateModal.progress.eta"),
                                        task.eta
                                    ))
                                },
                            ),
                    )
                },
            );
        let detail = div()
            .min_w(px(0.))
            .flex_1()
            .text_size(px(12.))
            .text_color(colors.text_secondary)
            .child(stage_detail);
        card.child(body)
            .child(dialog::actions(&colors, detail, cancel_btn).px(inset))
    } else {
        let date = format_date(release.published_at.as_deref());
        let size = release
            .asset_size
            .map(format)
            .unwrap_or_else(|| t!("UpdateModal.size.unknown").to_string());
        let (channel_label, channel_bg, channel_fg) = if release.prerelease {
            (
                t!("common.preview"),
                colors.badge_beta_bg,
                colors.badge_beta_text,
            )
        } else {
            (t!("common.release"), colors.accent_wash, colors.accent_text)
        };

        let asset_url = release.asset_url;
        let asset_name = release.asset_name;
        let manual_url = release.release_url;

        let metadata = h_stack()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(inset)
            .pb(px(12.))
            .text_size(px(12.))
            .text_color(colors.text_secondary)
            .child(
                div()
                    .px(px(7.))
                    .py(px(2.))
                    .rounded_full()
                    .bg(channel_bg)
                    .text_color(channel_fg)
                    .child(channel_label),
            )
            .child(format!("{date} · {size}"));
        let external = manual_url.map(|url| {
            button::ghost_control(&colors, "update-external")
                .text_color(colors.accent_text)
                .child(t!("UpdateModal.browser_download"))
                .child(
                    svg()
                        .path(lucide_gpui::icon!(external_link))
                        .size(px(14.))
                        .text_color(colors.accent_text),
                )
                .on_click(move |_, _, cx| cx.open_url(&url))
        });
        let primary_label = if download_error.is_some() {
            t!("common.retry")
        } else {
            t!("UpdateModal.update_now")
        };
        let later = button::secondary_button(&colors, "update-later", t!("UpdateModal.later"))
            .on_click(|_, _, cx| dismiss_if_idle(cx));

        let now_btn = if let Some(url) = asset_url {
            let filename_hint = asset_name;
            let windows_update = release.windows_update;
            button::primary_button(&colors, "update-now", primary_label)
                .on_click(move |_, _window, cx| {
                    let url = url.clone();
                    let filename_hint = filename_hint.clone();
                    let windows_update = windows_update.clone();
                    let task_id = format!("update-task-{}", uuid::Uuid::new_v4().to_string());
                    cx.update_global(|u: &mut UpdateState, _cx| {
                        u.begin_download(task_id.clone(), task_manager::subscribe_task_updates());
                    });
                    cx.spawn(async move |cx| {
                        let args = crate::utils::updater::UpdateArgs {
                            url,
                            filename_hint,
                            windows_update,
                            target_exe_path: None,
                            timeout_secs: Some(120),
                            auto_quit: Some(true),
                            task_id: Some(task_id),
                        };
                        let result = cx
                            .background_spawn(async move {
                                crate::utils::updater::blocking::update(args)
                            })
                            .await;

                        match result {
                            Ok(value) => {
                                if value
                                    .get("cancelled")
                                    .and_then(serde_json::Value::as_bool)
                                    .unwrap_or(false)
                                {
                                    tracing::info!("update cancelled by user");
                                    let _ = cx.update_global(|u: &mut UpdateState, _cx| {
                                        u.cancel_download();
                                    });
                                }
                            }
                            Err(err) => {
                                if crate::ui::state::update::is_cancelled_download_error(&err) {
                                    tracing::info!("update cancelled by user");
                                    let _ = cx.update_global(|u: &mut UpdateState, _cx| {
                                        u.cancel_download();
                                    });
                                    return;
                                }

                                tracing::error!("update error: {err}");
                                let _ = cx.update_global(|u: &mut UpdateState, _cx| {
                                    u.fail_download(err.to_string());
                                });
                            }
                        }
                    })
                    .detach();
                })
                .into_any_element()
        } else {
            button::disabled_command(&colors, primary_label, true, false).into_any_element()
        };

        let notes = markdown_view.map_or_else(
            || {
                div()
                    .py(px(16.))
                    .text_size(px(13.))
                    .text_color(colors.text_muted)
                    .child(t!("UpdateModal.preparing_changelog"))
                    .into_any_element()
            },
            |view| view.into_any_element(),
        );
        let actions = dialog::actions(
            &colors,
            div().children(external),
            h_stack()
                .flex_wrap()
                .gap(px(8.))
                .justify_end()
                .child(later)
                .child(now_btn),
        )
        .justify_between()
        .px(inset);
        card.child(metadata)
            .child(
                v_stack()
                    .min_h(px(0.))
                    .flex_shrink()
                    .overflow_hidden()
                    .px(inset)
                    .pb(px(16.))
                    .child(notes),
            )
            .when_some(download_error, |card, error| {
                card.child(
                    Tooltip::new(error.clone()).attach(
                        div()
                            .id("update-error")
                            .px(inset)
                            .pb(px(12.))
                            .flex_none()
                            .child(
                                div()
                                    .text_color(colors.danger)
                                    .text_size(px(13.))
                                    .line_height(px(19.))
                                    .line_clamp(3)
                                    .child(error),
                            ),
                    ),
                )
            })
            .child(actions)
    };

    modal::retained_layer(
        card,
        colors.backdrop,
        modal_visible,
        "update-modal-motion",
        modal_duration,
    )
}

#[cfg(test)]
mod keyboard_tests {
    use super::*;
    use std::time::Duration;

    struct UpdateDialogProbe {
        trigger: FocusHandle,
    }

    impl Render for UpdateDialogProbe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let metrics = window.viewport_size();
            let state = cx.global::<UpdateState>();
            let visible = state.modal_visible;
            let body = if visible {
                render_modal(
                    ReleaseSummary {
                        tag: "v0.0.0-test".into(), name: None, prerelease: false,
                        published_at: None, asset_name: None, asset_url: None,
                        asset_size: None, body: None, windows_update: None, release_url: None,
                    },
                    None, ScrollHandle::new(), metrics.width, metrics.height, true,
                    state.downloading, None, None, None, 0., Duration::ZERO, None,
                    cx.global::<I18n>(),
                ).into_any_element()
            } else {
                div().into_any_element()
            };
            div().size_full()
                .child(div().track_focus(&self.trigger).child("Update"))
                .child(modal::retained_dialog_keyboard(
                    body, "update-test", visible, dismiss_if_idle, window, cx,
                ))
        }
    }

    #[gpui::test]
    fn update_dialog_keyboard_preserves_active_download_and_restores_focus(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(UpdateState::default());
        });
        let (view, visual) = cx.add_window_view(|_, cx| {
            cx.observe_global::<UpdateState>(|_, cx| cx.notify()).detach();
            UpdateDialogProbe { trigger: cx.focus_handle().tab_stop(true) }
        });
        let trigger = view.read_with(visual, |view, _| view.trigger.clone());
        visual.update(|window, cx| {
            window.focus(&trigger, cx);
            cx.update_global(|state: &mut UpdateState, _| {
                state.set_show_modal(true, Instant::now());
                state.downloading = true;
                state.task_id = Some("test-task-never-started".to_owned());
            });
        });
        visual.run_until_parked();
        for key in ["tab", "tab", "shift-tab"] {
            visual.simulate_keystrokes(key);
            visual.update(|window, cx| {
                assert!(window.focused(cx).is_some());
                assert!(!trigger.is_focused(window), "focus escaped via {key}");
            });
        }
        visual.simulate_keystrokes("escape");
        visual.update(|window, cx| {
            let state = cx.global::<UpdateState>();
            assert!(state.modal_visible && state.downloading);
            assert_eq!(state.task_id.as_deref(), Some("test-task-never-started"));
            assert!(!trigger.is_focused(window));
            cx.update_global(|state: &mut UpdateState, _| state.downloading = false);
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("escape");
        visual.update(|window, cx| {
            assert!(!cx.global::<UpdateState>().modal_visible);
            assert!(trigger.is_focused(window), "focus did not return");
        });
    }
}
