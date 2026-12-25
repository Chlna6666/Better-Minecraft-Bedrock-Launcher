use super::*;

use crate::ui::components::{
    button::{command, ghost_control},
    icon::themed_icon,
};

pub(super) fn flat_action(
    c: &ThemeColors,
    id: impl Into<ElementId>,
    primary: bool,
) -> Stateful<Div> {
    command(c, id, primary)
        .rounded(px(10.))
        .border_color(transparent_black())
}

pub(super) use crate::ui::components::icon::filled_play;

// Leave room for a 44 px control and a gap above the divider.
const INSTANCE_HEADER_HEIGHT: Pixels = px(54.);

pub(super) fn version_header(
    c: &ThemeColors,
    version: &ManagedVersionEntry,
    cx: &mut Context<ManagePageView>,
) -> Div {
    let channel = if version.is_preview() {
        t!("common.preview")
    } else {
        t!("common.release")
    };
    let metadata = format!("{} · {channel}", version.subtitle());
    h_stack()
        .w_full()
        .min_w(px(0.))
        .h(INSTANCE_HEADER_HEIGHT)
        .flex_none()
        .items_center()
        .gap(px(8.))
        .border_b_1()
        .border_color(c.border)
        .child(
            labelled_compact_icon_button(
                c,
                "library-back",
                lucide_gpui::icon!(chevron_left),
                t!("common.back"),
            )
            .w(px(29.))
            .h(px(34.))
            .rounded_full()
            .on_click(cx.listener(|this, _, _, cx| {
                let return_home = cx.update_global(|state: &mut ManagePageState, _| {
                    std::mem::take(&mut state.enter_from_home)
                });
                this.set_tab(ManageTab::Overview, cx);
                if return_home {
                    crate::ui::navigation::set_route(cx, AppRoute::Home);
                }
            })),
        )
        .child(
            ghost_control(c, "library-select-instance")
                .min_w(px(0.))
                .max_w(relative(0.60))
                .h(px(44.))
                .px(px(8.))
                .rounded(px(12.))
                .gap(px(10.))
                .flex_shrink()
                .child(crate::ui::components::instance::art(
                    version,
                    px(32.),
                    px(7.),
                ))
                .child(
                    v_stack()
                        .min_w(px(0.))
                        .gap(px(1.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(17.))
                                .line_height(px(20.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(version.display_name()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.))
                                .line_height(px(15.))
                                .font_weight(FontWeight::NORMAL)
                                .text_color(c.text_secondary)
                                .child(metadata),
                        ),
                )
                .child(themed_icon(
                    lucide_gpui::icon!(chevron_down),
                    14.,
                    c.text_secondary,
                ).flex_none())
                .on_click(|event, _, cx| {
                    if event.standard_click() {
                        crate::ui::main_window::show_launcher(cx);
                    }
                }),
        )
        .child(div().flex_1().min_w(px(0.)))
        .child(
            h_stack()
                .items_center()
                .gap(px(6.))
                .flex_none()
                .child(
                    labelled_compact_icon_button(
                        c,
                        "manage-instance-directory",
                        lucide_gpui::icon!(folder_open),
                        t!("Library.open"),
                    )
                    .size(px(36.))
                    .rounded_full()
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(entry) = cx.global::<ManagePageState>().selected() {
                            this.instance_menu = Some(InstanceMenu::Locations(entry.path.clone()));
                            cx.notify();
                        }
                    })),
                )
                .child(
                    labelled_compact_icon_button(
                        c,
                        "instance-menu",
                        lucide_gpui::icon!(ellipsis),
                        t!("Library.more"),
                    )
                    .size(px(36.))
                    .rounded_full()
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(entry) = cx.global::<ManagePageState>().selected() {
                            this.instance_menu = Some(InstanceMenu::Actions(entry.path.clone()));
                            cx.notify();
                        }
                    })),
                )
                .child(
                    flat_action(c, "manage-launch-version", false)
                        .h(px(34.))
                        .px(px(15.))
                        .gap(px(8.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(filled_play(15., c.text_primary))
                        .child(t!("Sidebar.launch"))
                        .on_click(cx.listener(|this, _, _, cx| this.launch_selected_version(cx))),
                ),
        )
}

