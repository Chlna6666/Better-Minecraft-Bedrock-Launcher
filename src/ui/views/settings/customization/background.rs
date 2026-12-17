use crate::ui::components::input::{Input, InputState};
use crate::ui::components::slider::Slider;
use crate::ui::components::{
    button, dialog, dropdown::DropdownOption, modal, scroll::ScrollableElement as _,
};
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::SettingsPageState;
use crate::utils::file_picker::pick_background_image_path;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::rc::Rc;
use tracing::warn;

use crate::ui::views::settings::common::{
    action_button, commit_background_preview, control_box, snapshot_from_state,
    spawn_persist_settings, value_box,
};

pub(in crate::ui::views::settings) fn render_background_dialog(
    colors: &ThemeColors,
    state: &SettingsPageState,
) -> AnyElement {
    let handle = modal::DismissHandle::new();
    let title_close = handle.clone();
    let done = handle.clone();
    let card = dialog::container(colors, px(472.))
        .child(dialog::title_bar(
            colors,
            t!("CustomizationSettings.custom_background"),
            move |cx| title_close.dismiss(cx),
        ))
        .child(
            div()
                .id("settings-background-dialog-scroll")
                .min_h(px(0.))
                .flex_shrink()
                .overflow_y_scrollbar()
                .child(render_background_fields(colors, state)),
        )
        .child(dialog::actions(
            colors,
            Empty,
            button::primary_button(
                &colors.system_actions(),
                "settings-background-done",
                t!("AgreementUi.done"),
            )
            .h(px(34.))
            .on_click(move |event, _, cx| {
                if event.standard_click() {
                    done.dismiss(cx);
                }
            }),
        ));
    modal::dismissible_layer(
        card,
        colors.backdrop,
        Rc::new(|cx| {
            cx.update_global(|settings: &mut SettingsPageState, cx| {
                settings.background_dialog_open = false;
                commit_background_preview(settings, cx);
            });
        }),
        modal::DismissOptions::default().clear_backdrop().with_handle(handle),
    )
}

fn render_background_fields(colors: &ThemeColors, state: &SettingsPageState) -> Div {
    let options = vec![
        DropdownOption::from(t!("CustomizationSettings.background_options.default")),
        DropdownOption::from(t!("CustomizationSettings.background_options.local")),
        DropdownOption::from(t!("CustomizationSettings.background_options.network")),
        DropdownOption::from(t!("Settings.no_background")),
    ];
    let selected_index = match state.background_option.as_ref() {
        "local" => 1,
        "network" => 2,
        "none" => 3,
        _ => 0,
    };
    let selected_label = options
        .get(selected_index)
        .map(|option| option.label.clone())
        .unwrap_or_else(|| t!("CustomizationSettings.background_options.default"));
    let is_local = state.background_option.as_ref() == "local";
    let is_network = state.background_option.as_ref() == "network";

    let refresh_label = if state.network_image_refreshing {
        t!("CustomizationSettings.refreshing")
    } else {
        t!("common.refresh")
    };
    v_stack()
        .w_full()
        .px(px(22.))
        .child(source_row(
            colors,
            t!("CustomizationSettings.custom_background"),
            t!("CustomizationSettings.custom_background_desc"),
            selected_label,
            options,
            selected_index,
        ))
        .when(is_local, |row| {
            row.child(local_picker_row(
                colors,
                t!("CustomizationSettings.local_image"),
                t!("CustomizationSettings.custom_background_desc"),
                state.local_image_path.clone(),
                t!("CustomizationSettings.no_file"),
                t!("CustomizationSettings.select_file"),
            ))
        })
        .when(is_network, |row| {
            row.child(network_input_row(
                colors,
                t!("CustomizationSettings.network_image"),
                t!("CustomizationSettings.custom_background_desc"),
                state.network_image_url_input.as_ref(),
                t!("CustomizationSettings.network_placeholder"),
                refresh_label,
                state.network_image_refreshing,
                !state.network_image_url.trim().is_empty(),
            ))
        })
        .when(is_local || is_network, |row| {
            row.child(effect_row(colors, state, ImageEffect::Opacity))
                .child(effect_row(colors, state, ImageEffect::Blur))
        })
}

