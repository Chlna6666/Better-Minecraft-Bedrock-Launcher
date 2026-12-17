use super::*;
use crate::ui::components::{icon::themed_icon, toggle_switch::ToggleSwitch, tooltip::Tooltip};
use std::path::PathBuf;

/// Virtual mods rendered inline in the normal Mod list.
///
/// Kept as a separate row renderer so plugin-owned entries never enter the
/// filesystem mod batch-selection/deletion path.
pub(super) fn virtual_mods_for_list(
    state: &ManagePageState,
    cx: &mut Context<ManagePageView>,
) -> Vec<crate::plugins::game_mods::GameMod> {
    if state.version_config_loading || state.version_config_error.is_some() {
        return Vec::new();
    }
    let query = state
        .asset_search_query
        .as_ref()
        .trim()
        .to_ascii_lowercase();
    crate::plugins::runtime::game_mods(cx)
        .into_iter()
        .filter(|game_mod| {
            query.is_empty()
                || game_mod
                    .declaration
                    .name
                    .to_ascii_lowercase()
                    .contains(&query)
                || game_mod
                    .declaration
                    .id
                    .to_ascii_lowercase()
                    .contains(&query)
                || game_mod.plugin.to_ascii_lowercase().contains(&query)
        })
        .collect()
}

pub(super) const ROW_HEIGHT: f32 = 76.;

pub(super) fn render_mod_list(
    colors: &ThemeColors,
    version: &ManagedVersionEntry,
    state: &ManagePageState,
    indices: &[usize],
    virtual_mods: Vec<crate::plugins::game_mods::GameMod>,
    scroll: &ScrollHandle,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let colors = *colors;
    let version = version.clone();
    let state = state.clone();
    let indices = indices.to_vec();
    let count = virtual_mods.len() + indices.len();
    let selected: HashSet<_> = state.selected_asset_keys.iter().cloned().collect();
    let edges = scroll.clone();
    let rows = uniform_list(
        "manage-mod-list",
        count,
        cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
            range
                .filter_map(|i| {
                    if let Some(plugin) = virtual_mods.get(i) {
                        return Some(render_virtual_mod_row(
                            &colors,
                            &version,
                            &state,
                            plugin,
                            i != 0,
                            cx,
                        ));
                    }
                    let asset = state.assets.get(*indices.get(i - virtual_mods.len())?)?;
                    Some(native_mod_row(
                        &colors,
                        &version,
                        asset,
                        state.asset_selection_mode,
                        selected.contains(&asset.key),
                        i != 0,
                        cx,
                    ))
                })
                .collect()
        }),
    )
    .with_sizing_behavior(ListSizingBehavior::Auto)
    .with_item_height(px(ROW_HEIGHT))
    .track_scroll(UniformListScrollHandle::with_base_handle(scroll.clone()))
    .size_full()
    .min_h(px(0.))
    .min_w(px(0.))
    .on_scroll_wheel(move |event, window, cx| clamp_scroll_at_edges(&edges, event, window, cx));
    div()
        .w_full()
        .flex_1()
        .max_h(px(ROW_HEIGHT * count as f32 + 2.))
        .rounded(px(17.))
        .border_1()
        .border_color(colors.border)
        .bg(colors.paper)
        .min_h(px(0.))
        .min_w(px(0.))
        .overflow_hidden()
        .child(rows)
        .into_any_element()
}

fn mod_row(colors: &ThemeColors, id: String, separated: bool) -> Stateful<Div> {
    h_stack()
        .id(SharedString::from(id))
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex_none()
        .min_w(px(0.))
        .items_center()
        .gap(px(15.))
        .px(px(19.))
        .when(separated, |row| {
            row.border_t_1().border_color(colors.border)
        })
}

fn mod_art(colors: &ThemeColors, path: Option<PathBuf>) -> Div {
    let color = colors.text_secondary;
    let placeholder = move || {
        center()
            .size_full()
            .child(themed_icon(lucide_gpui::icon!(layers), 19., color))
    };
    center()
        .size(px(40.))
        .flex_none()
        .rounded(px(8.))
        .overflow_hidden()
        .bg(colors.surface)
        .map(|tile| match path {
            Some(path) => tile.child(
                img(path)
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .render_to_bounds()
                    .with_fallback(move || placeholder().into_any_element()),
            ),
            None => tile.child(placeholder()),
        })
}

