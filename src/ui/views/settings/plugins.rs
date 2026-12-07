use crate::plugins::runtime::{PluginLogEntry, PluginStatus};
use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::icon::themed_icon;
use crate::ui::components::input::{Input, InputSize, InputState};
use crate::ui::components::markdown::{parse_document, render_document};
use crate::ui::components::plugin_tags;
use crate::ui::components::scroll::{ScrollableElement as _, Scrollbar};
use crate::ui::components::toast;
use crate::ui::components::toggle_switch::ToggleSwitch;
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::common::{action_button, card, control_box, value_box};
use crate::ui::views::settings::state::{
    PluginReadmeCacheKey, PluginResourceCacheKey, PluginSettingsSubTab, SettingsPageState,
    SettingsTab,
};
use bmcbl_plugin_runtime::LogLevel;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::warn;

#[derive(Clone)]
pub(in crate::ui::views) struct PluginSettingsModel {
    statuses: Vec<PluginStatus>,
    selected_id: Option<String>,
    readme: Option<Arc<crate::ui::components::markdown::Document>>,
    config_text: Option<String>,
    config_schema: Option<Arc<PluginConfigSchema>>,
    logs: Arc<[PluginLogEntry]>,
    locale: String,
    translations: BTreeMap<String, String>,
    is_dark: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct PluginConfigSchema {
    #[serde(default)]
    fields: Vec<PluginConfigField>,
}

#[derive(Clone, Debug, Deserialize)]
struct PluginConfigField {
    key: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    label_key: Option<String>,
    #[serde(default)]
    description: String,
    #[serde(default)]
    description_key: Option<String>,
    #[serde(rename = "type")]
    field_type: String,
    #[serde(default)]
    default: Option<toml::Value>,
    #[serde(default)]
    min: Option<f64>,
    #[serde(default)]
    max: Option<f64>,
    #[serde(default)]
    options: Vec<PluginConfigOption>,
    #[serde(default)]
    restart_required: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct PluginConfigOption {
    value: toml::Value,
    #[serde(default)]
    label: String,
    #[serde(default)]
    label_key: Option<String>,
}

impl PluginSettingsModel {
    pub(super) fn snapshot(
        cx: &App,
        state: &SettingsPageState,
        statuses: Vec<PluginStatus>,
        is_dark: bool,
    ) -> Self {
        if state.tab != SettingsTab::Plugins {
            return Self::empty();
        }
        let selected_id = selected_plugin_id(state, &statuses);
        let selected_status = selected_id
            .as_deref()
            .and_then(|plugin_id| statuses.iter().find(|status| status.id == plugin_id));
        let readme = selected_status.and_then(|status| {
            let key = PluginReadmeCacheKey {
                plugin_id: status.id.clone(),
                generation: status.generation,
                locale: state.plugin_cached_locale.to_string(),
            };
            state.plugin_readme_cache.get(&key).cloned().flatten()
        });
        let config_text = selected_status.and_then(|status| {
            let key = PluginResourceCacheKey {
                plugin_id: status.id.clone(),
                generation: status.generation,
            };
            state.plugin_config_cache.get(&key).cloned().flatten()
        });
        let config_schema = selected_status.and_then(|status| {
            let key = PluginResourceCacheKey {
                plugin_id: status.id.clone(),
                generation: status.generation,
            };
            state
                .plugin_config_schema_cache
                .get(&key)
                .cloned()
                .flatten()
        });
        let translations = if state.plugin_sub_tab == PluginSettingsSubTab::Config {
            selected_status
                .and_then(|status| {
                    config_schema.as_deref().map(|schema| {
                        localized_schema_keys(schema)
                            .into_iter()
                            .filter_map(|key| {
                                crate::plugins::runtime::translate_resource_locale(
                                    cx,
                                    &status.id,
                                    state.plugin_cached_locale.as_ref(),
                                    &key,
                                )
                                .map(|value| (key, value))
                            })
                            .collect()
                    })
                })
                .unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        let logs = if state.plugin_sub_tab == PluginSettingsSubTab::Logs {
            selected_id
                .as_deref()
                .map(|plugin_id| crate::plugins::runtime::plugin_log_snapshot(cx, plugin_id))
                .unwrap_or_else(|| Arc::from([]))
        } else {
            Arc::from([])
        };

        Self {
            statuses,
            selected_id,
            readme,
            config_text,
            config_schema,
            logs,
            locale: state.plugin_cached_locale.to_string(),
            translations,
            is_dark,
        }
    }

    fn empty() -> Self {
        Self {
            statuses: Vec::new(),
            selected_id: None,
            readme: None,
            config_text: None,
            config_schema: None,
            logs: Arc::from([]),
            locale: String::new(),
            translations: BTreeMap::new(),
            is_dark: false,
        }
    }
}

pub(super) fn ensure_plugin_resources<T: 'static>(
    window: &mut Window,
    cx: &mut Context<T>,
) -> Vec<PluginStatus> {
    if cx.global::<SettingsPageState>().tab != SettingsTab::Plugins {
        return Vec::new();
    }

    // Plugin manifest preparation is scheduled once by SettingsPageView after the tab transition
    // frame. Keep this render helper limited to snapshots and per-resource async cache fills.
    let snapshot = cx.global::<SettingsPageState>();
    let statuses = crate::plugins::runtime::statuses(cx);
    let locale = cx.global::<I18n>().locale().code().to_string();
    let selected_id = selected_plugin_id(snapshot, &statuses);
    let selected_status = selected_id
        .as_deref()
        .and_then(|plugin_id| statuses.iter().find(|status| status.id == plugin_id))
        .cloned();
    let registry_generation = statuses
        .iter()
        .map(|status| status.generation)
        .max()
        .unwrap_or(0);

    let manifest = selected_status.as_ref().and_then(|status| {
        crate::plugins::runtime::plugin_manifest_snapshot(cx, status.id.as_str())
    });
    let mut readme_load = None;
    let mut config_load = None;
    let mut schema_load = None;
    let mut reset_selected = false;

    if let Some(status) = selected_status.as_ref() {
        match snapshot.plugin_sub_tab {
            PluginSettingsSubTab::Readme => {
                let key = PluginReadmeCacheKey {
                    plugin_id: status.id.clone(),
                    generation: status.generation,
                    locale: locale.clone(),
                };
                if !snapshot.plugin_readme_cache.contains_key(&key)
                    && let Some(manifest) = manifest.clone()
                {
                    readme_load = Some((key, manifest, locale.clone()));
                }
            }
            PluginSettingsSubTab::Config => {
                let key = PluginResourceCacheKey {
                    plugin_id: status.id.clone(),
                    generation: status.generation,
                };
                if !snapshot.plugin_config_cache.contains_key(&key)
                    && let Some(manifest) = manifest.clone()
                {
                    config_load = Some((key.clone(), manifest));
                }
                if !snapshot.plugin_config_schema_cache.contains_key(&key)
                    && let Some(manifest) = manifest.clone()
                {
                    schema_load = Some((key, manifest));
                }
            }
            PluginSettingsSubTab::Permissions | PluginSettingsSubTab::Logs => {}
        }
        reset_selected = snapshot
            .selected_plugin_id
            .as_ref()
            .is_none_or(|plugin_id| plugin_id.as_ref() != status.id);
    }

    let stale_generation = snapshot.plugin_cached_generation != registry_generation;
    let stale_locale = snapshot.plugin_cached_locale.as_ref() != locale;
    let needs_update = reset_selected
        || stale_generation
        || stale_locale
        || readme_load.is_some()
        || config_load.is_some()
        || schema_load.is_some();

    if needs_update {
        cx.update_global(|state: &mut SettingsPageState, _cx| {
            if stale_generation {
                state.plugin_readme_cache.clear();
                state.plugin_config_cache.clear();
                state.plugin_config_schema_cache.clear();
                state.plugin_config_loaded_for = None;
                state.plugin_config_draft = SharedString::from("");
                state.plugin_config_inputs.clear();
                state.plugin_config_inputs_for = None;
            } else if stale_locale {
                state.plugin_readme_cache.clear();
            }

            state.plugin_cached_generation = registry_generation;
            state.plugin_cached_locale = SharedString::from(locale.clone());

            if reset_selected {
                state.selected_plugin_id = selected_status
                    .as_ref()
                    .map(|status| SharedString::from(status.id.clone()));
                state.plugin_detail_scroll = ScrollHandle::new();
                state.plugin_config_loaded_for = None;
                state.plugin_config_draft = SharedString::from("");
                state.plugin_config_inputs.clear();
                state.plugin_config_inputs_for = None;
            }

            // Reserve the cache key before the async work starts. Render can run again while the
            // read is in flight; the placeholder prevents spawning another identical disk task.
            if let Some((key, _, _)) = readme_load.as_ref() {
                state.plugin_readme_cache.entry(key.clone()).or_insert(None);
            }
            if let Some((key, _)) = config_load.as_ref() {
                state.plugin_config_cache.entry(key.clone()).or_insert(None);
            }
            if let Some((key, _)) = schema_load.as_ref() {
                state
                    .plugin_config_schema_cache
                    .entry(key.clone())
                    .or_insert(None);
            }
        });
    }

    if let Some((key, manifest, locale)) = readme_load {
        cx.spawn(async move |handle, cx| {
            let loaded = crate::tasks::runtime::blocking::run_io(move || {
                let text = manifest
                    .readme_path(Some(locale.as_str()))
                    .and_then(|path| std::fs::read_to_string(path).ok());
                text.map(|text| Arc::new(parse_document(&text)))
            })
            .await;

            handle.update(cx, move |_this, cx| {
                let document = loaded.ok().flatten();
                cx.update_global(|state: &mut SettingsPageState, _cx| {
                    state.plugin_readme_cache.insert(key, document);
                });
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    if let Some((key, manifest)) = config_load {
        cx.spawn(async move |handle, cx| {
            let loaded = crate::tasks::runtime::blocking::run_io(move || {
                crate::plugins::manifest::read_user_config(&manifest)
                    .ok()
                    .filter(|text| !text.is_empty())
            })
            .await;

            handle.update(cx, move |_this, cx| {
                let content = loaded.ok().flatten();
                cx.update_global(|state: &mut SettingsPageState, _cx| {
                    state.plugin_config_cache.insert(key, content);
                });
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    if let Some((key, manifest)) = schema_load {
        cx.spawn(async move |handle, cx| {
            let loaded = crate::tasks::runtime::blocking::run_io(move || {
                manifest
                    .config_schema_path()
                    .and_then(|path| std::fs::read_to_string(path).ok())
                    .and_then(|text| toml::from_str::<PluginConfigSchema>(&text).ok())
                    .map(Arc::new)
            })
            .await;

            handle.update(cx, move |_this, cx| {
                let schema = loaded.ok().flatten();
                cx.update_global(|state: &mut SettingsPageState, _cx| {
                    state.plugin_config_schema_cache.insert(key, schema);
                });
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    ensure_config_inputs_from_cache(window, cx, &statuses);
    statuses
}

fn ensure_config_inputs_from_cache<T: 'static>(
    window: &mut Window,
    cx: &mut Context<T>,
    statuses: &[PluginStatus],
) {
    let state = cx.global::<SettingsPageState>();
    if state.tab != SettingsTab::Plugins || state.plugin_sub_tab != PluginSettingsSubTab::Config {
        return;
    }
    let Some(plugin_id) = selected_plugin_id(state, &statuses) else {
        return;
    };
    let Some(status) = statuses.iter().find(|status| status.id == plugin_id) else {
        return;
    };
    let cache_key = PluginResourceCacheKey {
        plugin_id: plugin_id.clone(),
        generation: status.generation,
    };
    let Some(schema) = state
        .plugin_config_schema_cache
        .get(&cache_key)
        .cloned()
        .flatten()
    else {
        return;
    };
    let fields = schema
        .fields
        .iter()
        .filter(|field| is_text_config_field(field))
        .cloned()
        .collect::<Vec<_>>();
    let expected_keys = fields
        .iter()
        .map(|field| field.key.clone())
        .collect::<Vec<_>>();
    if plugin_config_inputs_match(state, &plugin_id, &expected_keys) {
        return;
    }

    let config_text = state
        .plugin_config_cache
        .get(&cache_key)
        .cloned()
        .flatten()
        .unwrap_or_default();
    let draft = current_config_draft(state, &plugin_id, &config_text);
    let values = draft
        .parse::<toml::Value>()
        .unwrap_or_else(|_| toml::Value::Table(Default::default()));

    cx.update_global(|state: &mut SettingsPageState, cx| {
        let stale_plugin = !state
            .plugin_config_inputs_for
            .as_ref()
            .is_some_and(|id| id.as_ref() == plugin_id.as_str());
        let stale_keys = state.plugin_config_inputs.len() != expected_keys.len()
            || expected_keys
                .iter()
                .any(|key| !state.plugin_config_inputs.contains_key(key));

        if stale_plugin || stale_keys {
            state.plugin_config_inputs.clear();
            state.plugin_config_inputs_for = Some(SharedString::from(plugin_id.clone()));
        }

        for field in &fields {
            if state.plugin_config_inputs.contains_key(&field.key) {
                continue;
            }

            let initial = config_value(&values, &field.key)
                .cloned()
                .or_else(|| field.default.clone())
                .unwrap_or_else(|| toml::Value::String(String::new()));
            let placeholder = SharedString::from(value_to_string(
                field
                    .default
                    .as_ref()
                    .unwrap_or(&toml::Value::String(String::new())),
            ));
            let initial = SharedString::from(value_to_string(&initial));
            let input = cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                if !placeholder.is_empty() {
                    input.set_placeholder(placeholder, cx);
                }
                if !initial.is_empty() {
                    input.set_value(initial, window, cx);
                }
                input
            });
            state.plugin_config_inputs.insert(field.key.clone(), input);
        }
    });
}

pub(super) fn render_plugins_tab(
    colors: &ThemeColors,
    i18n: &I18n,
    state: &SettingsPageState,
    model: &PluginSettingsModel,
    compact: bool,
) -> Div {
    let selected = model
        .selected_id
        .as_deref()
        .and_then(|id| model.statuses.iter().find(|status| status.id == id));

    div()
        .w_full()
        .h_full()
        .min_w(px(0.))
        .min_h(px(0.))
        .overflow_hidden()
        .flex()
        .when(compact, |this| this.flex_col())
        .items_stretch()
        .gap(px(12.))
        .child(plugin_list(
            colors,
            i18n,
            &model.statuses,
            model.selected_id.as_deref(),
            compact,
        ))
        .child(plugin_detail(colors, i18n, state, model, selected))
}

fn compact_status_pill(
    colors: &ThemeColors,
    text: impl Into<SharedString>,
    is_success: bool,
    is_warning: bool,
    is_disabled: bool,
) -> Div {
    let (bg_color, text_color) = if is_disabled {
        (
            Hsla {
                a: 0.08,
                ..colors.text_muted
            },
            colors.text_muted,
        )
    } else if is_success {
        (
            Hsla {
                a: 0.12,
                ..colors.stat_green_text
            },
            colors.stat_green_text,
        )
    } else if is_warning {
        (
            Hsla {
                a: 0.12,
                ..colors.danger
            },
            colors.danger,
        )
    } else {
        (
            Hsla {
                a: 0.10,
                ..colors.text_secondary
            },
            colors.text_secondary,
        )
    };

    div()
        .px(px(6.))
        .py(px(2.))
        .rounded(px(crate::ui::theme::tokens::radius::FULL))
        .bg(bg_color)
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(text_color)
        .child(text.into())
}

fn small_icon_button(
    colors: &ThemeColors,
    label: impl Into<SharedString>,
    icon_path: &'static str,
) -> Div {
    div()
        .h(px(26.))
        .px(px(8.))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(Hsla {
            a: 0.12,
            ..colors.border
        })
        .bg(Hsla {
            a: 0.35,
            ..colors.surface_hover
        })
        .hover(|this| {
            this.bg(Hsla {
                a: 0.60,
                ..colors.surface_hover
            })
        })
        .cursor_pointer()
        .flex()
        .items_center()
        .gap(px(4.))
        .child(themed_icon(icon_path, 12.0, colors.text_secondary))
        .child(
            div()
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.text_primary)
                .child(label.into()),
        )
}

fn plugin_list(
    colors: &ThemeColors,
    _i18n: &I18n,
    statuses: &[PluginStatus],
    selected_id: Option<&str>,
    compact: bool,
) -> Stateful<Div> {
    let list = card(colors, "settings-plugins-list")
        .when(compact, |this| this.w_full().h(px(190.)))
        .when(!compact, |this| this.w(px(250.)).h_full())
        .flex_shrink_0()
        .min_w(px(0.))
        .min_h(px(0.))
        .overflow_hidden()
        .p(px(10.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_primary)
                        .child(format!(
                            "{} ({})",
                            t!("PluginSettings.installed"),
                            statuses.len()
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            icon_only_button(colors, lucide_gpui::icon!(file_up), true)
                                .on_mouse_down(MouseButton::Left, |_event, window, cx| {
                                    import_plugin_package_from_picker(window, cx);
                                }),
                        )
                        .child(
                            icon_only_button(colors, lucide_gpui::icon!(refresh_cw), true)
                                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                                    crate::plugins::runtime::reload_plugins(cx);
                                }),
                        ),
                ),
        );

    if statuses.is_empty() {
        return list.child(
            div()
                .py(px(16.))
                .text_size(px(12.))
                .text_color(colors.text_secondary)
                .child(t!("PluginSettings.empty")),
        );
    }

    let mut items_container = div()
        .id("settings-plugin-items-scroll")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(4.));

    for status in statuses {
        let is_selected = selected_id == Some(status.id.as_str());
        let plugin_id = status.id.clone();
        let (status_text, is_success, is_warning, is_disabled) = if !status.enabled {
            (t!("PluginSettings.status.disabled"), false, false, true)
        } else if status.loaded {
            (t!("PluginSettings.status.loaded"), true, false, false)
        } else if status.healthy {
            (t!("PluginSettings.status.enabled"), true, false, false)
        } else {
            (t!("PluginSettings.status.failed"), false, true, false)
        };

        items_container = items_container.child(
            div()
                .id(SharedString::from(format!(
                    "settings-plugin-item-{}",
                    status.id
                )))
                // Preserve each row's height inside the scrolling flex column.
                .flex_shrink_0()
                .rounded(px(crate::ui::theme::tokens::radius::MD))
                .px(px(8.))
                .py(px(7.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .cursor_pointer()
                .bg(if is_selected {
                    Hsla {
                        a: 0.14,
                        ..colors.accent
                    }
                } else {
                    Hsla {
                        a: 0.0,
                        ..colors.surface
                    }
                })
                .hover(|this| {
                    this.bg(Hsla {
                        a: 0.08,
                        ..colors.accent
                    })
                })
                .on_mouse_down(MouseButton::Left, move |_event, _window, cx| {
                    cx.update_global(|state: &mut SettingsPageState, _cx| {
                        state.selected_plugin_id = Some(SharedString::from(plugin_id.clone()));
                        state.plugin_config_loaded_for = None;
                        state.plugin_config_draft = SharedString::from("");
                        state.plugin_config_inputs.clear();
                        state.plugin_config_inputs_for = None;
                        state.plugin_sub_tab = PluginSettingsSubTab::Readme;
                        state.plugin_detail_scroll = ScrollHandle::new();
                    });
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .min_w(px(0.))
                        .flex_1()
                        .child(plugin_icon(status, colors, px(22.)))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .min_w(px(0.))
                                .flex_1()
                                .w_full()
                                .child(
                                    div()
                                        .w_full()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.text_primary)
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(status.name.clone()),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .text_size(px(10.))
                                        .text_color(colors.text_muted)
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(format!("v{}", status.version)),
                                ),
                        ),
                )
                .child(
                    compact_status_pill(colors, status_text, is_success, is_warning, is_disabled)
                        .flex_shrink_0(),
                ),
        );
    }

    list.child(items_container)
}

fn plugin_detail(
    colors: &ThemeColors,
    i18n: &I18n,
    state: &SettingsPageState,
    model: &PluginSettingsModel,
    selected: Option<&PluginStatus>,
) -> Stateful<Div> {
    let Some(status) = selected else {
        return card(colors, "settings-plugin-detail")
            .flex_1()
            .p(px(16.))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(colors.text_secondary)
                    .child(t!("PluginSettings.empty")),
            );
    };

    let scroll = &state.plugin_detail_scroll;
    let body = match state.plugin_sub_tab {
        PluginSettingsSubTab::Readme => plugin_readme_panel(colors, i18n, model),
        PluginSettingsSubTab::Permissions => plugin_permissions_panel(colors, status),
        PluginSettingsSubTab::Config => plugin_config_panel(colors, i18n, state, model, status),
        PluginSettingsSubTab::Logs => plugin_logs_panel(colors, i18n, model),
    };
    let content = div()
        .min_w(px(0.))
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(plugin_header_card(colors, i18n, status))
        .child(plugin_sub_tabs(
            colors,
            i18n,
            &status.id,
            state.plugin_sub_tab,
        ))
        .child(body);
    card(colors, "settings-plugin-detail")
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .overflow_hidden()
        .flex()
        .child(
            div()
                .id("settings-plugin-detail-scroll")
                .flex_1()
                .min_w(px(0.))
                .min_h(px(0.))
                .overflow_y_scroll()
                .track_scroll(scroll)
                .child(content),
        )
        .child(Scrollbar::new("settings-plugin-detail-scrollbar", scroll, colors))
}

fn plugin_header_card(colors: &ThemeColors, _i18n: &I18n, status: &PluginStatus) -> Div {
    let plugin_id = status.id.clone();
    let enabled = status.enabled;
    let reload_id = status.id.clone();
    let uninstall_id = status.id.clone();
    let diagnostics_id = status.id.clone();

    let authors = if status.authors.is_empty() {
        t!("PluginSettings.unknown").to_string()
    } else {
        status.authors.join(", ")
    };

    div()
        .w_full()
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .bg(Hsla {
            a: 0.35,
            ..colors.surface_hover
        })
        .border_1()
        .border_color(Hsla {
            a: 0.22,
            ..colors.border
        })
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(12.))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .gap(px(12.))
                        .min_w(px(0.))
                        .child(plugin_icon(status, colors, px(36.)))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .min_w(px(0.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .text_size(px(16.))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(colors.text_primary)
                                                .child(status.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .px(px(6.))
                                                .py(px(1.))
                                                .rounded(px(crate::ui::theme::tokens::radius::FULL))
                                                .bg(Hsla {
                                                    a: 0.12,
                                                    ..colors.text_muted
                                                })
                                                .text_size(px(10.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(colors.text_secondary)
                                                .child(format!("v{}", status.version)),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(colors.text_muted)
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(format!("{} · by {}", status.id, authors)),
                                ),
                        ),
                )
                .child(
                    div().flex().items_center().gap(px(8.)).child(
                        action_button(
                            colors,
                            if enabled {
                                t!("PluginSettings.action.disable")
                            } else {
                                t!("PluginSettings.action.enable")
                            },
                            true,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            move |_event, _window, cx| {
                                let success_message = if enabled {
                                    t!("PluginSettings.toast.disabled")
                                } else {
                                    t!("PluginSettings.toast.enabled")
                                };
                                crate::plugins::runtime::set_plugin_enabled(
                                    cx,
                                    plugin_id.clone(),
                                    !enabled,
                                    move |cx, result| match result {
                                        Ok(()) => {
                                            toast::success(cx, success_message);
                                        }
                                        Err(error) => {
                                            toast::error(
                                                cx,
                                                t!("PluginSettings.toast.action_failed", error = error.to_string()),
                                            );
                                        }
                                    },
                                );
                            },
                        ),
                    ),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w(px(0.))
                        .items_center()
                        .children(plugin_tags::render(colors, &status.tags)),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            small_icon_button(colors, t!("PluginSettings.action.reload"), lucide_gpui::icon!(refresh_cw))
                                .on_mouse_down(MouseButton::Left, move |_event, _window, cx| {
                                    match crate::plugins::runtime::reload_plugin(
                                        cx,
                                        reload_id.clone(),
                                    ) {
                                        Ok(()) => {
                                            toast::success(
                                                cx,
                                                t!("PluginSettings.toast.reload_scheduled"),
                                            );
                                        }
                                        Err(error) => {
                                            toast::error(
                                                cx,
                                                t!("PluginSettings.toast.reload_failed", error = error.to_string()),
                                            );
                                        }
                                    }
                                }),
                        )
                        .child(
                            small_icon_button(colors, t!("PluginSettings.action.diagnostics"), lucide_gpui::icon!(activity))
                                .on_mouse_down(MouseButton::Left, move |_event, _window, cx| {
                                    match crate::plugins::runtime::export_plugin_diagnostics(
                                        cx,
                                        &diagnostics_id,
                                    ) {
                                        Ok(report) => {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                report,
                                            ));
                                            toast::success(
                                                cx,
                                                t!("PluginSettings.toast.diagnostics_copied"),
                                            );
                                        }
                                        Err(error) => {
                                            toast::error(
                                                cx,
                                                t!(
                                                    "PluginSettings.toast.export_diagnostics_failed",
                                                    error = error.to_string()
                                                ),
                                            );
                                        }
                                    }
                                }),
                        )
                        .child(
                            small_icon_button(colors, t!("PluginSettings.action.uninstall"), lucide_gpui::icon!(trash_2))
                                .on_mouse_down(MouseButton::Left, move |_event, _window, cx| {
                                    match crate::plugins::runtime::start_uninstall_plugin_task(
                                        cx,
                                        uninstall_id.clone(),
                                    ) {
                                        Ok(task_id) => observe_plugin_task(
                                            cx,
                                            task_id,
                                            t!("PluginSettings.toast.uninstalled"),
                                            t!("PluginSettings.toast.uninstall_failed"),
                                            PluginTaskSelection::Clear,
                                            None,
                                        ),
                                        Err(error) => {
                                            toast::error(
                                                cx,
                                                t!("PluginSettings.toast.uninstall_failed_detail", error = error.to_string()),
                                            );
                                        }
                                    }
                                }),
                        ),
                ),
        )
        .when_some(status.error.clone(), |this, error| {
            this.child(
                div()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(crate::ui::theme::tokens::radius::SM))
                    .bg(Hsla {
                        a: 0.10,
                        ..colors.danger
                    })
                    .text_size(px(12.))
                    .text_color(colors.danger)
                    .child(t!("PluginSettings.error_detail", error = error.to_string())),
            )
        })
}

fn plugin_sub_tabs(
    colors: &ThemeColors,
    _i18n: &I18n,
    plugin_id: &str,
    active: PluginSettingsSubTab,
) -> impl IntoElement {
    let button = |label: SharedString, tab: PluginSettingsSubTab| {
        let is_active = active == tab;
        let plugin_id = plugin_id.to_string();
        div()
            .h(px(28.))
            .px(px(12.))
            .rounded(px(crate::ui::theme::tokens::radius::SM))
            .cursor_pointer()
            .bg(if is_active {
                colors.surface_hover
            } else {
                Hsla {
                    a: 0.0,
                    ..colors.surface
                }
            })
            .text_size(px(12.))
            .font_weight(if is_active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(if is_active {
                colors.text_primary
            } else {
                colors.text_secondary
            })
            .flex()
            .items_center()
            .child(label)
            .on_mouse_down(MouseButton::Left, move |_event, _window, cx| {
                cx.update_global(|state: &mut SettingsPageState, _cx| {
                    state.selected_plugin_id = Some(SharedString::from(plugin_id.clone()));
                    if state.plugin_sub_tab != tab {
                        state.plugin_sub_tab = tab;
                        state.plugin_detail_scroll = ScrollHandle::new();
                    }
                });
            })
    };

    div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .overflow_x_scrollbar()
        .scrollbar_width(px(0.))
        .gap(px(4.))
        .p(px(3.))
        .rounded(px(crate::ui::theme::tokens::radius::MD))
        .bg(Hsla {
            a: 0.25,
            ..colors.surface_hover
        })
        .child(button(
            t!("PluginSettings.readme"),
            PluginSettingsSubTab::Readme,
        ))
        .child(button(
            SharedString::from("Permissions"),
            PluginSettingsSubTab::Permissions,
        ))
        .child(button(
            t!("PluginSettings.config"),
            PluginSettingsSubTab::Config,
        ))
        .child(button(
            t!("PluginSettings.logs"),
            PluginSettingsSubTab::Logs,
        ))
}

fn plugin_readme_panel(
    colors: &ThemeColors,
    _i18n: &I18n,
    model: &PluginSettingsModel,
) -> AnyElement {
    let Some(document) = model.readme.as_ref() else {
        return empty_panel(colors, t!("PluginSettings.readme_empty"));
    };
    div()
        .w_full()
        .p(px(2.))
        .child(render_document(document.as_ref(), colors, model.is_dark))
        .into_any_element()
}

fn plugin_permissions_panel(colors: &ThemeColors, status: &PluginStatus) -> AnyElement {
    let permission_rows = [
        (
            "Network",
            if status.permissions.network_allow.is_empty() {
                "none".to_string()
            } else {
                status.permissions.network_allow.join("\n")
            },
        ),
        (
            "Resources",
            if status.permissions.resource_allow.is_empty() {
                "none".to_string()
            } else {
                status.permissions.resource_allow.join("\n")
            },
        ),
        (
            "External URLs",
            if status.permissions.external_allow.is_empty() {
                "none".to_string()
            } else {
                status.permissions.external_allow.join("\n")
            },
        ),
    ];
    let limit_rows = [
        (
            "HTTP body",
            format!("{} bytes", status.limits.max_http_bytes),
        ),
        (
            "Resource read",
            format!("{} bytes", status.limits.max_resource_bytes),
        ),
        (
            "KV storage",
            format!("{} bytes", status.limits.max_storage_bytes),
        ),
    ];

    let mut panel = div().w_full().flex().flex_col().gap(px(10.));
    if !status.capabilities.is_empty() {
        panel = panel.child(plugin_info_row(
            colors,
            "Capabilities",
            status.capabilities.join(" · "),
        ));
    }
    for (label, value) in permission_rows {
        panel = panel.child(plugin_info_row(colors, label, value));
    }
    panel = panel.child(div().h(px(1.)).w_full().bg(Hsla {
        a: 0.16,
        ..colors.border
    }));
    for (label, value) in limit_rows {
        panel = panel.child(plugin_info_row(colors, label, value));
    }
    let plugin_root = crate::plugins::paths::PluginRoot::at(
        status.root_dir.clone(),
        &status.id,
    )
    .ok();
    panel
        .child(plugin_info_row(colors, "Native components", "Approved native libraries run inside the BMCBL process with its permissions.".into()))
        .child(small_icon_button(colors, "Approve native library", lucide_gpui::icon!(shield))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                let Some(root) = plugin_root.clone() else { return; };
                use crate::utils::file_picker;
                let Some(selection) = file_picker::prompt_for_file(Some(window), "Choose a native library you trust", &[std::env::consts::DLL_EXTENSION], cx) else { return; };
                cx.spawn(async move |cx| {
                    let source = match selection.await {
                        Ok(Some(path)) => path,
                        Ok(None) => return Ok(()),
                        Err(error) => {
                            cx.update(|cx| file_picker::report_failure(cx, error))?;
                            return Ok(());
                        }
                    };
                    let outcome = crate::tasks::runtime::blocking::run_io(move || {
                        crate::plugins::native::approve_component(&root, &source)
                    }).await;
                    cx.update(|cx| match outcome {
                        Ok(Ok(sha)) => toast::success(cx, SharedString::from(format!("Approved native SHA-256 {sha}"))),
                        Ok(Err(error)) => toast::error(cx, SharedString::from(error.message)),
                        Err(error) => toast::error(cx, SharedString::from(error)),
                    })?;
                    Ok::<(), anyhow::Error>(())
                }).detach();
            }))
        .into_any_element()
}

fn plugin_info_row(colors: &ThemeColors, label: &str, value: String) -> Div {
    div()
        .w_full()
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(Hsla {
            a: 0.16,
            ..colors.border
        })
        .bg(Hsla {
            a: 0.50,
            ..colors.settings_field_bg
        })
        .px(px(12.))
        .py(px(10.))
        .flex()
        .items_start()
        .justify_between()
        .gap(px(14.))
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_primary)
                .child(SharedString::from(label.to_string())),
        )
        .child(
            div()
                .max_w(px(520.))
                .text_size(px(11.))
                .line_height(px(17.))
                .text_color(colors.text_secondary)
                .child(value),
        )
}

fn plugin_config_panel(
    colors: &ThemeColors,
    i18n: &I18n,
    state: &SettingsPageState,
    model: &PluginSettingsModel,
    status: &PluginStatus,
) -> AnyElement {
    let config_text = model.config_text.clone().unwrap_or_default();
    let draft = current_config_draft(state, &status.id, &config_text);
    let schema = model.config_schema.as_deref();

    let save_draft = draft.clone();
    let editable_fields = schema
        .map(|schema| {
            schema
                .fields
                .iter()
                .filter(|field| is_text_config_field(field))
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let plugin_id = status.id.clone();
    let generation = status.generation;
    let save_success_message = t!("PluginSettings.config_saved");
    let save_failed_message = t!("PluginSettings.config_save_failed");
    let mut panel =
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().flex().justify_end().child(
                action_button(colors, t!("PluginSettings.save"), true).on_mouse_down(
                    MouseButton::Left,
                    move |_event, _window, cx| {
                        let content =
                            config_draft_with_inputs(cx, &plugin_id, &save_draft, &editable_fields);
                        let plugin_id_for_completion = plugin_id.clone();
                        let save_success_message = save_success_message.clone();
                        let save_failed_message = save_failed_message.clone();
                        crate::plugins::runtime::save_plugin_config(
                            cx,
                            plugin_id.clone(),
                            content.clone(),
                            move |cx, result| match result {
                                Ok(()) => {
                                    cx.update_global(|state: &mut SettingsPageState, _cx| {
                                        let key = PluginResourceCacheKey {
                                            plugin_id: plugin_id_for_completion.clone(),
                                            generation,
                                        };
                                        state
                                            .plugin_config_cache
                                            .insert(key, Some(content.clone()));
                                        state.plugin_config_loaded_for = Some(SharedString::from(
                                            plugin_id_for_completion.clone(),
                                        ));
                                        state.plugin_config_draft =
                                            SharedString::from(content.clone());
                                        state.plugin_config_inputs.clear();
                                        state.plugin_config_inputs_for = None;
                                    });
                                    toast::success(cx, save_success_message.clone());
                                }
                                Err(error) => {
                                    toast::error(
                                        cx,
                                        SharedString::from(format!(
                                            "{}: {error}",
                                            save_failed_message
                                        )),
                                    );
                                }
                            },
                        );
                    },
                ),
            ));

    if let Some(schema) = schema {
        let values = draft
            .parse::<toml::Value>()
            .unwrap_or_else(|_| toml::Value::Table(Default::default()));
        for field in &schema.fields {
            panel = panel.child(render_config_field(
                colors,
                i18n,
                state,
                &status.id,
                &model.locale,
                &model.translations,
                field,
                &values,
                &draft,
            ));
        }
    } else if draft.is_empty() {
        panel = panel.child(empty_panel(colors, t!("PluginSettings.config_empty")));
    } else {
        panel = panel.child(raw_config_panel(colors, i18n, &draft));
    }

    panel.into_any_element()
}

fn render_config_field(
    colors: &ThemeColors,
    i18n: &I18n,
    state: &SettingsPageState,
    plugin_id: &str,
    locale: &str,
    translations: &BTreeMap<String, String>,
    field: &PluginConfigField,
    values: &toml::Value,
    fallback_draft: &str,
) -> AnyElement {
    let current_value = config_value(values, &field.key)
        .cloned()
        .or_else(|| field.default.clone())
        .unwrap_or_else(|| toml::Value::String(String::new()));
    let label = localized_field_label(translations, field);
    let description = localized_field_description(translations, i18n, field);

    div()
        .w_full()
        .px(px(12.))
        .py(px(11.))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(Hsla {
            a: 0.16,
            ..colors.border
        })
        .bg(Hsla {
            a: 0.50,
            ..colors.settings_field_bg
        })
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .child(
            div()
                .min_w(px(0.))
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_primary)
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(17.))
                        .text_color(colors.text_secondary)
                        .child(description),
                ),
        )
        .child(match field.field_type.as_str() {
            "bool" => render_bool_control(colors, plugin_id, field, &current_value, fallback_draft),
            "select" => render_select_control(
                colors,
                plugin_id,
                locale,
                translations,
                field,
                &current_value,
                fallback_draft,
            ),
            "string" | "integer" | "float" => {
                render_input_control(colors, field, state.plugin_config_inputs.get(&field.key))
            }
            _ => render_value_control(colors, field, &current_value),
        })
        .into_any_element()
}

fn render_bool_control(
    colors: &ThemeColors,
    plugin_id: &str,
    field: &PluginConfigField,
    current_value: &toml::Value,
    fallback_draft: &str,
) -> AnyElement {
    let enabled = current_value.as_bool().unwrap_or(false);
    let key = field.key.clone();
    let plugin_id = plugin_id.to_string();
    let fallback_draft = fallback_draft.to_string();
    div()
        .w(px(260.))
        .flex()
        .justify_end()
        .child(ToggleSwitch::new(
            SharedString::from(format!("plugin-config-bool-{}-{key}", plugin_id)),
            colors,
            enabled,
            move |cx| {
                update_config_draft(
                    cx,
                    &plugin_id,
                    &key,
                    toml::Value::Boolean(!enabled),
                    &fallback_draft,
                );
            },
        ))
        .into_any_element()
}

fn render_select_control(
    colors: &ThemeColors,
    plugin_id: &str,
    _locale: &str,
    translations: &BTreeMap<String, String>,
    field: &PluginConfigField,
    value: &toml::Value,
    fallback_draft: &str,
) -> AnyElement {
    let options = field
        .options
        .iter()
        .map(|option| {
            DropdownOption::from(SharedString::from(localized_option_label(
                translations,
                option,
            )))
        })
        .collect::<Vec<_>>();
    let selected_index = field
        .options
        .iter()
        .position(|option| option.value == *value)
        .unwrap_or(0);
    let display = field
        .options
        .get(selected_index)
        .map(|option| SharedString::from(localized_option_label(translations, option)))
        .unwrap_or_else(|| SharedString::from(""));
    let key = field.key.clone();
    let plugin_id = plugin_id.to_string();
    let fallback_draft = fallback_draft.to_string();
    let values = field
        .options
        .iter()
        .map(|option| option.value.clone())
        .collect::<Vec<_>>();
    Dropdown::new(
        SharedString::from(format!("plugin-config-select-{}-{key}", plugin_id)),
        colors,
        px(260.),
        display,
        options,
        selected_index,
        !values.is_empty(),
        move |index, _window, cx| {
            if let Some(value) = values.get(index).cloned() {
                update_config_draft(cx, &plugin_id, &key, value, &fallback_draft);
            }
        },
    )
    .into_any_element()
}

fn render_value_control(
    colors: &ThemeColors,
    field: &PluginConfigField,
    value: &toml::Value,
) -> AnyElement {
    let mut display = value_to_string(value);
    if let Some(min) = field.min {
        display.push_str(&format!("  min {min}"));
    }
    if let Some(max) = field.max {
        display.push_str(&format!("  max {max}"));
    }
    value_box(colors, SharedString::from(display), false, px(260.)).into_any_element()
}

fn render_input_control(
    colors: &ThemeColors,
    field: &PluginConfigField,
    input: Option<&Entity<InputState>>,
) -> AnyElement {
    let control: AnyElement = if let Some(input) = input {
        Input::new(input)
            .appearance(false)
            .bordered(false)
            .focus_bordered(false)
            .cleanable(true)
            .with_size(InputSize::Small)
            .w_full()
            .h(px(30.))
            .px(px(4.))
            .text_size(px(12.))
            .into_any_element()
    } else {
        let display = field
            .default
            .as_ref()
            .map(value_to_string)
            .unwrap_or_default();
        div()
            .w_full()
            .h(px(30.))
            .px(px(4.))
            .flex()
            .items_center()
            .text_size(px(12.))
            .text_color(colors.text_muted)
            .child(display)
            .into_any_element()
    };

    control_box(colors, true, px(260.), control).into_any_element()
}

fn raw_config_panel(colors: &ThemeColors, _i18n: &I18n, content: &str) -> AnyElement {
    div()
        .w_full()
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(Hsla {
            a: 0.22,
            ..colors.border
        })
        .bg(colors.settings_field_bg)
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_primary)
                .child(t!("PluginSettings.raw_config")),
        )
        .child(
            div()
                .text_size(px(11.))
                .line_height(px(18.))
                .text_color(colors.text_secondary)
                .child(content.to_string()),
        )
        .into_any_element()
}

