use crate::ui::components::toast::{self, ToastKind};
use crate::ui::components::{
    button::command,
    dropdown::DropdownOption,
    icon::themed_icon,
    tooltip::Tooltip,
};
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::common::{snapshot_from_state, spawn_persist_settings};
use crate::ui::views::settings::state::SettingsPageState;
use crate::utils::file_picker::pick_font_path;
use gpui::*;
use std::rc::Rc;
use tracing::warn;

pub(super) fn render_font_card(
    colors: &ThemeColors,
    i18n: &I18n,
    state: &SettingsPageState,
    system_font_names: &[String],
) -> impl IntoElement {
    let custom_option_label = custom_font_option_label(i18n, state);
    let font_names = dropdown_font_names(system_font_names, custom_option_label.as_ref());
    let selected_index = selected_font_index(&font_names, state);
    let selected_label = dropdown_label(&font_names, selected_index);
    let options = font_names
        .iter()
        .cloned()
        .map(|font| DropdownOption::from(SharedString::from(font)))
        .collect::<Vec<_>>();
    v_stack()
        .w_full()
        .child(system_font_row(
            colors,
            if selected_index == 0 {
                t!("Settings.default_font")
            } else {
                selected_label
            },
            options,
            selected_index,
            font_names,
            custom_option_label,
        ))
        .child(local_font_row(colors, local_font_display(i18n, state)))
}

fn local_font_row(colors: &ThemeColors, display: SharedString) -> Div {
    super::appearance_row(colors, false)
        .child(t!("CustomizationSettings.local_font"))
        .child(
            h_stack()
                .min_w(px(0.))
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.))
                .child(
                    Tooltip::new(display.clone()).attach(
                        div()
                            .id("appearance-local-font-selected")
                            .max_w(px(200.))
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(colors.text_secondary)
                            .child(display),
                    ),
                )
                .child(
                    command(colors, "appearance-pick-local-font", false)
                        .child(themed_icon(
                            lucide_gpui::icon!(upload),
                            15.,
                            colors.text_secondary,
                        ))
                        .child(t!("CustomizationSettings.select_font"))
                        .on_click(|_, window, cx| select_local_font(window, cx)),
                ),
        )
}

fn select_local_font(window: &mut Window, cx: &mut App) {
    window.defer(cx, |_window, cx| {
        cx.spawn(async move |cx| {
            if !cx
                .read_global(|state: &SettingsPageState, _| state.loaded)
                .unwrap_or(false)
            {
                return;
            }
            let path = match crate::tasks::runtime::blocking::run_io(pick_font_path).await {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(error) => {
                    warn!("pick font join error: {error}");
                    return;
                }
            };
            let read_path = path.clone();
            let family = match crate::tasks::runtime::blocking::run_io(move || {
                crate::utils::font_settings::read_local_font_family(&read_path)
            })
            .await
            {
                Ok(Ok(family)) => family,
                Ok(Err(error)) => {
                    toast::async_app::push(
                        cx,
                        ToastKind::Error,
                        t!(
                            "CustomizationSettings.font_read_failed",
                            error = format!("{error:#}")
                        ),
                    );
                    return;
                }
                Err(error) => {
                    warn!("read font join error: {error}");
                    return;
                }
            };
            let _ = cx.update(move |cx| {
                let snapshot = cx.update_global(|s: &mut SettingsPageState, _| {
                    s.font_source = SharedString::from(crate::config::settings::FONT_SOURCE_LOCAL);
                    s.local_font_path = SharedString::from(path);
                    s.local_font_family = SharedString::from(family);
                    snapshot_from_state(s)
                });
                persist_font_settings_and_apply(snapshot, cx);
            });
        })
        .detach();
    });
}