pub(super) fn render_tab_bar(
    c: &ThemeColors,
    state: &ManagePageState,
    cx: &mut Context<ManagePageView>,
) -> Tabs {
    use ManageTab::*;
    let tabs = [
        (Overview, t!("Dock.instances")),
        (Map, t!("ManagePage.tabs.maps")),
        (Mod, t!("ManagePage.tabs.mods")),
        (ResourcePack, t!("ManagePage.tabs.resource")),
        (SkinPack, t!("ManagePage.tabs.skins")),
        (Cape, t!("ManagePage.tabs.capes")),
        (Server, t!("ManagePage.tabs.servers")),
        (Screenshot, t!("ManagePage.tabs.screenshots")),
        (Statistics, t!("ManagePage.tabs.statistics")),
        (VersionSettings, t!("ManagePage.tabs.instance_settings")),
    ]
    .into_iter()
    .filter(|(tab, _)| *tab != Cape || state.version_config.enable_cosmetics)
    .collect::<Vec<_>>();
    let items = tabs
        .into_iter()
        .map(|(tab, label)| {
            let view = cx.entity().downgrade();
            TabItem::new(
                format!("instance-{}", tab.index()),
                label,
                state.tab == tab,
                move |_, cx| {
                    let _ = view.update(cx, |view, cx| view.set_tab(tab, cx));
                },
            )
            .guide_target((tab == Overview).then_some(crate::ui::onboarding::targets::Target::LibraryInstances))
        })
        .collect();
    Tabs::new("instance-tabs", &c.system_actions(), items)
        .section_tabs()
        .library_section_spacing()
        .interruptible_indicator()
}

pub(super) fn library_segmented_colors(c: &ThemeColors) -> ThemeColors {
    // These filters are one grouped control, not independent accent buttons.
    ThemeColors {
        paper: c.surface,
        accent_wash: c.paper,
        ..*c
    }
}

pub(super) fn render_pack_subtype_switch(
    colors: &ThemeColors,
    state: &ManagePageState,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let view_handle = cx.entity().downgrade();

    Tabs::new(
        "manage-pack-subtype-tabs",
        &library_segmented_colors(colors),
        vec![
            TabItem::new(
                "manage-pack-resource",
                t!("Import.resourcePacks"),
                state.pack_subtype == ManagePackSubtype::Resource,
                {
                    let view_handle = view_handle.clone();
                    move |_window, cx| {
                        let _ = view_handle.update(cx, |this, cx| {
                            this.set_pack_subtype(ManagePackSubtype::Resource, cx);
                        });
                    }
                },
            ),
            TabItem::new(
                "manage-pack-behavior",
                t!("Import.behaviorPacks"),
                state.pack_subtype == ManagePackSubtype::Behavior,
                move |_window, cx| {
                    let _ = view_handle.update(cx, |this, cx| {
                        this.set_pack_subtype(ManagePackSubtype::Behavior, cx);
                    });
                },
            ),
        ],
    )
    .height(px(36.))
    .item_width(px(63.))
    .reference_segment()
    .embedded()
    .into_any_element()
}

pub(super) fn render_toolbar_search_input(
    input: &Entity<InputState>,
    colors: &ThemeColors,
    cx: &App,
) -> AnyElement {
    let focus = input.read(cx).focus_handle(cx);
    let ring = colors.system_actions().accent_text;
    div()
        .id("library-search-surface")
        .w_full()
        .h(px(39.))
        .px(px(11.))
        .rounded(px(10.))
        .border_1()
        .border_color(colors.border)
        .bg(colors.canvas_field)
        .track_focus(&focus)
        .focus(move |field| field.border_color(ring))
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
                    themed_icon(lucide_gpui::icon!(search), 15., colors.text_secondary).mr(px(4.)),
                ),
        )
        .into_any_element()
}

