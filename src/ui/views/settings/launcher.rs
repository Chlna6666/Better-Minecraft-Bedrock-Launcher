use crate::i18n::Locale;
use crate::ui::components::dropdown::DropdownOption;
use crate::ui::components::{button::command, modal, scroll::ScrollableElement as _};
use crate::ui::state::i18n::{I18n, LanguageController, LanguagePreference, LanguageRequest};
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::{LauncherPanel, SettingsPageState};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::rc::Rc;
use tracing::warn;

use super::common::{snapshot_from_state, spawn_persist_settings};
use super::rows::{setting_dropdown_row, setting_select, setting_toggle_row};
use crate::ui::components::toast::{self, ToastKind};

pub(super) mod connectivity;
mod download;
pub(super) mod logs;

fn bloader_auto_update_row(colors: &ThemeColors, state: &SettingsPageState) -> Stateful<Div> {
    use crate::ui::components::toggle_switch::ToggleSwitch;
    super::rows::form_row(colors)
        .id("settings-bloader-autoupdate")
        .child(super::common::card_text(
            colors,
            t!("LauncherSettings.bloader_auto_update"),
            t!("LauncherSettings.bloader_auto_update_desc"),
        ))
        .child(div().opacity(if state.bloader_auto_update_saving { 0.55 } else { 1.0 })
            .child(ToggleSwitch::new(
                "settings-bloader-autoupdate-toggle",
                colors,
                state.bloader_auto_update,
                |cx| super::bloader_preference::toggle(cx, false),
            )))
}

pub(super) fn render_launcher_tab(
    colors: &ThemeColors,
    i18n: &I18n,
    state: &SettingsPageState,
) -> Div {
    use super::overview::{group, group_stack, surface};
    let section = t!("Settings.tabs.launcher");
    group_stack()
        .child(group(
            t!("SettingsOverview.general"),
            surface(colors)
                .child(language_row(colors, i18n, state))
                .child(render_engine_row(colors, i18n, state))
                .child(gpu_adapter_row(colors, i18n, state))
                .child(frame_rate_row(colors, state)),
        ))
        .child(group(
            t!("SettingsOverview.update_download"),
            surface(colors)
                .child(
                    setting_toggle_row(
                        colors,
                        section.clone(),
                        t!("LauncherSettings.auto_check_updates"),
                        t!("LauncherSettings.auto_check_updates_desc"),
                        state.auto_check_updates,
                        "settings-launcher-autoupdate",
                        |settings| settings.auto_check_updates = !settings.auto_check_updates,
                    )
                    .border_t(px(0.)),
                )
                .child(
                    launcher_setting(colors, t!("LauncherSettings.update_channel"))
                        .child(update_channel_dropdown(colors, i18n, state)),
                )
                .child(bloader_auto_update_row(colors, state))
                .child(
                    launcher_setting(colors, t!("LauncherSettings.bloader_check_updates"))
                        .child(command(colors, "settings-bloader-check-updates", false)
                            .child(t!("LauncherSettings.bloader_check_now"))
                            .on_click(|event, _, cx| {
                                if event.standard_click() {
                                    let versions = cx.global::<crate::ui::state::local_versions::LocalVersionsState>().versions.clone();
                                    crate::core::minecraft::launcher::bloader_checks::schedule_manual(versions);
                                }
                            })),
                )
                .child(connectivity::row(
                    colors,
                    i18n,
                    state.launcher_connectivity_running,
                ))
                .child(
                    launcher_setting(colors, t!("Settings.transfer")).child(
                        command(colors, "settings-open-network", false)
                            .child(t!("SettingsOverview.configure"))
                            .on_click(|event, _, cx| {
                                if event.standard_click() {
                                    open_panel(LauncherPanel::Downloads, cx);
                                }
                            }),
                    ),
                ),
        ))
        .child(group(
            t!("SettingsOverview.developer"),
            surface(colors)
                .child(
                    launcher_setting(colors, t!("LauncherSettings.logs.title"))
                        .border_t(px(0.))
                        .child(
                            command(colors, "settings-open-logs", false)
                                .child(t!("SettingsOverview.view"))
                                .on_click(|event, _, cx| {
                                    if event.standard_click() {
                                        open_panel(LauncherPanel::Logs, cx);
                                    }
                                }),
                        ),
                )
                .child(setting_toggle_row(
                    colors,
                    section.clone(),
                    t!("LauncherSettings.debug"),
                    t!("LauncherSettings.debug_desc"),
                    state.debug,
                    "settings-launcher-debug",
                    |s| s.debug = !s.debug,
                ))
                .child(setting_toggle_row(
                    colors,
                    section.clone(),
                    t!("LauncherSettings.gpui_trace"),
                    t!("LauncherSettings.gpui_trace_desc"),
                    state.gpui_trace,
                    "settings-launcher-gpui-trace",
                    |s| s.gpui_trace = !s.gpui_trace,
                ))
                .child(
                    super::rows::form_row(colors)
                        .id("settings-launcher-stats")
                        .child(super::common::card_text(
                            colors,
                            t!("LauncherSettings.stats_upload"),
                            t!("LauncherSettings.stats_upload_desc"),
                        ))
                        .child(crate::ui::components::toggle_switch::ToggleSwitch::new(
                            "settings-launcher-stats-toggle",
                            colors,
                            state.stats_upload,
                            |cx| toggle_usage_stats(cx, None),
                        )),
                )
                .child(setting_toggle_row(
                    colors,
                    section.clone(),
                    t!("LauncherSettings.error_report_sentry"),
                    t!("LauncherSettings.error_report_sentry_desc"),
                    state.error_report_sentry_enabled,
                    "settings-launcher-error-report-sentry",
                    |s| s.error_report_sentry_enabled = !s.error_report_sentry_enabled,
                ))
                .child(setting_toggle_row(
                    colors,
                    section,
                    t!("LauncherSettings.error_report_sentry_auto"),
                    t!("LauncherSettings.error_report_sentry_auto_desc"),
                    state.error_report_sentry_auto,
                    "settings-launcher-error-report-sentry-auto",
                    |s| s.error_report_sentry_auto = !s.error_report_sentry_auto,
                ))
                .child(sentry_test_row(colors, i18n, state)),
        ))
}