fn source_row(
    colors: &ThemeColors,
    label: SharedString,
    desc: SharedString,
    selected_label: SharedString,
    options: Vec<DropdownOption>,
    selected_index: usize,
) -> Div {
    background_row(colors, label, desc, false).child(
        crate::ui::views::settings::rows::setting_select(
            "settings-background-option-dropdown",
            colors,
            px(132.),
            selected_label,
            options,
            selected_index,
            true,
            move |index, _window, cx| {
                let option = match index {
                    1 => "local",
                    2 => "network",
                    3 => "none",
                    _ => "default",
                };
                let snapshot = cx.update_global(|state: &mut SettingsPageState, cx| {
                    commit_background_preview(state, cx);
                    state.background_option = SharedString::from(option);
                    if option != "network" {
                        state.network_image_refreshing = false;
                        state.network_image_refresh_started_at = None;
                        state.network_image_refresh_target_url = SharedString::from("");
                    }
                    snapshot_from_state(state)
                });
                spawn_persist_settings(snapshot, None, cx);
            },
        ),
    )
}

// The dialog itself provides the horizontal gutter. Keep just the adjacent
// row dividers rather than adding another nested panel.
fn background_row(
    colors: &ThemeColors,
    label: SharedString,
    desc: SharedString,
    divided: bool,
) -> Div {
    crate::ui::views::settings::rows::form_row_with_divider(colors, divided)
        .px(px(0.))
        .min_h(px(52.))
        .py(px(10.))
        .child(crate::ui::views::settings::common::card_text(
            colors, label, desc,
        ))
}

#[derive(Clone, Copy)]
enum ImageEffect {
    Opacity,
    Blur,
}

impl ImageEffect {
    fn update(self, value: f32, commit: bool, cx: &mut App) {
        let state = cx.global::<SettingsPageState>();
        if !state.loaded {
            return;
        }
        let (next, current) = match self {
            Self::Opacity => (
                crate::config::settings::clamp_background_opacity(value.round() / 100.),
                state.background_opacity_preview,
            ),
            Self::Blur => (
                crate::config::settings::clamp_background_blur((value * 10.).round() / 10.),
                state.background_blur_preview,
            ),
        };
        if (current - next).abs() <= f32::EPSILON && !(commit && state.background_preview_changed()) {
            return;
        }
        cx.update_global(|state: &mut SettingsPageState, cx| {
            match self {
                Self::Opacity => state.background_opacity_preview = next,
                Self::Blur => state.background_blur_preview = next,
            }
            if commit {
                commit_background_preview(state, cx);
            }
        });
    }
}

fn effect_row(colors: &ThemeColors, state: &SettingsPageState, effect: ImageEffect) -> Div {
    let (id, label, desc, maximum, value, value_label) = match effect {
        ImageEffect::Opacity => (
            "settings-background-opacity-slider",
            t!("CustomizationSettings.background_opacity"),
            t!("CustomizationSettings.background_opacity_desc"),
            100.,
            state.background_opacity_preview * 100.,
            format!("{:.0}%", state.background_opacity_preview * 100.),
        ),
        ImageEffect::Blur => (
            "settings-background-blur-slider",
            t!("CustomizationSettings.background_blur"),
            t!("CustomizationSettings.background_blur_desc"),
            crate::config::settings::MAX_BACKGROUND_BLUR,
            state.background_blur_preview,
            format!("{:.1} px", state.background_blur_preview),
        ),
    };

    background_row(colors, label, desc, true).child(
        div()
            .flex_none()
            .max_w_full()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(10.))
            .child(
                Slider::new(id, colors, 0., maximum, value, move |next, cx| {
                    effect.update(next, false, cx);
                })
                .on_commit(move |next, cx| effect.update(next, true, cx))
                .width(px(148.)),
            )
            .child(
                div()
                    .w(px(64.))
                    .flex_none()
                    .text_right()
                    .text_color(colors.text_secondary)
                    .font_weight(FontWeight::NORMAL)
                    .child(SharedString::from(value_label)),
            ),
    )
}