fn mod_labels(
    colors: &ThemeColors,
    title: SharedString,
    subtitle: impl Into<SharedString>,
    reason: Option<SharedString>,
) -> Div {
    v_stack()
        .flex_1()
        .min_w(px(0.))
        .gap(px(2.))
        .justify_center()
        .child(
            div()
                .w_full()
                .font_weight(FontWeight::SEMIBOLD)
                .line_height(px(17.))
                .child(formatted_single_line(
                    title,
                    colors,
                    px(14.),
                    colors.text_primary,
                )),
        )
        .child(
            div()
                .w_full()
                .line_height(px(15.))
                .child(formatted_single_line(
                    subtitle.into(),
                    colors,
                    px(12.),
                    colors.text_secondary,
                )),
        )
        .when_some(reason, |column, reason| {
            column.child(
                div()
                    .w_full()
                    .line_height(px(15.))
                    .child(formatted_single_line(
                        reason,
                        colors,
                        px(12.),
                        colors.danger,
                    )),
            )
        })
}

fn native_mod_row(
    colors: &ThemeColors,
    version: &ManagedVersionEntry,
    asset: &ManageAssetEntry,
    selecting: bool,
    selected: bool,
    separated: bool,
    cx: &mut Context<ManagePageView>,
) -> Stateful<Div> {
    let labels = cx.global::<I18n>();
    let details = [
        asset.detail.clone(),
        asset
            .mod_type
            .as_ref()
            .map(|kind| mod_type_label(kind.as_ref(), labels)),
        asset.size_label.clone(),
        asset.modified_label.clone(),
        asset.description.clone(),
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.trim().is_empty())
    .map(|part| part.to_string())
    .collect::<Vec<_>>()
    .join(" · ");
    let key = asset.key.clone();
    let row = mod_row(colors, format!("manage-mod-row-{key}"), separated);
    let row = if selecting {
        row.when(selected, |this| this.bg(colors.accent_wash))
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(|this| this.bg(colors.accent_wash))
            .child(super::layout::asset_selection_mark(colors, selected))
            .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                if event.standard_click() {
                    view.toggle_asset_selection(key.clone(), cx);
                }
            }))
    } else {
        row
    };
    row.child(mod_art(
        colors,
        asset
            .icon_path
            .as_ref()
            .map(|path| PathBuf::from(path.as_ref())),
    ))
    .child(mod_labels(
        colors,
        asset.display_name.clone(),
        details,
        None,
    ))
    .when(!selecting, |this| {
        this.child(native_mod_actions(colors, version, asset, cx))
    })
}

fn support_version(version: &ManagedVersionEntry) -> &str {
    if version.manifest_version.is_empty() {
        version.version.as_ref()
    } else {
        version.manifest_version.as_ref()
    }
}

fn render_virtual_mod_row(
    colors: &ThemeColors,
    version: &ManagedVersionEntry,
    state: &ManagePageState,
    game_mod: &crate::plugins::game_mods::GameMod,
    separated: bool,
    cx: &mut Context<ManagePageView>,
) -> Stateful<Div> {
    let enabled = game_mod.enabled(&state.version_config.virtual_mods);
    let mod_loading = !state.version_config.disable_mod_loading;
    let supported = game_mod.supports(support_version(version));
    let usable = supported && mod_loading;

    let unavailable = if !supported {
        Some(t!("ManagePage.plugin_game_mod_unavailable"))
    } else if !mod_loading {
        Some(t!("ManagePage.plugin_game_mod_disabled_by_version"))
    } else {
        None
    };
    let detail = SharedString::from(format!(
        "{} · {}",
        game_mod.plugin,
        t!("ManagePage.plugin_game_mods").as_ref()
    ));
    let open_dir = game_mod
        .payload
        .parent()
        .map(|path| SharedString::from(path.to_string_lossy().into_owned()));

    let view = cx.entity().downgrade();
    let folder = version.folder.clone();
    let version_path = version.path.clone();
    let change = game_mod.clone();
    let toggle = mod_toggle(
        colors,
        format!("virtual-mod-switch-{}", game_mod.key),
        usable.then_some(enabled),
        move |cx| {
            if !current_mod_instance(&version_path, cx) {
                return;
            }
            let _ = view.update(cx, |_, cx| {
                save_virtual_mod(folder.clone(), change.clone(), !enabled, cx);
            });
        },
    );
    let more = open_dir.map(|path| {
        let view = cx.entity().downgrade();
        let version_path = version.path.clone();
        mod_menu(
            colors,
            format!("virtual-mod-actions-{}", game_mod.key),
            vec![t!("LauncherSettings.logs.open").into()],
            move |_, _, cx| {
                if current_mod_instance(&version_path, cx) {
                    let _ = view.update(cx, |this, cx| this.open_asset_folder(path.clone(), cx));
                }
            },
        )
    });

    mod_row(
        colors,
        format!("manage-virtual-mod-row-{}", game_mod.key),
        separated,
    )
    .when(state.asset_selection_mode, |row| {
        row.child(div().flex_none().size(px(18.)))
    })
    .child(mod_art(colors, game_mod.icon_path.clone()))
    .child(mod_labels(
        colors,
        game_mod.declaration.name.clone().into(),
        detail,
        unavailable,
    ))
    .when(!state.asset_selection_mode, |row| {
        row.child(mod_actions(toggle, None, more))
    })
}

