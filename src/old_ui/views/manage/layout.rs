use super::*;

pub(super) fn render_version_header(
    colors: &ThemeColors,
    version: &ManagedVersionEntry,
    state: &ManagePageState,
    cx: &mut Context<ManagePageView>,
) -> Div {
    let _i18n = cx.global::<I18n>().clone();
    let version_title = {
        let display_name = version.display_name();
        if display_name.as_ref().trim().is_empty() {
            version.version.clone()
        } else {
            display_name
        }
    };
    let version_type_label = if version.is_preview() {
        t!("common.preview")
    } else {
        t!("common.release")
    };
    let version_type_color = if version.is_preview() {
        colors.danger
    } else {
        colors.text_secondary
    };
    let version_meta = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .flex_shrink_0()
        .child(subtle_badge(colors, version.version.clone()))
        .child(
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(version_type_color)
                .child(version_type_label),
        )
        .children(
            version
                .mod_loaders
                .iter()
                .map(|loader| render_mod_loader_badge(colors, loader, false)),
        );
    let mut status_badges = div().flex().items_center().gap(px(8.)).flex_wrap();
    let mut has_status_badges = false;

    if state.version_config.enable_redirection {
        has_status_badges = true;
        status_badges = status_badges.child(tonal_badge(
            colors,
            t!("ManagePage.isolation"),
            colors.stat_green_text,
        ));
    }
    if state.version_config.editor_mode {
        has_status_badges = true;
        status_badges = status_badges.child(subtle_badge(colors, t!("ManagePage.editor_mode")));
    }
    if state.version_config.disable_mod_loading {
        has_status_badges = true;
        status_badges = status_badges.child(tonal_badge(
            colors,
            t!("ManagePage.mod_disabled"),
            colors.danger,
        ));
    }

    let mut header = div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .flex()
                .items_center()
                .min_w(px(0.))
                .w_full()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(20.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(colors.text_primary)
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(version_title),
                        )
                        .child(
                            toolbar_glyph_button(
                                "manage-rename-version-btn",
                                lucide_gpui::icon!(file_pen_line),
                                colors,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.open_rename_version_dialog(window, cx);
                                }),
                            ),
                        ),
                )
                .child(version_meta)
                .when(has_status_badges, |this| this.child(status_badges)),
        );

    if let Some(error) = state.version_config_error.clone() {
        header = header.child(
            div()
                .text_size(px(12.))
                .text_color(colors.danger)
                .child(error),
        );
    }

    header
}

pub(super) fn render_mod_loader_badge(
    colors: &ThemeColors,
    loader: &ManagedModLoader,
    compact: bool,
) -> Div {
    div()
        .min_w(px(0.))
        .max_w(px(if compact { 118. } else { 180. }))
        .px(px(if compact { 5. } else { 8. }))
        .py(px(if compact { 1. } else { 3. }))
        .rounded(px(crate::old_ui::theme::tokens::radius::MD))
        .bg(Hsla {
            a: 0.12,
            ..colors.accent
        })
        .text_size(px(if compact { 9. } else { 11. }))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.accent)
        .overflow_hidden()
        .text_ellipsis()
        .child(SharedString::from(format!(
            "{} {}",
            loader.name, loader.version
        )))
}