pub(super) fn render_gdk_dropdown(
    colors: &ThemeColors,
    state: &ManagePageState,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let names = crate::ui::components::gdk_player::index(cx);
    let rows = state.gdk_users.iter().map(|user| crate::ui::components::gdk_player::directory(
        names, user.folder_name.as_ref(), user.directory_evidence,
    )).collect();
    let preferred = if state.selected_gdk_user.as_ref().is_some_and(|selected| {
        state.gdk_users.iter().any(|user| user.folder_name == *selected)
    }) {
        state.selected_gdk_user.clone()
    } else {
        preferred_gdk_user(&state.gdk_users, state.tab)
    };
    let view = cx.entity().downgrade();
    crate::ui::components::gdk_player::picker(
        colors, px(204.), rows, preferred.as_deref(), !state.gdk_users_loading,
        move |cx| { let _ = view.update(cx, |view, cx| view.recheck_player_directories(cx)); },
        |folder, cx| {
            cx.update_global(|state: &mut ManagePageState, _cx| {
                if state.selected_gdk_user.as_ref() != Some(&folder)
                    && state.gdk_users.iter().any(|user| user.folder_name == folder)
                {
                    state.selected_gdk_user = Some(folder);
                    state.selected_asset_keys.clear();
                    state.asset_selection_mode = false;
                }
            });
        },
    )
}

pub(super) fn should_render_gdk_dropdown(
    state: &ManagePageState,
    version: &ManagedVersionEntry,
) -> bool {
    is_gdk_user_scoped_tab(state.tab) && version.is_gdk()
}

fn sort_control(c: &ThemeColors, state: &ManagePageState, cx: &mut Context<ManagePageView>) -> Div {
    use ManageAssetSortKey::{Date, Name, Size};
    let options = [
        (Name, false, t!("Library.name_asc")),
        (Name, true, t!("Library.name_desc")),
        (Date, true, t!("Library.date_desc")),
        (Date, false, t!("Library.date_asc")),
        (Size, true, t!("Library.size_desc")),
        (Size, false, t!("Library.size_asc")),
    ];
    let selected = options
        .iter()
        .position(|(key, desc, _)| *key == state.asset_sort_key && *desc == state.asset_sort_desc)
        .unwrap_or(0);
    let weak = cx.entity().downgrade();
    let control_colors = ThemeColors {
        border: transparent_black(),
        ..*c
    };
    let select = Dropdown::new(
        "manage-sort",
        &control_colors,
        px(130.),
        options[selected].2.clone(),
        options
            .iter()
            .map(|(_, _, label)| DropdownOption::from(label.clone()))
            .collect(),
        selected,
        true,
        move |i, _, cx| {
            let Some((key, desc, _)) = options.get(i) else {
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                cx.update_global(|s: &mut ManagePageState, _| {
                    s.asset_sort_key = *key;
                    s.asset_sort_desc = *desc;
                });
                this.reset_asset_list_view();
                cx.notify();
            });
        },
    )
    .with_height(px(36.))
    .rounded(px(10.))
    .align_menu_end();
    h_stack().items_center().flex_none().child(select)
}