/// Both entry points edit one choice. Keep it out of general settings snapshots:
/// a slower save from a different control must never re-enable telemetry.
pub(crate) fn toggle_usage_stats(cx: &mut App, guide_view: Option<EntityId>) {
    let (requested, busy) = cx.update_global(|state: &mut SettingsPageState, _| {
        state.stats_upload = !state.stats_upload;
        let busy = std::mem::replace(&mut state.stats_saving, true);
        (state.stats_upload, busy)
    });
    if busy {
        return;
    }
    cx.spawn(async move |cx| {
        let mut requested = requested;
        loop {
            let result = crate::tasks::runtime::blocking::run_io(move || {
                crate::config::settings::persist_stats_upload(requested)
            })
            .await;
            let saved = matches!(&result, Ok(Ok(())));
            if !saved {
                warn!(?result, "could not save usage statistics preference");
            }
            let Ok(next) = cx.update(|cx| {
                let (next, failed) = cx.update_global(|state: &mut SettingsPageState, _| {
                    // Only one write runs at once. If the user changed their mind,
                    // save the latest value, or stop if the old value is still on disk.
                    if saved && state.stats_upload != requested {
                        return (Some(state.stats_upload), false);
                    }
                    state.stats_saving = false;
                    let failed = !saved && state.stats_upload == requested;
                    if failed {
                        state.stats_upload = !requested;
                    }
                    (None, failed)
                });
                if failed {
                    toast::error(cx, t!("Settings.save_failed"));
                }
                if let Some(view) = guide_view {
                    cx.notify(view);
                } else if failed {
                    cx.refresh_windows();
                }
                next
            }) else {
                break;
            };
            let Some(next) = next else { break };
            requested = next;
        }
    })
    .detach();
}