pub(super) fn render_tab_bar(
    colors: &ThemeColors,
    state: &ManagePageState,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let view_handle = cx.entity().downgrade();
    let _i18n = cx.global::<I18n>().clone();

    let mut tabs = vec![
        TabItem::new(
            "manage-tab-statistics",
            t!("ManagePage.tabs.statistics"),
            state.tab == ManageTab::Statistics,
            {
                let view_handle = view_handle.clone();
                move |_window, cx| {
                    let _ = view_handle.update(cx, |this, cx| {
                        this.set_tab(ManageTab::Statistics, cx);
                    });
                }
            },
        )
        .icon(lucide_gpui::icon!(activity)),
    ];
    tabs.extend(vec![
        TabItem::new(
            "manage-tab-mod",
            t!("ManagePage.tabs.mods"),
            state.tab == ManageTab::Mod,
            {
                let view_handle = view_handle.clone();
                move |_window, cx| {
                    let _ = view_handle.update(cx, |this, cx| {
                        this.set_tab(ManageTab::Mod, cx);
                    });
                }
            },
        )
        .icon(lucide_gpui::icon!(layers)),
        TabItem::new(
            "manage-tab-pack",
            t!("ManagePage.tabs.resource"),
            state.tab == ManageTab::ResourcePack,
            {
                let view_handle = view_handle.clone();
                move |_window, cx| {
                    let _ = view_handle.update(cx, |this, cx| {
                        this.set_tab(ManageTab::ResourcePack, cx);
                    });
                }
            },
        )
        .icon(lucide_gpui::icon!(package)),
        TabItem::new(
            "manage-tab-skin-pack",
            t!("ManagePage.tabs.skins"),
            state.tab == ManageTab::SkinPack,
            {
                let view_handle = view_handle.clone();
                move |_window, cx| {
                    let _ = view_handle.update(cx, |this, cx| {
                        this.set_tab(ManageTab::SkinPack, cx);
                    });
                }
            },
        )
        .icon(lucide_gpui::icon!(user)),
        TabItem::new(
            "manage-tab-map",
            t!("ManagePage.tabs.maps"),
            state.tab == ManageTab::Map,
            {
                let view_handle = view_handle.clone();
                move |_window, cx| {
                    let _ = view_handle.update(cx, |this, cx| {
                        this.set_tab(ManageTab::Map, cx);
                    });
                }
            },
        )
        .icon(lucide_gpui::icon!(map)),
        TabItem::new(
            "manage-tab-screenshot",
            t!("ManagePage.tabs.screenshots"),
            state.tab == ManageTab::Screenshot,
            {
                let view_handle = view_handle.clone();
                move |_window, cx| {
                    let _ = view_handle.update(cx, |this, cx| {
                        this.set_tab(ManageTab::Screenshot, cx);
                    });
                }
            },
        )
        .icon(lucide_gpui::icon!(image)),
        TabItem::new(
            "manage-tab-server",
            t!("ManagePage.tabs.servers"),
            state.tab == ManageTab::Server,
            move |_window, cx| {
                let _ = view_handle.update(cx, |this, cx| {
                    this.set_tab(ManageTab::Server, cx);
                });
            },
        )
        .icon(lucide_gpui::icon!(server)),
    ]);
    if state.version_config.enable_cosmetics {
        let view_handle = cx.entity().downgrade();
        tabs.insert(
            4,
            TabItem::new(
                "manage-tab-cape",
                t!("ManagePage.tabs.capes"),
                state.tab == ManageTab::Cape,
                move |_window, cx| {
                    let _ = view_handle.update(cx, |this, cx| {
                        this.set_tab(ManageTab::Cape, cx);
                    });
                },
            )
            .icon(lucide_gpui::icon!(wind)),
        );
    }
    UnderlineTabs::new("manage-primary-tabs", colors, tabs)
        .gap(px(4.))
        .item_width(px(68.))
        .into_any_element()
}

pub(super) fn render_pack_subtype_switch(
    colors: &ThemeColors,
    state: &ManagePageState,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let view_handle = cx.entity().downgrade();
    let _i18n = cx.global::<I18n>().clone();

    AnimatedSegmentTabs::new(
        "manage-pack-subtype-tabs",
        colors,
        vec![
            TabItem::new(
                "manage-pack-resource",
                t!("AssetManager.pack_resource_short"),
                state.pack_subtype == ManagePackSubtype::Resource,
                {
                    let view_handle = view_handle.clone();
                    move |_window, cx| {
                        let _ = view_handle.update(cx, |this, cx| {
                            this.set_pack_subtype(ManagePackSubtype::Resource, cx);
                        });
                    }
                },
            )
            .icon(lucide_gpui::icon!(package)),
            TabItem::new(
                "manage-pack-behavior",
                t!("AssetManager.pack_behavior_short"),
                state.pack_subtype == ManagePackSubtype::Behavior,
                move |_window, cx| {
                    let _ = view_handle.update(cx, |this, cx| {
                        this.set_pack_subtype(ManagePackSubtype::Behavior, cx);
                    });
                },
            )
            .icon(lucide_gpui::icon!(layers)),
        ],
    )
    .height(px(28.))
    .item_width(px(96.))
    .without_indicator_shadow()
    .into_any_element()
}