fn save_virtual_mod(
    version: SharedString,
    game_mod: crate::plugins::game_mods::GameMod,
    enabled: bool,
    cx: &mut Context<ManagePageView>,
) {
    let Some(instance) = cx
        .global::<ManagePageState>()
        .versions
        .iter()
        .find(|entry| entry.folder == version)
    else {
        return;
    };
    let key = snapshots::Key::config(instance);
    let folder = version.to_string();
    cx.spawn(async move |handle, cx| {
        let result = crate::tasks::runtime::blocking::run_io(move || {
            crate::plugins::game_mods::set_enabled(&folder, &game_mod, enabled)
        })
        .await
        .and_then(|result| result);
        let _ = handle.update(cx, |this, cx| match result {
            Ok(approvals) => {
                snapshots::update_matching(
                    |candidate| candidate == &key,
                    |_, snapshot| {
                        let snapshots::Snapshot::Config(config) = snapshot else {
                            return None;
                        };
                        Some(snapshots::Snapshot::Config(Arc::new(ManageVersionConfig {
                            virtual_mods: approvals.clone(),
                            ..(**config).clone()
                        })))
                    },
                );
                this.reload_matching(|candidate| candidate == &key, cx);
            }
            Err(error) => {
                toast::error(cx, SharedString::from(error));
            }
        });
    })
    .detach();
}

impl ManagePageView {
    pub(super) fn toggle_mod_enabled(&mut self, asset: ManageAssetEntry, cx: &mut Context<Self>) {
        let state = cx.global::<ManagePageState>();
        let Some(version) = state.selected().cloned() else {
            return;
        };
        let Some(enabled) = asset.enabled else {
            return;
        };

        match crate::tasks::manage_service::start_set_mod_enabled(
            version.folder.to_string(),
            asset.folder_name.to_string(),
            !enabled,
        ) {
            Ok(task_id) => {
                let _i18n = cx.global::<I18n>();
                watch_resource_mutation(
                    task_id,
                    t!("ManagePage.mod_status_updated"),
                    ResourceChange::Mod {
                        key: snapshots::Key::Mods(version.path.clone()),
                        path: asset.open_path.clone(),
                    },
                    cx,
                );
            }
            Err(error) => {
                toast::error(cx, SharedString::from(error));
            }
        }
    }

    pub(super) fn open_mod_type_dialog(
        &mut self,
        asset: ManageAssetEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if asset.folder_name.to_string().starts_with("levilamina:") {
            toast::error(cx, t!("AssetManager.levilamina_mod_type_locked"));
            return;
        }
        let (version, selected_mod_type) = {
            let state = cx.global::<ManagePageState>();
            let Some(version) = state.selected().cloned() else {
                return;
            };
            let asset_key = asset.key.clone();
            let selected_mod_type = state
                .assets
                .iter()
                .find(|entry| entry.key == asset_key)
                .and_then(|entry| entry.mod_type.clone())
                .unwrap_or_else(|| SharedString::from("mod-native"));
            (version, selected_mod_type)
        };
        let delay_value = asset.inject_delay_ms.unwrap_or(0).to_string();
        let Some(delay_input) = create_text_input(
            window,
            cx,
            t!("AssetManager.inject_delay_placeholder").as_ref(),
            &delay_value,
        ) else {
            return;
        };
        self.mod_type_dialog = Some(ModTypeDialogState {
            version,
            target: ModTypeDialogTarget::ExistingAsset { asset },
            selected_mod_type,
            delay_input,
            pending: false,
        });
        cx.notify();
    }

    pub(super) fn open_mod_delay_prompt(
        &mut self,
        asset: ManageAssetEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = cx.global::<ManagePageState>();
        let Some(version) = state.selected().cloned() else {
            return;
        };
        let Some(input) = create_text_input(
            window,
            cx,
            t!("AssetManager.inject_delay_value_placeholder").as_ref(),
            &asset.inject_delay_ms.unwrap_or(0).to_string(),
        ) else {
            return;
        };
        self.value_prompt = Some(ValuePromptDialogState {
            title: t!("AssetManager.inject_delay_title"),
            description: SharedString::from(asset.display_name.clone()),
            confirm_label: t!("common.save"),
            input,
            target: ValuePromptTarget::ModInjectDelay { version, asset },
            pending: false,
        });
        cx.notify();
    }

    pub(super) fn set_mod_type_selection(
        &mut self,
        mod_type: SharedString,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.mod_type_dialog.as_mut() {
            dialog.selected_mod_type = mod_type;
            cx.notify();
        }
    }
}