fn launcher_setting(c: &ThemeColors, label: SharedString) -> Div {
    super::rows::form_row(c).child(div().flex_1().min_w(px(0.)).child(label))
}

pub(super) fn open_panel(panel: LauncherPanel, cx: &mut App) {
    cx.update_global(|s: &mut SettingsPageState, _| s.launcher_panel = Some(panel));
    if panel == LauncherPanel::Logs {
        logs::refresh_log_stats(cx);
    }
}

pub(super) fn render_launcher_overlay(
    colors: &ThemeColors,
    window_width: Pixels,
    window_height: Pixels,
    i18n: &I18n,
    state: &SettingsPageState,
) -> Option<AnyElement> {
    if let Some(connectivity) =
        connectivity::render_connectivity_modal(colors, i18n, state, window_width, window_height)
    {
        return Some(connectivity);
    }
    let panel = state.launcher_panel?;
    if panel == LauncherPanel::Logs {
        return Some(logs::sheet(colors, colors.backdrop, state, false, close_panel));
    }
    let handle = modal::DismissHandle::default();
    let actions = colors.system_actions();
    let (title, body, footer) = match panel {
        LauncherPanel::Downloads => {
            let close = handle.clone();
            (
                t!("Settings.transfer"),
                download::render_download_settings(colors, i18n, state).into_any_element(),
                crate::ui::components::dialog::actions(
                    colors,
                    Empty,
                    command(&actions, "launcher-panel-done", true)
                        .h(px(34.))
                        .child(t!("common.close"))
                        .on_click(move |_, _, cx| close.dismiss(cx)),
                ),
            )
        }
        LauncherPanel::Logs => unreachable!(),
    };
    let close = handle.clone();
    let content = v_stack()
        .size_full()
        .min_h(px(0.))
        .min_w(px(0.))
        .rounded_l(px(22.))
        .bg(colors.paper)
        .text_color(colors.text_primary)
        .overflow_hidden()
        .child(
            crate::ui::components::dialog::title_bar(colors, title, move |cx| close.dismiss(cx))
                .h(px(72.)),
        )
        .child(
            div()
                .id(("launcher-tool-sheet-scroll", panel as usize))
                .flex_1()
                .min_h(px(0.))
                .px(px(24.))
                .pb(px(18.))
                .overflow_y_scrollbar()
                .child(body),
        )
        .child(footer);
    Some(modal::dismissible_layer(
        content,
        colors.backdrop,
        Rc::new(close_panel),
        modal::DismissOptions::default()
            .right_sheet(px(530.))
            .with_handle(handle),
    ))
}

fn close_panel(cx: &mut App) {
    cx.update_global(|s: &mut SettingsPageState, _| s.launcher_panel = None);
}

fn frame_rate_row(colors: &ThemeColors, state: &SettingsPageState) -> impl IntoElement {
    let values = vec![
        SharedString::from("vsync"),
        SharedString::from("custom"),
        SharedString::from("unlimited"),
    ];
    let labels = vec![
        t!("LauncherSettings.fps.vsync"),
        t!("LauncherSettings.fps.custom"),
        t!("LauncherSettings.fps.unlimited"),
    ];
    let selected_index = values
        .iter()
        .position(|v| {
            v.as_ref() == crate::frame_rate::normalized_mode(state.frame_rate_mode.as_ref())
        })
        .unwrap_or(0);
    let options = labels
        .iter()
        .cloned()
        .map(crate::ui::components::dropdown::DropdownOption::from)
        .collect::<Vec<_>>();
    let dropdown = setting_select(
        "settings-launcher-fps-mode-dropdown",
        colors,
        px(180.),
        labels[selected_index].clone(),
        options,
        selected_index,
        true,
        move |index, _window, cx| {
            let new_mode = values
                .get(index)
                .cloned()
                .unwrap_or_else(|| SharedString::from("vsync"));
            let snapshot = cx.update_global(|settings: &mut SettingsPageState, _cx| {
                settings.frame_rate_mode = new_mode;
                super::common::snapshot_from_state(settings)
            });
            super::common::spawn_persist_settings(snapshot, None, cx);
        },
    );
    v_stack()
        .child(
            super::rows::form_row(colors)
                .id("settings-launcher-fps")
                .child(super::common::card_text(
                    colors,
                    t!("LauncherSettings.fps.title"),
                    t!("LauncherSettings.fps.restart_hint"),
                ))
                .child(dropdown),
        )
        .when(state.frame_rate_mode.as_ref() == "custom", |this| {
            this.child(super::common::sub_numeric_row(
                colors,
                t!("LauncherSettings.fps.limit"),
                state.frame_rate_limit_input.as_ref(),
                "120",
            ))
        })
}