fn open_cloud_saves(view: &ManagePageView, window: &mut Window, cx: &mut Context<ManagePageView>) {
    use crate::ui::components::gdk_player;
    use crate::ui::window::cloud_saves::{self, LocalPlayer, LocalWorld};

    let state = cx.global::<ManagePageState>();
    if state.tab != ManageTab::Map {
        return;
    }
    let Some(version) = state.selected() else {
        return;
    };
    let user = if version.is_gdk() { state.selected_gdk_user.clone() } else { None };
    let players = if version.is_gdk() {
        let index = gdk_player::index(cx);
        state.gdk_users.iter().filter_map(|entry| LocalPlayer::new(
            entry.folder_name.clone(), entry.directory_evidence,
            gdk_player::directory(index, &entry.folder_name, entry.directory_evidence).compact(),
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
    c: &ThemeColors,
    state: &ManagePageState,
    cx: &mut Context<ManagePageView>,
) -> Div {
    let row = h_stack().flex_none().items_center().gap(px(6.));
    let button = |id: &'static str, label: SharedString| {
        flat_action(c, id, false)
            .h(px(36.))
            .px(px(12.))
            .child(label)
    };
    let selection_control = |id, cx: &mut Context<ManagePageView>| {
        button(id, if state.asset_selection_mode { t!("ManagePage.finish_mod_selection") }
            else { t!("ManagePage.select_mods") })
            .on_click(cx.listener(|_, _, _, cx| {
                cx.update_global(|state: &mut ManagePageState, _| {
                    state.asset_selection_mode = !state.asset_selection_mode;
                    state.selected_asset_keys.clear();
                });
                cx.notify();
            }))
    };
    match state.tab {
        ManageTab::Overview | ManageTab::Statistics | ManageTab::VersionSettings => row,
        ManageTab::Mod => row
            .child(selection_control("manage-select-mods", cx))
            .child(
                flat_action(c, "manage-import-mods", false)
                    .child(themed_icon(lucide_gpui::icon!(upload), 15., c.text_primary))
                    .child(t!("Library.import_asset"))
                    .on_click(cx.listener(|this, _, w, cx| this.import_assets(w, cx))),
            ),
        ManageTab::ResourcePack | ManageTab::Map => row
            .child(sort_control(c, state, cx))
            .when(state.tab == ManageTab::Map && !state.asset_selection_mode, |row| {
                row.child(flat_action(c, "manage-cloud-saves", false)
                    .child(themed_icon(lucide_gpui::icon!(cloud), 16., c.text_secondary))
                    .child(t!("CloudSaves.title"))
                    .on_click(cx.listener(|view, _, w, cx| open_cloud_saves(view, w, cx))))
            })
            .child(selection_control(
                if state.tab == ManageTab::Map { "manage-select-maps" } else { "manage-select-packs" },
                cx,
            ))
            .when(state.asset_selection_mode && transfer::can_transfer_selection(state, cx), |row| {
                row.child(button("manage-transfer-assets", t!("AccountTransfer.menu"))
                    .on_click(cx.listener(|this, _, _, cx| this.request_transfer(None, cx))))
            })
            .child(if state.asset_selection_mode {
                flat_action(c, "manage-delete-selected-assets", false)
                    .h(px(36.)).px(px(12.))
                    .text_color(c.danger)
                    .child(themed_icon(lucide_gpui::icon!(trash_2), 15., c.danger))
                    .child(t!("AssetManager.delete_selected"))
                    .tab_stop(!state.selected_asset_keys.is_empty())
                    .opacity(if state.selected_asset_keys.is_empty() { 0.52 } else { 1. })
                    .when(!state.selected_asset_keys.is_empty(), |button| {
                        button.on_click(cx.listener(|this, _, _, cx| this.request_delete_selected_assets(cx)))
                    })
            } else {
                flat_action(c, "manage-import-assets", false)
                    .child(themed_icon(lucide_gpui::icon!(upload), 15., c.text_secondary))
                    .child(t!("Library.import_asset"))
                    .on_click(cx.listener(|this, _, w, cx| this.import_assets(w, cx)))
            }),
        ManageTab::SkinPack | ManageTab::Cape => row
            .child(sort_control(c, state, cx))
            .child(if state.selected_asset_keys.is_empty() {
                flat_action(c, "manage-import-assets", false)
                    .child(themed_icon(
                        lucide_gpui::icon!(upload),
                        15.,
                        c.text_secondary,
                    ))
                    .child(t!("Library.import_asset"))
                    .on_click(cx.listener(|this, _, w, cx| this.import_assets(w, cx)))
            } else {
                button("manage-delete-assets", t!("common.delete"))
                    .text_color(c.danger)
                    .on_click(cx.listener(|this, _, _, cx| this.request_delete_selected_assets(cx)))
            }),
        ManageTab::Screenshot => row
            .when(state.screenshots_error.is_some(), |row| row.child(
                button("manage-retry-screenshots", t!("common.refresh"))
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_screenshots(cx))),
            ))
            .child(selection_control("manage-select-screenshots", cx))
            .child(if state.asset_selection_mode {
                let enabled = !state.selected_asset_keys.is_empty() && !state.screenshots_loading;
                flat_action(c, "manage-delete-selected-screenshots", false)
                    .h(px(36.)).px(px(12.)).text_color(c.danger)
                    .child(themed_icon(lucide_gpui::icon!(trash_2), 15., c.danger))
                    .child(t!("AssetManager.delete_selected"))
                    .tab_stop(enabled).when(!enabled, |button| button.opacity(0.52))
                    .when(enabled, |button| button.on_click(cx.listener(|this, _, _, cx| {
                        this.request_delete_selected_screenshots(cx);
                    })))
            } else {
                flat_action(c, "manage-screenshot-directory", false)
                .child(themed_icon(lucide_gpui::icon!(folder_open), 15., c.text_primary))
                .child(t!("ManagePage.screenshot_directory"))
                .on_click(cx.listener(|this, _, _, cx| this.open_screenshots_directory(cx)))
            }),

        ManageTab::Server => row
            .child(
                crate::ui::components::tooltip::Tooltip::new(t!("common.refresh")).attach(
                    crate::ui::components::button::icon_action_with_hover(
                        c, "manage-refresh-servers", lucide_gpui::icon!(refresh_cw),
                        Some(c.surface_hover),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_servers(cx))),
                ),
            )
            .child(
                flat_action(c, "manage-add-server", false)
                    .child(themed_icon(lucide_gpui::icon!(plus), 15., c.text_primary))
                    .child(t!("ManagePage.server_add"))
                    .on_click(cx.listener(|this, _, w, cx| this.open_add_server_dialog(w, cx))),
            ),
    }
}