const MOD_MENU_WIDTH: f32 = 32.;

fn current_mod_instance(path: &SharedString, cx: &App) -> bool {
    let state = cx.global::<ManagePageState>();
    state.tab == ManageTab::Mod
        && state
            .selected()
            .is_some_and(|version| &version.path == path)
}

fn mod_toggle(
    c: &ThemeColors,
    id: String,
    value: Option<bool>,
    change: impl Fn(&mut App) + 'static,
) -> Div {
    h_stack()
        .w(px(43.))
        .flex_none()
        .justify_end()
        .items_center()
        .children(
            value.map(|enabled| ToggleSwitch::new(SharedString::from(id), c, enabled, change)),
        )
}

fn mod_menu(
    colors: &ThemeColors,
    id: String,
    choices: Vec<DropdownOption>,
    select: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Dropdown {
    Dropdown::with_trigger(
        SharedString::from(id),
        colors,
        px(MOD_MENU_WIDTH),
        px(30.),
        t!("Library.more"),
        choices,
        usize::MAX,
        true,
        |c, width, height, open, _, label| {
            Tooltip::new(label.clone())
                .attach(
                    center()
                        .id("mod-more")
                        .w(width)
                        .h(height)
                        .rounded(px(7.))
                        .cursor_pointer()
                        .when(open, |button| button.bg(c.surface_hover))
                        .hover(|button| button.bg(c.surface_hover))
                        .child(themed_icon(
                            lucide_gpui::icon!(ellipsis),
                            17.,
                            c.text_primary,
                        )),
                )
                .into_any_element()
        },
        select,
    )
    .align_menu_end()
    .flat_trigger()
}

fn mod_actions(toggle: Div, settings: Option<Stateful<Div>>, menu: Option<Dropdown>) -> Div {
    h_stack()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .child(toggle)
        .child(div().w(px(32.)).flex_none().children(settings))
        .child(div().w(px(MOD_MENU_WIDTH)).flex_none().children(menu))
}

fn native_mod_actions(
    colors: &ThemeColors,
    version: &ManagedVersionEntry,
    asset: &ManageAssetEntry,
    cx: &mut Context<ManagePageView>,
) -> Div {
    let view = cx.entity().downgrade();
    let key = asset.key.clone();
    let path = version.path.clone();
    let toggle = mod_toggle(
        colors,
        format!("mod-switch-{}", asset.key),
        asset.enabled,
        move |cx| {
            if !current_mod_instance(&path, cx) {
                return;
            }
            if let Some(asset) = resolve_asset_by_key(cx.global::<ManagePageState>(), &key) {
                let _ = view.update(cx, |this, cx| this.toggle_mod_enabled(asset, cx));
            }
        },
    );
    let view = cx.entity().downgrade();
    let key = asset.key.clone();
    let path = version.path.clone();
    let editable_type = !asset.folder_name.starts_with("levilamina:");
    let mut options = vec![
        t!("LauncherSettings.logs.open").into(),
        t!("ManagePage.inject_delay").into(),
    ];
    if editable_type {
        options.push(t!("Catalog.mod_type").into());
    }
    let settings = labelled_compact_icon_button(
        colors,
        SharedString::from(format!("mod-settings-{}", asset.key)),
        lucide_gpui::icon!(sliders_horizontal),
        if editable_type {
            t!("Catalog.mod_type")
        } else {
            t!("ManagePage.inject_delay")
        },
    )
    .on_click({
        let view = view.clone();
        let key = key.clone();
        let path = path.clone();
        move |_, window, cx| {
            if !current_mod_instance(&path, cx) {
                return;
            }
            let Some(asset) = resolve_asset_by_key(cx.global::<ManagePageState>(), &key) else {
                return;
            };
            let _ = view.update(cx, |this, cx| {
                if editable_type {
                    this.open_mod_type_dialog(asset, window, cx);
                } else {
                    this.open_mod_delay_prompt(asset, window, cx);
                }
            });
        }
    });
    let menu = mod_menu(
        colors,
        format!("mod-actions-{}", asset.key),
        options,
        move |index, window, cx| {
            if !current_mod_instance(&path, cx) {
                return;
            }
            let Some(asset) = resolve_asset_by_key(cx.global::<ManagePageState>(), &key) else {
                return;
            };
            let _ = view.update(cx, |this, cx| match index {
                0 => this.open_asset_folder(asset.open_path, cx),
                1 => this.open_mod_delay_prompt(asset, window, cx),
                2 if editable_type => this.open_mod_type_dialog(asset, window, cx),
                _ => {}
            });
        },
    );
    mod_actions(toggle, Some(settings), Some(menu))
}