fn sentry_test_row(
    colors: &ThemeColors,
    _i18n: &I18n,
    state: &SettingsPageState,
) -> impl IntoElement {
    let enabled = state.error_report_sentry_enabled;

    launcher_setting(colors, t!("LauncherSettings.error_report_sentry_test")).child(
        command(colors, "settings-launcher-error-report-sentry-test", false)
            .opacity(if enabled { 1. } else { 0.55 })
            .child(t!("LauncherSettings.error_report_sentry_test_send"))
            .on_click(move |event, _, cx| {
                if !event.standard_click() {
                    return;
                }
                if !enabled {
                    toast::error(cx, t!("Diagnostics.toast.sentry_unconfigured"));
                    return;
                }
                spawn_sentry_test_log(cx);
            }),
    )
}

fn spawn_sentry_test_log(cx: &mut App) {
    let toast_id = toast::pending(cx, t!("LauncherSettings.error_report_sentry_test_sending"));
    let success_message = t!("LauncherSettings.error_report_sentry_test_sent");

    cx.spawn(async move |cx| {
        let result = cx
            .background_spawn(async move {
                let config = crate::config::settings::read()?;
                let Some(dsn) =
                    crate::config::settings::resolved_error_report_sentry_dsn(&config.launcher)
                else {
                    anyhow::bail!("sentry dsn is not configured");
                };

                crate::utils::diagnostics::send_sentry_test_log(&dsn)
            })
            .await;

        match result {
            Ok(()) => toast::async_app::resolve(cx, toast_id, ToastKind::Success, success_message),
            Err(error) => toast::async_app::resolve(
                cx,
                toast_id,
                ToastKind::Error,
                SharedString::from(format!("Sentry test log failed: {error:#}")),
            ),
        }

        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn language_preference(code: &str) -> Option<LanguagePreference> {
    let code = code.trim();
    if code.eq_ignore_ascii_case("auto") || code.eq_ignore_ascii_case("system") {
        return Some(LanguagePreference::Auto);
    }
    Locale::all()
        .iter()
        .copied()
        .find(|locale| locale.code().eq_ignore_ascii_case(code))
        .map(LanguagePreference::Explicit)
}

/// User's current preference (including an in-flight save), not the effective UI locale.
pub(crate) fn onboarding_language_code(cx: &App) -> &'static str {
    match cx
        .try_global::<SettingsPageState>()
        .and_then(|state| language_preference(state.language.as_ref()))
    {
        Some(LanguagePreference::Explicit(locale)) => locale.code(),
        _ => "system",
    }
}

/// Apply the language now and enqueue persistence through the same controller as Settings.
/// A false return means an unsupported code; persistence errors are handled by the controller.
pub(crate) fn apply_onboarding_language(code: &str, cx: &mut App) -> bool {
    let Some(preference) = language_preference(code) else {
        return false;
    };
    let locale = match preference {
        LanguagePreference::Auto => {
            let system = crate::utils::system_info::system_language();
            Locale::from_code(&system).unwrap_or(Locale::EnUs)
        }
        LanguagePreference::Explicit(locale) => locale,
    };
    if cx.global::<SettingsPageState>().language.as_ref() != preference.code() {
        cx.update_global(|settings: &mut SettingsPageState, _| {
            settings.language = preference.code().into();
        });
    }
    submit_language(LanguageRequest { preference, locale }, cx);
    true
}

fn submit_language(request: LanguageRequest, cx: &mut App) {
    let requested_locale = request.locale;
    let request_to_start =
        cx.update_global(|controller: &mut LanguageController, _cx| controller.submit(request));

    if cx.global::<I18n>().locale() != requested_locale {
        cx.update_global(|i18n: &mut I18n, _cx| {
            i18n.set_locale(requested_locale);
        });
    }

    let Some((request_id, request)) = request_to_start else {
        return;
    };

    let toast_id = toast::pending(
        cx,
        cx.global::<I18n>()
            .t_key(crate::i18n_key!("LauncherSettings.language_saving")),
    );
    cx.spawn(async move |cx| {
        let mut current = (request_id, request);
        loop {
            let (id, request) = current;
            let save_result = crate::tasks::runtime::blocking::run_io({
                let code = request.preference.code().to_string();
                move || crate::config::settings::persist_language(&code)
            })
            .await;
            let error_text = match save_result {
                Ok(Ok(())) => {
                    crate::utils::telemetry::notify_language_changed(request.preference.code());
                    None
                }
                Ok(Err(error)) => {
                    warn!("persist language failed: {error}");
                    Some(error.to_string())
                }
                Err(error) => {
                    warn!("persist language join error: {error}");
                    Some(error.to_string())
                }
            };

            let completion = match cx.update_global(|controller: &mut LanguageController, _cx| {
                controller.complete(id, error_text.is_none())
            }) {
                Ok(completion) => completion,
                Err(error) => {
                    warn!("complete language request failed: {error:?}");
                    break;
                }
            };

            if let Some(rollback) = completion.rollback {
                let current_locale = cx
                    .read_global(|i18n: &I18n, _cx| i18n.locale())
                    .unwrap_or(rollback.locale);
                if current_locale != rollback.locale
                    && let Err(error) = cx.update_global(|i18n: &mut I18n, _cx| {
                        i18n.set_locale(rollback.locale);
                    })
                {
                    warn!("rollback language failed: {error:?}");
                }
                if let Err(error) = cx.update_global(|settings: &mut SettingsPageState, _cx| {
                    settings.language = SharedString::from(rollback.preference.code());
                }) {
                    warn!("rollback language setting failed: {error:?}");
                }
                let error = error_text.unwrap_or_else(|| "unknown error".to_string());
                let message = cx
                    .read_global(|_i18n: &I18n, _cx| {
                        t!("LauncherSettings.language_save_failed", error = error)
                    })
                    .unwrap_or_else(|_| SharedString::from("Language save failed"));
                toast::async_app::resolve(cx, toast_id, ToastKind::Error, message);
                break;
            }

            if let Some(next) = completion.next {
                current = next;
                continue;
            }

            let message = cx
                .read_global(|i18n: &I18n, _cx| {
                    i18n.t_key(crate::i18n_key!("LauncherSettings.language_saved"))
                })
                .unwrap_or_else(|_| SharedString::from("Language saved"));
            toast::async_app::resolve(cx, toast_id, ToastKind::Success, message);
            break;
        }

        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn language_row(colors: &ThemeColors, i18n: &I18n, state: &SettingsPageState) -> impl IntoElement {
    fn language_label(_i18n: &I18n, code: &str) -> SharedString {
        let code = code.trim();
        if code.eq_ignore_ascii_case("auto") {
            return t!("LauncherSettings.lang_options.auto");
        }
        match Locale::from_code(code) {
            Some(Locale::ZhCn) => SharedString::from("简体中文"),
            Some(Locale::ZhTw) => SharedString::from("繁体中文"),
            Some(Locale::EnUs) => SharedString::from("English"),
            Some(Locale::JaJp) => SharedString::from("日本語"),
            Some(Locale::KoKr) => SharedString::from("한국어"),
            None => SharedString::from(code.to_string()),
        }
    }

    let section = t!("Settings.tabs.launcher");

    let codes: Vec<SharedString> = vec![
        SharedString::from("auto"),
        SharedString::from("zh-CN"),
        SharedString::from("zh-TW"),
        SharedString::from("en-US"),
        SharedString::from("ja-JP"),
        SharedString::from("ko-KR"),
    ];

    let mut options = Vec::with_capacity(codes.len());
    for code in &codes {
        options.push(DropdownOption::from(language_label(i18n, code.as_ref())));
    }

    let selected_index = codes
        .iter()
        .position(|c| {
            c.as_ref()
                .eq_ignore_ascii_case(state.language.as_ref().trim())
        })
        .unwrap_or(0);

    let display = language_label(i18n, state.language.as_ref());

    setting_dropdown_row(
        colors,
        section,
        t!("LauncherSettings.language"),
        t!("LauncherSettings.language_desc"),
        "settings-language",
        px(160.),
        display,
        options,
        selected_index,
        true,
        move |index, _window, cx| {
            if let Some(code) = codes.get(index) {
                apply_onboarding_language(code.as_ref(), cx);
            }
        },
    )
    .border_t(px(0.))
}

fn render_engine_label(_i18n: &I18n, renderer_backend: &SharedString) -> SharedString {
    match crate::config::settings::normalize_renderer_backend(renderer_backend.as_ref()).as_str() {
        "vulkan" => t!("LauncherSettings.render_engine.vulkan"),
        "dx12" => t!("LauncherSettings.render_engine.dx12"),
        "dx11" => t!("LauncherSettings.render_engine.dx11"),
        "opengl" => t!("LauncherSettings.render_engine.opengl"),
        _ => t!("LauncherSettings.render_engine.auto"),
    }
}

fn render_engine_row(
    colors: &ThemeColors,
    i18n: &I18n,
    state: &SettingsPageState,
) -> impl IntoElement {
    let section = t!("Settings.tabs.launcher");

    let values = vec![
        SharedString::from("auto"),
        #[cfg(target_os = "windows")]
        SharedString::from("dx11"),
        #[cfg(all(target_os = "windows", feature = "gpui-windows-dx12"))]
        SharedString::from("dx12"),
        #[cfg(any(
            target_os = "linux",
            all(target_os = "windows", feature = "gpui-windows-vulkan")
        ))]
        SharedString::from("vulkan"),
        #[cfg(all(
            feature = "gpui-opengl",
            any(target_os = "windows", target_os = "linux")
        ))]
        SharedString::from("opengl"),
    ];

    let current =
        crate::config::settings::normalize_renderer_backend(state.renderer_backend.as_ref());
    let options = values
        .iter()
        .map(|value| DropdownOption::from(render_engine_label(i18n, value)))
        .collect::<Vec<_>>();
    let selected_index = values
        .iter()
        .position(|value| value.as_ref().eq_ignore_ascii_case(&current))
        .unwrap_or(0);
    let display = values
        .get(selected_index)
        .map(|value| render_engine_label(i18n, value))
        .unwrap_or_else(|| t!("LauncherSettings.render_engine.auto"));

    setting_dropdown_row(
        colors,
        section,
        t!("LauncherSettings.render_engine"),
        t!("LauncherSettings.render_engine_desc"),
        "settings-render-engine",
        px(150.),
        display,
        options,
        selected_index,
        true,
        move |index, _window, cx| {
            let renderer_backend = values
                .get(index)
                .cloned()
                .unwrap_or_else(|| SharedString::from("auto"))
                .to_string();
            let selected_renderer_backend = renderer_backend.clone();
            let snapshot = cx.update_global(|settings: &mut SettingsPageState, _cx| {
                settings.renderer_backend = SharedString::from(renderer_backend);
                settings.gpu_adapter_name =
                    SharedString::from(crate::config::settings::default_gpu_adapter_name());
                settings.gpu_adapter_options.clear();
                snapshot_from_state(settings)
            });
            super::tabs::refresh_gpu_adapters_for_backend(selected_renderer_backend, cx);
            spawn_persist_settings(snapshot, None, cx);
        },
    )
}