fn system_font_row(
    colors: &ThemeColors,
    selected_label: SharedString,
    options: Vec<DropdownOption>,
    selected_index: usize,
    font_names: Vec<String>,
    custom_option_label: SharedString,
) -> Div {
    super::appearance_row(colors, true)
        .child(t!("CustomizationSettings.font"))
        .child(
            super::super::rows::setting_select(
                "settings-system-font-dropdown",
                colors,
                if selected_index == 0 {
                    px(106.)
                } else {
                    px(230.)
                },
                selected_label,
                options,
                selected_index,
                true,
                move |index, window, cx| {
                    let Some(selected) = font_names.get(index) else {
                        return;
                    };
                    if selected == custom_option_label.as_ref() {
                        if cx
                            .global::<SettingsPageState>()
                            .local_font_path
                            .as_ref()
                            .trim()
                            .is_empty()
                        {
                            select_local_font(window, cx);
                            return;
                        }
                        let snapshot = cx.update_global(|s: &mut SettingsPageState, _| {
                            s.font_source =
                                SharedString::from(crate::config::settings::FONT_SOURCE_LOCAL);
                            snapshot_from_state(s)
                        });
                        persist_font_settings_and_apply(snapshot, cx);
                        return;
                    }
                    let snapshot = cx.update_global(|s: &mut SettingsPageState, _| {
                        if selected == &crate::utils::font_settings::default_app_font_display() {
                            s.font_source =
                                SharedString::from(crate::config::settings::FONT_SOURCE_DEFAULT);
                        } else {
                            s.font_source =
                                SharedString::from(crate::config::settings::FONT_SOURCE_SYSTEM);
                            s.system_font_family = SharedString::from(selected.clone());
                        }
                        snapshot_from_state(s)
                    });
                    persist_font_settings_and_apply(snapshot, cx);
                },
            ),
        )
}

fn persist_font_settings_and_apply(
    snapshot: crate::ui::views::settings::common::SettingsSnapshot,
    cx: &mut App,
) {
    let font_config = crate::utils::font_settings::resolve_config(
        &snapshot.font_source,
        &snapshot.local_font_path,
        &snapshot.local_font_family,
        &snapshot.system_font_family,
    );
    spawn_persist_settings(
        snapshot,
        Some(Rc::new(move |cx| {
            if let Err(error) = cx.set_default_font(font_config.clone()) {
                warn!("apply font selection failed: {error:#}");
            }
        })),
        cx,
    );
}

fn custom_font_option_label(_i18n: &I18n, state: &SettingsPageState) -> SharedString {
    let family = state.local_font_family.as_ref().trim();
    if family.is_empty() {
        t!("CustomizationSettings.local_font")
    } else {
        SharedString::from(format!(
            "{}({family})",
            t!("CustomizationSettings.local_font").as_ref()
        ))
    }
}

fn dropdown_font_names(system_font_names: &[String], custom_option_label: &str) -> Vec<String> {
    let mut fonts = system_font_names
        .iter()
        .filter_map(|font| non_empty(font))
        .collect::<Vec<_>>();

    fonts.sort_by_key(|font| font.to_ascii_lowercase());
    fonts.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    fonts.retain(|font| {
        !font.eq_ignore_ascii_case(&crate::utils::font_settings::default_app_font_display())
            && !font.eq_ignore_ascii_case(custom_option_label)
    });
    fonts.insert(0, custom_option_label.to_string());
    fonts.insert(0, crate::utils::font_settings::default_app_font_display());

    fonts
}

fn selected_font_index(font_names: &[String], state: &SettingsPageState) -> usize {
    match state.font_source.as_ref() {
        crate::config::settings::FONT_SOURCE_DEFAULT => return 0,
        crate::config::settings::FONT_SOURCE_LOCAL => {
            return 1.min(font_names.len().saturating_sub(1));
        }
        crate::config::settings::FONT_SOURCE_SYSTEM => {}
        _ => return 0,
    }

    let target = state.system_font_family.as_ref().trim();
    if target.is_empty() {
        return usize::MAX;
    }

    font_names
        .iter()
        .position(|font| font.eq_ignore_ascii_case(target))
        .unwrap_or(usize::MAX)
}

fn dropdown_label(font_names: &[String], selected_index: usize) -> SharedString {
    font_names
        .get(selected_index)
        .cloned()
        .map(SharedString::from)
        .unwrap_or_else(|| {
            SharedString::from(crate::utils::font_settings::default_app_font_display())
        })
}

fn local_font_display(_i18n: &I18n, state: &SettingsPageState) -> SharedString {
    let path = state.local_font_path.as_ref().trim();
    if path.is_empty() {
        return t!("CustomizationSettings.no_font");
    }

    let family = state.local_font_family.as_ref().trim();
    if family.is_empty() {
        SharedString::from(path.to_string())
    } else {
        SharedString::from(format!("{family} · {path}"))
    }
}

fn non_empty(value: impl AsRef<str>) -> Option<String> {
    let trimmed = value.as_ref().trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}