fn plugin_logs_panel(
    colors: &ThemeColors,
    _i18n: &I18n,
    model: &PluginSettingsModel,
) -> AnyElement {
    if model.logs.is_empty() {
        return empty_panel(colors, t!("PluginSettings.logs_empty"));
    }
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .children(model.logs.iter().cloned().map(|entry| {
            div()
                .w_full()
                .rounded(px(crate::ui::theme::tokens::radius::MD))
                .px(px(10.))
                .py(px(7.))
                .bg(Hsla {
                    a: 0.52,
                    ..colors.settings_field_bg
                })
                .flex()
                .flex_col()
                .gap(px(4.))
                .text_size(px(11.))
                .child(div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div()
                        .text_color(colors.text_muted)
                        .child(SharedString::from(entry.timestamp.with_timezone(&chrono::Local)
                            .format("%H:%M:%S%.3f").to_string())))
                    .child(div()
                        .text_color(log_level_color(colors, entry.level))
                        .child(match entry.level {
                            LogLevel::Debug => "DEBUG",
                            LogLevel::Info => "INFO",
                            LogLevel::Warn => "WARN",
                            LogLevel::Error => "ERROR",
                        })))
                .child(div()
                    .text_color(log_level_color(colors, entry.level))
                    .child(entry.message))
                .into_any_element()
        }))
        .into_any_element()
}