pub(super) fn render_toolbar_search_input(
    input: &Entity<InputState>,
    colors: &ThemeColors,
) -> AnyElement {
    let dark_mode = colors.bg.l < 0.5;
    let shell_background = colors.settings_field_bg;
    let shell_border = Hsla {
        a: if dark_mode { 0.24 } else { 0.14 },
        ..colors.accent
    };
    let icon_color = Hsla {
        a: if dark_mode { 0.72 } else { 0.86 },
        ..colors.text_muted
    };
    div()
        .id("manage-search-input-wrapper")
        .w_full()
        .min_w(px(0.))
        .h(px(32.))
        .px(px(10.))
        .rounded(px(crate::old_ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(shell_border)
        .bg(shell_background)
        .child(
            Input::new(input)
                .with_size(InputSize::Small)
                .appearance(false)
                .bordered(false)
                .focus_bordered(false)
                .cleanable(true)
                .h_full()
                .w_full()
                .prefix(
                    svg()
                        .path(lucide_gpui::icon!(search))
                        .w(px(13.))
                        .h(px(13.))
                        .text_color(icon_color),
                ),
        )
        .into_any_element()
}

pub(super) fn gdk_user_label(user: &ManageGdkUser) -> SharedString {
    if user.folder_name.as_ref().eq_ignore_ascii_case("shared") {
        SharedString::from("Shared")
    } else {
        user.folder_name.clone()
    }
}

pub(super) fn render_gdk_dropdown(
    colors: &ThemeColors,
    state: &ManagePageState,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let _i18n = cx.global::<I18n>().clone();
    let options: Vec<_> = state
        .gdk_users
        .iter()
        .map(gdk_user_label)
        .map(DropdownOption::from)
        .collect();

    let selected_index = state
        .selected_gdk_user
        .as_ref()
        .and_then(|selected| {
            state
                .gdk_users
                .iter()
                .position(|user| user.folder_name == *selected)
        })
        .or_else(|| {
            preferred_gdk_user(&state.gdk_users, state.tab).and_then(|selected| {
                state
                    .gdk_users
                    .iter()
                    .position(|user| user.folder_name == selected)
            })
        })
        .unwrap_or(0);

    let label = options
        .get(selected_index)
        .map(|option| option.label.clone())
        .unwrap_or_else(|| t!("ManagePage.user_directory"));

    Dropdown::with_trigger(
        SharedString::from("manage-gdk-user-dropdown"),
        colors,
        px(128.),
        px(34.),
        label,
        options,
        selected_index,
        !state.gdk_users_loading,
        |colors, _width, _height, enabled, motion, label| {
            div()
                .size_full()
                .px(px(10.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(12.))
                        .text_color(if enabled {
                            colors.text_primary
                        } else {
                            colors.text_muted
                        })
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(label.clone()),
                )
                .child(
                    motion.chevron(
                        svg()
                            .path(lucide_gpui::icon!(chevron_down))
                            .w(px(14.))
                            .h(px(14.))
                            .opacity(if enabled { 0.75 } else { 0.35 })
                            .text_color(colors.text_secondary),
                    ),
                )
                .into_any_element()
        },
        {
            let users = state.gdk_users.clone();
            move |index, _window, cx| {
                let selected = users.get(index).map(|user| user.folder_name.clone());
                cx.update_global(|state: &mut ManagePageState, _cx| {
                    if state.selected_gdk_user == selected {
                        return;
                    }
                    state.selected_gdk_user = selected.clone();
                });
            }
        },
    )
    .into_any_element()
}

pub(super) fn should_render_gdk_dropdown(
    state: &ManagePageState,
    version: &ManagedVersionEntry,
) -> bool {
    is_gdk_user_scoped_tab(state.tab) && version.is_gdk() && state.gdk_users.len() > 1
}

pub(super) fn render_sort_controls(
    colors: &ThemeColors,
    state: &ManagePageState,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let render_sort_button = |id: &'static str,
                              key: ManageAssetSortKey,
                              icon_path: &'static str,
                              cx: &mut Context<ManagePageView>| {
        let is_active = state.asset_sort_key == key;
        div()
            .id(id)
            .w(px(28.))
            .h(px(28.))
            .rounded(px(crate::old_ui::theme::tokens::radius::MD))
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .border_color(if is_active {
                colors.accent
            } else {
                colors.border
            })
            .bg(if is_active {
                Hsla {
                    a: 0.10,
                    ..colors.accent
                }
            } else {
                colors.surface
            })
            .cursor_pointer()
            .child(
                svg()
                    .path(icon_path)
                    .w(px(14.))
                    .h(px(14.))
                    .text_color(if is_active {
                        colors.accent
                    } else {
                        colors.text_secondary
                    }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.set_asset_sort(key, cx);
                }),
            )
    };

    div()
        .flex()
        .gap(px(6.))
        .child(render_sort_button(
            "manage-sort-name",
            ManageAssetSortKey::Name,
            lucide_gpui::icon!(file_text),
            cx,
        ))
        .child(render_sort_button(
            "manage-sort-date",
            ManageAssetSortKey::Date,
            lucide_gpui::icon!(calendar),
            cx,
        ))
        .child(render_sort_button(
            "manage-sort-size",
            ManageAssetSortKey::Size,
            lucide_gpui::icon!(box),
            cx,
        ))
        .into_any_element()
}

fn open_cloud_saves(view: &ManagePageView, window: &mut Window, cx: &mut Context<ManagePageView>) {
    use crate::ui::window::cloud_saves::{self, LocalPlayer, LocalWorld};

    let state = cx.global::<ManagePageState>();
    if state.tab != ManageTab::Map {
        return;
    }
    let Some(version) = state.versions.iter().find(|v| Some(&v.folder) == state.selected_folder.as_ref()) else {
        return;
    };
    let user = if version.is_gdk() { state.selected_gdk_user.clone() } else { None };
    let players = if version.is_gdk() {
        state.gdk_users.iter().filter_map(|entry| LocalPlayer::new(
            entry.folder_name.clone(),
            crate::core::minecraft::player_directory::Evidence::new(&entry.folder_name, Default::default()),
            gdk_user_label(entry),
        )).collect()
    } else { Vec::new() };
    let mut worlds = Vec::new();
    if state.assets_loaded && !state.assets_loading && state.assets_error.is_none() {
        worlds.extend(state.assets.iter()
            .filter(|a| matches!(a.kind, state::ManageAssetKind::Map)
                && (!version.is_gdk() || a.gdk_user == user))
            .map(|a| LocalWorld {
                title: a.display_name.clone(),
                path: a.file_path.as_ref().into(),
                date: a.detail.clone(),
            }));
    }
    cloud_saves::open(version.clone(), view.game_root.clone(), user, players, worlds, window.window_handle(), cx);
}

pub(super) fn render_active_toolbar_actions(
    colors: &ThemeColors,
    state: &ManagePageState,
    instance_path: &SharedString,
    mod_update_busy: bool,
    cx: &mut Context<ManagePageView>,
) -> Vec<AnyElement> {
    match state.tab {
        ManageTab::Statistics => Vec::new(),
        ManageTab::Mod
        | ManageTab::ResourcePack
        | ManageTab::SkinPack
        | ManageTab::Cape
        | ManageTab::Map => {
            let mut actions = vec![
                render_sort_controls(colors, state, cx),
                if state.selected_asset_keys.is_empty() {
                    toolbar_glyph_button(
                        "manage-import-assets",
                        lucide_gpui::icon!(file_up),
                        colors,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.import_assets(window, cx);
                        }),
                    )
                    .into_any_element()
                } else {
                    toolbar_glyph_button(
                        "manage-delete-assets",
                        lucide_gpui::icon!(trash_2),
                        colors,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.request_delete_selected_assets(cx);
                        }),
                    )
                    .into_any_element()
                },
            ];
            if state.tab == ManageTab::Map && state.selected_asset_keys.is_empty() {
                actions.insert(1, toolbar_glyph_button("manage-cloud-saves", lucide_gpui::icon!(cloud), colors)
                    .w_auto().gap(px(5.)).px(px(4.)).text_size(px(12.)).text_color(colors.text_secondary)
                    .child(t!("CloudSaves.title"))
                    .on_click(cx.listener(|view, _, w, cx| open_cloud_saves(view, w, cx)))
                    .into_any_element());
            }
            if state.tab == ManageTab::Mod {
                actions.insert(0, mod_updates::toolbar_button(colors, instance_path, mod_update_busy, cx));
            }
            actions
        }
        ManageTab::Screenshot => vec![
            toolbar_glyph_button(
                "manage-refresh-screenshots",
                lucide_gpui::icon!(refresh_cw),
                colors,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.refresh_screenshots(cx);
                }),
            )
            .into_any_element(),
        ],
        ManageTab::Server => vec![
            toolbar_glyph_button(
                "manage-refresh-servers",
                lucide_gpui::icon!(refresh_cw),
                colors,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.refresh_servers(cx);
                }),
            )
            .into_any_element(),
            toolbar_glyph_button("manage-add-server", lucide_gpui::icon!(plus), colors)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.open_add_server_dialog(window, cx);
                    }),
                )
                .into_any_element(),
        ],
    }
}