pub(super) fn asset_selection_mark(c: &ThemeColors, selected: bool) -> Div {
    center().size(px(18.)).flex_none().rounded(px(4.)).border_1()
        .border_color(if selected { c.accent } else { c.border })
        .when(selected, |check| check.bg(c.accent_wash)
            .child(themed_icon(lucide_gpui::icon!(check), 11., c.accent_text)))
}

pub(super) fn render_mod_batch_actions(
    c: &ThemeColors,
    state: &ManagePageState,
    cx: &mut Context<ManagePageView>,
) -> Div {
    let count = state.selected_asset_keys.len().to_string();
    h_stack()
        .flex_none()
        .min_h(px(36.))
        .px(px(9.))
        .gap(px(8.))
        .items_center()
        .rounded(px(7.))
        .bg(c.surface)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(t!("ManagePage.mod_selection_count", count = &count)),
        )
        .child(
            ghost_button(
                c,
                "clear-mod-selection",
                t!("ManagePage.mod_clear_selection"),
            )
            .h(px(30.))
            .on_click(|_, _, cx| {
                cx.update_global(|state: &mut ManagePageState, _| {
                    state.selected_asset_keys.clear()
                });
            }),
        )
        .child(
            ghost_button(c, "delete-selected-mods", t!("common.delete"))
                .h(px(30.))
                .text_color(c.danger)
                .on_click(cx.listener(|this, _, _, cx| this.request_delete_selected_assets(cx))),
        )
}