fn empty_panel(colors: &ThemeColors, message: SharedString) -> AnyElement {
    div()
        .w_full()
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(Hsla {
            a: 0.22,
            ..colors.border
        })
        .p(px(16.))
        .text_size(px(13.))
        .text_color(colors.text_secondary)
        .child(message)
        .into_any_element()
}

fn plugin_icon(status: &PluginStatus, colors: &ThemeColors, size: Pixels) -> AnyElement {
    let image = status.icon_path.as_deref().map(img);
    crate::ui::components::plugin_icon::render(colors, size, image)
}

fn icon_only_button(colors: &ThemeColors, icon_path: &'static str, enabled: bool) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!("icon-only-btn-{icon_path}")))
        .w(px(28.))
        .h(px(28.))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(Hsla {
            a: 0.12,
            ..colors.border
        })
        .bg(Hsla {
            a: 0.35,
            ..colors.surface_hover
        })
        .hover(|this| {
            if enabled {
                this.bg(Hsla {
                    a: 0.60,
                    ..colors.surface_hover
                })
            } else {
                this
            }
        })
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .child(themed_icon(icon_path, 14.0, colors.text_secondary))
}

#[derive(Clone, Copy)]
enum PluginTaskSelection {
    Clear,
    Keep,
}

fn observe_plugin_task(
    cx: &mut App,
    task_id: String,
    success_message: SharedString,
    failed_message: SharedString,
    selection_after_success: PluginTaskSelection,
    source_for_log: Option<PathBuf>,
) {
    let wait_task_id = task_id.clone();
    let terminal = gpui_tokio::Tokio::spawn_result(cx, async move {
        crate::tasks::task_manager::wait_for_task(&wait_task_id)
            .await
            .map_err(anyhow::Error::msg)
    });
    cx.spawn(async move |cx| {
        let snapshot = terminal.await;
        cx.update(|cx| match snapshot {
            Ok(snapshot) if snapshot.status.as_ref() == "completed" => {
                crate::plugins::runtime::reload_plugins(cx);
                if matches!(selection_after_success, PluginTaskSelection::Clear) {
                    cx.update_global(|state: &mut SettingsPageState, _cx| {
                        state.selected_plugin_id = None;
                    });
                }
                toast::success(cx, success_message);
            }
            Ok(snapshot) => {
                let message = snapshot
                    .message
                    .as_deref()
                    .unwrap_or(snapshot.status.as_ref());
                if let Some(path) = source_for_log.as_ref() {
                    warn!(
                        task_id = %task_id,
                        path = %path.display(),
                        error = %message,
                        "plugin task failed"
                    );
                }
                toast::error(
                    cx,
                    SharedString::from(format!("{}: {message}", failed_message)),
                );
            }
            Err(error) => {
                toast::error(
                    cx,
                    SharedString::from(format!("{}: {error}", failed_message)),
                );
            }
        })?;
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn import_plugin_package_from_picker(window: &Window, cx: &mut App) {
    use crate::utils::file_picker;
    let Some(selection) =
        file_picker::prompt_for_file(Some(window), "BMCBL Plugin", &["bmcblx"], cx)
    else {
        return;
    };
    cx.spawn(async move |cx| {
        let result = selection.await;
        cx.update(|cx| match result {
            Ok(Some(path)) => import_plugin_package(cx, path),
            Ok(None) => {}
            Err(error) => file_picker::report_failure(cx, error),
        })?;
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn import_plugin_package(cx: &mut App, source: PathBuf) {
    let (success_message, failed_message) = cx.read_global(|_i18n: &I18n, _cx| {
        (
            t!("PluginSettings.import_success"),
            t!("PluginSettings.import_failed"),
        )
    });
    let source_for_log = source.clone();
    match crate::plugins::runtime::start_import_plugin_task(cx, source) {
        Ok(task_id) => observe_plugin_task(
            cx,
            task_id,
            success_message,
            failed_message,
            PluginTaskSelection::Keep,
            Some(source_for_log),
        ),
        Err(error) => {
            warn!(
                error = ?error,
                path = %source_for_log.display(),
                "plugin import task submission failed"
            );
            toast::error(
                cx,
                SharedString::from(format!("{}: {error}", failed_message)),
            );
        }
    }
}

fn selected_plugin_id(state: &SettingsPageState, statuses: &[PluginStatus]) -> Option<String> {
    state
        .selected_plugin_id
        .as_ref()
        .map(ToString::to_string)
        .filter(|plugin_id| statuses.iter().any(|status| status.id == *plugin_id))
        .or_else(|| statuses.first().map(|status| status.id.clone()))
}

fn current_config_draft(state: &SettingsPageState, plugin_id: &str, config_text: &str) -> String {
    if state
        .plugin_config_loaded_for
        .as_ref()
        .is_some_and(|id| id.as_ref() == plugin_id)
    {
        state.plugin_config_draft.to_string()
    } else {
        config_text.to_string()
    }
}

fn update_config_draft(
    cx: &mut App,
    plugin_id: &str,
    key: &str,
    value: toml::Value,
    fallback_draft: &str,
) {
    let mut document = cx
        .read_global(|state: &SettingsPageState, _cx| {
            if state
                .plugin_config_loaded_for
                .as_ref()
                .is_some_and(|id| id.as_ref() == plugin_id)
            {
                state.plugin_config_draft.to_string()
            } else {
                fallback_draft.to_string()
            }
        })
        .parse::<toml::Table>()
        .unwrap_or_default();
    set_config_value(&mut document, key, value);
    cx.update_global(|state: &mut SettingsPageState, _cx| {
        state.selected_plugin_id = Some(SharedString::from(plugin_id.to_string()));
        state.plugin_config_draft = SharedString::from(toml::Value::Table(document).to_string());
        state.plugin_config_loaded_for = Some(SharedString::from(plugin_id.to_string()));
    });
}

fn config_draft_with_inputs(
    cx: &mut App,
    plugin_id: &str,
    fallback_draft: &str,
    fields: &[PluginConfigField],
) -> String {
    cx.read_global(|state: &SettingsPageState, cx| {
        let mut document = if state
            .plugin_config_loaded_for
            .as_ref()
            .is_some_and(|id| id.as_ref() == plugin_id)
        {
            state.plugin_config_draft.to_string()
        } else {
            fallback_draft.to_string()
        }
        .parse::<toml::Table>()
        .unwrap_or_default();

        if state
            .plugin_config_inputs_for
            .as_ref()
            .is_some_and(|id| id.as_ref() == plugin_id)
        {
            for field in fields {
                let Some(input) = state.plugin_config_inputs.get(&field.key) else {
                    continue;
                };
                let raw = input.read(cx).value().to_string();
                set_config_value(&mut document, &field.key, input_value(field, &raw));
            }
        }

        toml::Value::Table(document).to_string()
    })
}

fn is_text_config_field(field: &PluginConfigField) -> bool {
    matches!(field.field_type.as_str(), "string" | "integer" | "float")
}

fn input_value(field: &PluginConfigField, raw: &str) -> toml::Value {
    match field.field_type.as_str() {
        "integer" => toml::Value::Integer(
            clamp_number(raw.parse::<f64>().unwrap_or(0.0), field).round() as i64,
        ),
        "float" => toml::Value::Float(clamp_number(raw.parse::<f64>().unwrap_or(0.0), field)),
        _ => toml::Value::String(raw.to_string()),
    }
}

fn clamp_number(value: f64, field: &PluginConfigField) -> f64 {
    let min = field.min.unwrap_or(f64::NEG_INFINITY);
    let max = field.max.unwrap_or(f64::INFINITY);
    value.clamp(min, max)
}

fn localized_field_label(
    translations: &BTreeMap<String, String>,
    field: &PluginConfigField,
) -> SharedString {
    SharedString::from(localized_plugin_text(
        translations,
        field.label_key.as_deref(),
        &field.label,
    ))
}

fn localized_field_description(
    translations: &BTreeMap<String, String>,
    _i18n: &I18n,
    field: &PluginConfigField,
) -> SharedString {
    let description = localized_plugin_text(
        translations,
        field.description_key.as_deref(),
        &field.description,
    );
    if field.restart_required {
        SharedString::from(format!(
            "{} {}",
            description,
            t!("PluginSettings.restart_required")
        ))
    } else {
        SharedString::from(description)
    }
}

fn localized_option_label(
    translations: &BTreeMap<String, String>,
    option: &PluginConfigOption,
) -> String {
    localized_plugin_text(translations, option.label_key.as_deref(), &option.label)
}

fn localized_plugin_text(
    translations: &BTreeMap<String, String>,
    key: Option<&str>,
    fallback: &str,
) -> String {
    let Some(key) = key.filter(|key| !key.trim().is_empty()) else {
        return fallback.to_string();
    };
    translations.get(key).cloned().unwrap_or_else(|| {
        if fallback.is_empty() {
            key.to_string()
        } else {
            fallback.to_string()
        }
    })
}

fn localized_schema_keys(schema: &PluginConfigSchema) -> Vec<String> {
    let mut keys = Vec::new();
    for field in &schema.fields {
        push_translation_key(&mut keys, field.label_key.clone());
        push_translation_key(&mut keys, field.description_key.clone());
        for option in &field.options {
            push_translation_key(&mut keys, option.label_key.clone());
        }
    }
    keys
}

fn plugin_config_inputs_match(
    state: &SettingsPageState,
    plugin_id: &str,
    expected_keys: &[String],
) -> bool {
    state
        .plugin_config_inputs_for
        .as_ref()
        .is_some_and(|id| id.as_ref() == plugin_id)
        && state.plugin_config_inputs.len() == expected_keys.len()
        && expected_keys
            .iter()
            .all(|key| state.plugin_config_inputs.contains_key(key))
}

fn push_translation_key(keys: &mut Vec<String>, key: Option<String>) {
    let Some(key) = key.filter(|key| !key.trim().is_empty()) else {
        return;
    };
    if !keys.iter().any(|existing| existing == &key) {
        keys.push(key);
    }
}

fn config_value<'a>(values: &'a toml::Value, key: &str) -> Option<&'a toml::Value> {
    let mut current = values;
    for part in key.split('.') {
        current = current.get(part)?;
    }
    Some(current)
}

fn set_config_value(table: &mut toml::Table, key: &str, value: toml::Value) {
    let mut current = table;
    let mut parts = key.split('.').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            current.insert(part.to_string(), value);
            return;
        }
        let entry = current
            .entry(part.to_string())
            .or_insert_with(|| toml::Value::Table(Default::default()));
        if !entry.is_table() {
            *entry = toml::Value::Table(Default::default());
        }
        let Some(next) = entry.as_table_mut() else {
            return;
        };
        current = next;
    }
}

fn value_to_string(value: &toml::Value) -> String {
    match value {
        toml::Value::String(value) => value.clone(),
        toml::Value::Integer(value) => value.to_string(),
        toml::Value::Float(value) => value.to_string(),
        toml::Value::Boolean(value) => value.to_string(),
        _ => value.to_string(),
    }
}

fn log_level_color(colors: &ThemeColors, level: LogLevel) -> Hsla {
    match level {
        LogLevel::Error => colors.danger,
        LogLevel::Warn => colors.badge_beta_text,
        LogLevel::Info => colors.text_secondary,
        LogLevel::Debug => colors.text_muted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::runtime::PluginLimitStatus;
    use crate::ui::theme::LightColors;

    struct DetailProbe {
        state: SettingsPageState,
        model: PluginSettingsModel,
    }

    impl Render for DetailProbe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().flex().child(plugin_detail(
                &LightColors::theme(),
                cx.global::<I18n>(),
                &self.state,
                &self.model,
                self.model.statuses.first(),
            ))
        }
    }

    #[gpui::test]
    fn plugin_detail_scrolls_from_header_to_end_of_readme(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(I18n::new()));
        let state = SettingsPageState::default();
        let scroll = state.plugin_detail_scroll.clone();
        let (_, mut visual) = cx.add_window_view(|_, _| DetailProbe {
            state,
            model: PluginSettingsModel {
                statuses: vec![PluginStatus {
                    id: "test-tools".into(),
                    name: "Test Tools".into(),
                    version: "1.0.0".into(),
                    healthy: true,
                    error: None,
                    generation: 1,
                    authors: vec![],
                    description: None,
                    website: None,
                    license: None,
                    tags: vec!["tools".into()],
                    capabilities: vec!["ui.page".into()],
                    enabled: true,
                    loaded: true,
                    permissions: Default::default(),
                    limits: PluginLimitStatus {
                        max_http_bytes: 1024,
                        max_resource_bytes: 1024,
                        max_storage_bytes: 1024,
                    },
                    has_readme: true,
                    has_config: false,
                    icon_path: None,
                    root_dir: PathBuf::new(),
                }],
                selected_id: Some("test-tools".into()),
                readme: Some(Arc::new(parse_document(&"README paragraph.\n\n".repeat(40)))),
                config_text: None,
                config_schema: None,
                logs: Arc::from([]),
                locale: "en-US".into(),
                translations: BTreeMap::new(),
                is_dark: false,
            },
        });
        visual.simulate_resize(size(px(620.), px(260.)));
        let viewport = scroll.bounds();
        let extent = scroll.max_offset().height;
        assert!(viewport.size.height >= px(245.));
        assert!(extent > viewport.size.height);
        visual.simulate_event(ScrollWheelEvent {
            position: point(viewport.left() + px(24.), viewport.top() + px(24.)),
            delta: ScrollDelta::Pixels(point(px(0.), -extent * 2.)),
            ..Default::default()
        });
        assert_eq!(scroll.offset().y, -extent);
    }

    #[::core::prelude::v1::test]
    fn schema_fields_allow_localization_keys() {
        let schema: PluginConfigSchema = toml::from_str(
            r#"
[[fields]]
key = "enabled"
label_key = "config.enabled.label"
description_key = "config.enabled.description"
type = "bool"
default = true
"#,
        )
        .expect("schema with localization keys should parse");

        let field = schema.fields.first().expect("field should exist");
        assert_eq!(field.label_key.as_deref(), Some("config.enabled.label"));
        assert_eq!(
            field.description_key.as_deref(),
            Some("config.enabled.description")
        );
    }
}