fn local_picker_row(
    colors: &ThemeColors,
    label: SharedString,
    desc: SharedString,
    current_path: SharedString,
    placeholder: SharedString,
    button_label: SharedString,
) -> Div {
    let display = current_path
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .map(|name| SharedString::from(name.to_owned()))
        .unwrap_or(placeholder);

    background_row(colors, label, desc, true).child(
            div()
                .w(px(272.))
                .max_w_full()
                .min_w(px(0.))
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.))
                .child(value_box(colors, display, true, px(300.)))
                .child(
                    action_button(colors, button_label, true).flex_none()
                        .id("appearance-pick-background")
                        .tab_index(0)
                        .focus_visible(|s| s.underline().text_color(colors.accent_text))
                        .on_click(move |_, window, cx| {
                            window.defer(cx, |_window, cx| {
                                cx.spawn(async move |cx| {
                                    let settings_loaded = cx
                                        .read_global(|state: &SettingsPageState, _cx| {
                                            state.loaded
                                        })
                                        .unwrap_or(false);
                                    if !settings_loaded {
                                        warn!(
                                            "skip picking background image before settings page finishes loading"
                                        );
                                        return;
                                    }

                                    let selected =
                                        crate::tasks::runtime::blocking::run_io(
                                            pick_background_image_path,
                                        )
                                            .await;
                                    let path = match selected {
                                        Ok(Some(path)) => path,
                                        Ok(None) => return,
                                        Err(error) => {
                                            warn!("pick background image join error: {error}");
                                            return;
                                        }
                                    };

                                    if let Err(error) = cx.update_global(
                                        |state: &mut SettingsPageState, cx| {
                                            commit_background_preview(state, cx);
                                            state.local_image_path =
                                                SharedString::from(path.clone());
                                            state.background_option = SharedString::from("local");
                                            state.network_image_refreshing = false;
                                            state.network_image_refresh_started_at = None;
                                            state.network_image_refresh_target_url =
                                                SharedString::from("");
                                        },
                                    ) {
                                        warn!("update settings after pick file failed: {error:?}");
                                        return;
                                    }

                                    let persist_result =
                                        crate::tasks::runtime::blocking::run_io(move || {
                                        crate::config::settings::update(|cfg| {
                                            cfg.custom_style.local_image_path = path;
                                            cfg.custom_style.background_option =
                                                "local".to_string();
                                        })?;
                                        Ok::<(), std::io::Error>(())
                                    })
                                    .await;

                                    match persist_result {
                                        Err(error) => {
                                            warn!("persist picked file join error: {error}")
                                        }
                                        Ok(Err(error)) => {
                                            warn!("persist picked file failed: {error}")
                                        }
                                        Ok(Ok(())) => {}
                                    }
                                })
                                .detach();
                            });
                        }),
                ),
        )
}

fn network_input_row(
    colors: &ThemeColors,
    label: SharedString,
    desc: SharedString,
    input: Option<&Entity<InputState>>,
    placeholder: SharedString,
    refresh_label: SharedString,
    refresh_in_progress: bool,
    has_url: bool,
) -> Div {
    let can_refresh = has_url && !refresh_in_progress;
    let control: AnyElement = if let Some(input_state) = input {
        Input::new(input_state)
            .appearance(false)
            .bordered(false)
            .focus_bordered(false)
            .cleanable(true)
            .w_full()
            .h(px(30.))
            .px(px(4.))
            .text_size(px(13.))
            .into_any_element()
    } else {
        div()
            .w_full()
            .h(px(30.))
            .px(px(10.))
            .flex()
            .items_center()
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(colors.text_muted)
                    .child(placeholder),
            )
            .into_any_element()
    };

    background_row(colors, label, desc, true).child(
        div()
            .w(px(272.))
            .max_w_full()
            .min_w(px(0.))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.))
            .child(control_box(colors, true, px(320.), control))
            .child(action_button(
                colors,
                refresh_label,
                can_refresh,
            )
            .id("appearance-refresh-background")
            .flex_none()
            .when(can_refresh, |button| {
                button.tab_index(0).focus_visible(|s| s.underline().text_color(colors.accent_text))
            })
            .on_click(move |_, _window, cx| {
                cx.update_global(|state: &mut SettingsPageState, _cx| {
                    if state.network_image_refreshing || state.network_image_url.trim().is_empty() {
                        tracing::debug!(
                            "network background refresh click ignored: missing URL or already refreshing, target_url={}",
                            state.network_image_refresh_target_url
                        );
                        return;
                    }
                    state.background_option = SharedString::from("network");
                    state.network_image_refresh_nonce =
                        state.network_image_refresh_nonce.saturating_add(1);
                    state.network_image_refreshing = true;
                    state.network_image_refresh_started_at = Some(std::time::Instant::now());
                    state.network_image_refresh_target_url = state.network_image_url.clone();
                    tracing::info!(
                        "network background refresh started: nonce={}, target_url={}",
                        state.network_image_refresh_nonce,
                        state.network_image_refresh_target_url
                    );
                });
            })),
    )
}