fn gpu_adapter_options(state: &SettingsPageState) -> Vec<SharedString> {
    let mut values = Vec::with_capacity(state.gpu_adapter_options.len() + 2);
    values.push(SharedString::from(
        crate::config::settings::default_gpu_adapter_name(),
    ));
    for adapter_name in &state.gpu_adapter_options {
        if adapter_name.as_ref().trim().is_empty()
            || values.iter().any(|value| {
                value
                    .as_ref()
                    .eq_ignore_ascii_case(adapter_name.as_ref().trim())
            })
        {
            continue;
        }
        values.push(adapter_name.clone());
    }
    let current = state.gpu_adapter_name.as_ref().trim();
    if !current.is_empty()
        && !current.eq_ignore_ascii_case("auto")
        && !values
            .iter()
            .any(|value| value.as_ref().eq_ignore_ascii_case(current))
    {
        values.push(SharedString::from(current.to_string()));
    }
    values
}

fn gpu_adapter_label(_i18n: &I18n, adapter_name: &SharedString) -> SharedString {
    if adapter_name.as_ref().eq_ignore_ascii_case("auto") {
        t!("LauncherSettings.gpu_adapter.auto")
    } else {
        adapter_name.clone()
    }
}

fn gpu_adapter_row(
    colors: &ThemeColors,
    i18n: &I18n,
    state: &SettingsPageState,
) -> impl IntoElement {
    let section = t!("Settings.tabs.launcher");
    let values = gpu_adapter_options(state);
    let current =
        crate::config::settings::normalize_gpu_adapter_name(state.gpu_adapter_name.as_ref());

    let options = values
        .iter()
        .map(|value| DropdownOption::from(gpu_adapter_label(i18n, value)))
        .collect::<Vec<_>>();
    let selected_index = values
        .iter()
        .position(|value| value.as_ref().eq_ignore_ascii_case(&current))
        .unwrap_or(0);
    let display = values
        .get(selected_index)
        .map(|value| gpu_adapter_label(i18n, value))
        .unwrap_or_else(|| t!("LauncherSettings.gpu_adapter.auto"));

    setting_dropdown_row(
        colors,
        section,
        t!("LauncherSettings.gpu_adapter"),
        t!("LauncherSettings.gpu_adapter_desc"),
        "settings-gpu-adapter",
        px(260.),
        display,
        options,
        selected_index,
        values.len() > 1,
        move |index, _window, cx| {
            let gpu_adapter_name = values
                .get(index)
                .cloned()
                .unwrap_or_else(|| SharedString::from("auto"))
                .to_string();
            let snapshot = cx.update_global(|settings: &mut SettingsPageState, _cx| {
                settings.gpu_adapter_name = SharedString::from(gpu_adapter_name);
                snapshot_from_state(settings)
            });
            spawn_persist_settings(snapshot, None, cx);
        },
    )
}

fn update_channel_dropdown(
    colors: &ThemeColors,
    _i18n: &I18n,
    state: &SettingsPageState,
) -> impl IntoElement {
    let options = vec![
        DropdownOption::from(t!("LauncherSettings.update_channel.stable")),
        DropdownOption::from(t!("LauncherSettings.update_channel.nightly")),
    ];

    let (label, selected_index) = if state.update_channel_nightly {
        (t!("LauncherSettings.update_channel.nightly"), 1usize)
    } else {
        (t!("LauncherSettings.update_channel.stable"), 0usize)
    };

    setting_select(
        "settings-update-channel-dropdown",
        colors,
        px(146.),
        label,
        options,
        selected_index,
        true,
        move |index, _window, cx| {
            let nightly = index == 1;
            let snapshot = cx.update_global(|settings: &mut SettingsPageState, _cx| {
                settings.update_channel_nightly = nightly;
                snapshot_from_state(settings)
            });
            spawn_persist_settings(snapshot, None, cx);
        },
    )
}
