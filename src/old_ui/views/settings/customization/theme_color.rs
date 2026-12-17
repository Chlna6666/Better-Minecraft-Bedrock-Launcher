use crate::old_ui::components::color_picker::{
    DEFAULT_THEME_COLOR_PRESETS, control, normalize_hex_color, popup,
};
use crate::old_ui::state::i18n::I18n;
use crate::old_ui::state::theme::ThemeState;
use crate::old_ui::theme::ThemeColors;
use crate::old_ui::views::settings::state::SettingsPageState;
use gpui::*;

use crate::old_ui::views::settings::common::{
    card, card_header, snapshot_from_state, spawn_persist_settings,
};

const COLOR_PICKER_ID: &str = "settings-theme-color-picker";
const THEME_COLOR_PERSIST_DEBOUNCE_MS: u64 = 260;

pub(super) fn render_theme_color_card(
    colors: &ThemeColors,
    _i18n: &I18n,
    state: &SettingsPageState,
) -> impl IntoElement {
    card(colors, "settings-theme-color").child(
        card_header(
            colors,
            t!("CustomizationSettings.theme_color"),
            t!("CustomizationSettings.theme_color_desc"),
        )
        .child(control(
            COLOR_PICKER_ID,
            colors,
            state.theme_color.as_ref(),
            state.theme_color_input.as_ref(),
            DEFAULT_THEME_COLOR_PRESETS,
            apply_theme_color,
        )),
    )
}

pub(in crate::old_ui::views::settings) fn render_theme_color_popup(
    colors: &ThemeColors,
    state: &SettingsPageState,
    viewport_height: Pixels,
) -> AnyElement {
    popup(
        COLOR_PICKER_ID,
        colors,
        state.theme_color.as_ref(),
        point(
            px(state.theme_color_picker_popup_anchor_x),
            px(state.theme_color_picker_popup_anchor_y),
        ),
        viewport_height,
        apply_theme_color,
    )
}

fn apply_theme_color(picked: &str, _window: &mut Window, cx: &mut App) {
    let normalized = normalize_hex_color(picked).unwrap_or_else(|| "#a0d9b6".to_string());
    let input = cx.update_global(|state: &mut SettingsPageState, _| {
        state.theme_color = SharedString::from(normalized.clone());
        state.theme_color_input.clone()
    });
    if let Some(input) = input {
        input.update(cx, |input, cx| {
            if input.value().as_ref() != normalized {
                input.set_text(normalized.as_str(), cx);
            }
        });
    }
    ThemeState::set_accent_hex(&normalized, cx);
    schedule_theme_color_persist(cx);
}

fn schedule_theme_color_persist(cx: &mut App) {
    let should_spawn = cx.update_global(|state: &mut SettingsPageState, _cx| {
        state.theme_color_persist_revision = state.theme_color_persist_revision.saturating_add(1);
        if state.theme_color_persist_task_running {
            false
        } else {
            state.theme_color_persist_task_running = true;
            true
        }
    });

    if !should_spawn {
        return;
    }

    cx.spawn(async move |cx| {
        let mut observed_revision = 0u64;
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(
                    THEME_COLOR_PERSIST_DEBOUNCE_MS,
                ))
                .await;

            let (latest_revision, snapshot) =
                match cx.read_global(|state: &SettingsPageState, _cx| {
                    (
                        state.theme_color_persist_revision,
                        snapshot_from_state(state),
                    )
                }) {
                    Ok(value) => value,
                    Err(_) => return,
                };

            if latest_revision != observed_revision {
                observed_revision = latest_revision;
                continue;
            }

            if cx
                .update({
                    let snapshot = snapshot.clone();
                    move |cx| {
                        spawn_persist_settings(snapshot.clone(), None, cx);
                    }
                })
                .is_err()
            {
                return;
            }

            let _ = cx.update_global(|state: &mut SettingsPageState, _cx| {
                state.theme_color_persist_task_running = false;
            });
            return;
        }
    })
    .detach();
}
