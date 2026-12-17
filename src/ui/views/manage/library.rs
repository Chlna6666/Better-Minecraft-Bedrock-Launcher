use super::state::LibrarySort;
use super::*;
use crate::ui::components::{icon::themed_icon, instance::art, tooltip::Tooltip};
use std::path::Path;

pub(super) const ROW_HEIGHT: f32 = 77.;
const LOCATION_ROW_HEIGHT: f32 = 76.;

pub(super) fn render(
    view: &mut ManagePageView,
    colors: &ThemeColors,
    state: &ManagePageState,
    inset: Pixels,
    window: &mut Window,
    entrance: Option<super::tab_body::PanelEntrance>,
    cx: &mut Context<ManagePageView>,
) -> Div {
    if matches!(
        view.version_list_cache.refresh(state),
        VersionListRefresh::QueryChanged
    ) {
        view.version_scroll_handle.set_offset(point(px(0.), px(0.)));
    }
    let indices = view.version_list_cache.filtered_indices();
    let scroll = view.version_scroll_handle.clone();
    let list = if state.loading && state.versions.is_empty() {
        render_manage_loading_rows(colors, window.viewport_size().height, true, cx)
    } else {
        library_list(colors, state, indices, scroll, cx)
    };
    let list = match entrance {
        Some(track) => track.paint(list),
        None => list,
    };
    v_stack()
        .size_full()
        .pt(px(12.))
        .px(inset)
        .min_w(px(0.))
        .min_h(px(0.))
        .gap(px(12.))
        .on_drag_move::<ExternalPaths>(cx.listener(
            |view, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                let paths = event.drag(cx).paths().to_vec();
                view.update_drop_hover(ManageDropTarget::Versions, &paths, cx);
            },
        ))
        .on_drop(cx.listener(|view, paths: &ExternalPaths, window, cx| {
            view.import_dropped_versions(paths.paths(), window, cx);
            cx.stop_propagation();
        }))
        .child(toolbar(colors, state, cx).mt(px(8.)))
        .when_some(state.error.clone(), |page, error| {
            page.child(
                div()
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(colors.danger.alpha(0.12))
                    .text_size(px(13.))
                    .text_color(colors.danger)
                    .child(error),
            )
        })
        .child(list)
}

fn show_catalog(window: &mut Window, cx: &mut App) {
    use crate::ui::views::download::{select_tab, state::DownloadTab};
    crate::ui::navigation::set_route(cx, AppRoute::Download);
    select_tab(DownloadTab::Game, window, cx);
}

fn toolbar(colors: &ThemeColors, state: &ManagePageState, cx: &mut Context<ManagePageView>) -> Div {
    let action_colors = colors.system_actions();
    let sorts = [
        (LibrarySort::Recent, t!("TopNav.sort_recent")),
        (LibrarySort::Name, t!("Library.name_asc")),
        (LibrarySort::PlayTime, t!("TopNav.sort_playtime")),
    ];
    let selected = sorts
        .iter()
        .position(|(key, _)| *key == state.library_sort)
        .unwrap_or(0);
    let weak = cx.entity().downgrade();
    let sort = Dropdown::new(
        "library-sort",
        colors,
        px(106.),
        sorts[selected].1.clone(),
        sorts
            .iter()
            .map(|(_, label)| DropdownOption::from(label.clone()))
            .collect(),
        selected,
        true,
        move |index, _, cx| {
            if let Some((key, _)) = sorts.get(index) {
                let changed = cx.update_global(|state: &mut ManagePageState, _| {
                    if state.library_sort == *key {
                        return false;
                    }
                    state.library_sort = *key;
                    true
                });
                if changed {
                    let _ = weak.update(cx, |view, cx| {
                        view.version_scroll_handle.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    });
                }
            }
        },
    )
    .with_height(px(39.));
    h_stack()
        .flex_none()
        .w_full()
        .min_w(px(0.))
        .items_center()
        .flex_wrap()
        .gap(px(10.))
        .pt(px(4.))
        .pb(px(8.))
        .child(
            h_stack()
                .flex_1()
                .min_w(px(240.))
                .items_center()
                .gap(px(10.))
                .when_some(state.search_input.as_ref(), |head, input| {
                    head.child(
                        div()
                            .w(px(230.))
                            .min_w(px(120.))
                            .child(render_toolbar_search_input(input, colors, cx)),
                    )
                })
                .child(sort),
        )
        .child(
            h_stack()
                .ml_auto()
                .items_center()
                .gap(px(10.))
                .flex_none()
                .child(
                    flat_action(colors, "library-import", false)
                        .child(themed_icon(
                            lucide_gpui::icon!(upload),
                            15.,
                            colors.text_primary,
                        ))
                        .child(t!("Library.local_import"))
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.import_version_package(window, cx)
                        })),
                )
                .child(
                    flat_action(&action_colors, "library-install", true)
                        .child(themed_icon(
                            lucide_gpui::icon!(plus),
                            15.,
                            action_colors.btn_primary_text,
                        ))
                        .child(t!("Library.install_version"))
                        .on_click(|_, window, cx| show_catalog(window, cx)),
                ),
        )
}

struct LibraryLocation {
    path: SharedString,
    instance_count: String,
}

impl LibraryLocation {
    fn read(versions: &[ManagedVersionEntry]) -> Self {
        let root = crate::utils::file_ops::bmcbl_subdir("versions");
        let instance_count = versions
            .iter()
            .filter(|version| Path::new(version.path.as_ref()).parent() == Some(root.as_path()))
            .count()
            .to_string();
        Self {
            path: root.to_string_lossy().into_owned().into(),
            instance_count,
        }
    }
}

fn library_list(
    colors: &ThemeColors,
    state: &ManagePageState,
    indices: Rc<[usize]>,
    scroll: ScrollHandle,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let version_count = indices.len();
    let versions = state.versions.clone();
    let current = state.selected().map(|instance| instance.path.clone());
    let showing_search = !state.search_query.trim().is_empty();
    let library = LibraryLocation::read(&versions);
    let colors = *colors;
    let event_scroll = scroll.clone();
    // The final two list cells form the in-flow library location section. Because
    // they belong to the same scroll owner as the versions they do not shrink the
    // usable viewport or leave an unreachable frozen footer on small windows.
    let slots = version_count.max(1) + 2;
    uniform_list(
        "manage-version-list",
        slots,
        cx.processor(move |_, range: std::ops::Range<usize>, window, cx| {
            let wide = window.viewport_size().width >= px(775.);
            range
                .map(|index| {
                    let row = if index < version_count {
                        let instance = &versions[indices[index]];
                        instance_row(
                            &colors,
                            instance,
                            current.as_ref() == Some(&instance.path),
                            index > 0,
                            wide,
                            cx,
                        )
                    } else if version_count == 0 && index == 0 {
                        empty_row(&colors, showing_search)
                    } else if index == slots - 2 {
                        v_stack()
                            .size_full()
                            .justify_end()
                            .pb(px(9.))
                            .child(
                                div()
                                    .text_size(px(17.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(t!("Library.location")),
                            )
                            .into_any_element()
                    } else {
                        location_row(&colors, &library).into_any_element()
                    };
                    div()
                        .w_full()
                        .h(px(ROW_HEIGHT))
                        .min_w(px(0.))
                        .flex_none()
                        .child(row)
                })
                .collect()
        }),
    )
    .with_sizing_behavior(ListSizingBehavior::Auto)
    .with_item_height(px(ROW_HEIGHT))
    .track_scroll(UniformListScrollHandle::with_base_handle(scroll))
    .w_full()
    .flex_1()
    .min_h(px(0.))
    .min_w(px(0.))
    .on_scroll_wheel(move |event, window, cx| {
        clamp_scroll_at_edges(&event_scroll, event, window, cx)
    })
    .into_any_element()
}

fn player_time(instance: &ManagedVersionEntry) -> (SharedString, SharedString) {
    let seconds = instance.game_info.total_play_time;
    let hours = if seconds == 0 {
        "0".into()
    } else {
        format!("{:.1}", seconds as f64 / 3_600.)
    };
    let elapsed = t!("ManagePage.stats_hours", hours = &hours);
    let last = instance.game_info.last_play_time.map_or_else(
        || t!("ManagePage.stats_never_launched"),
        |time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
                .into()
        },
    );
    (elapsed, last)
}

fn instance_row(
    c: &ThemeColors,
    instance: &ManagedVersionEntry,
    selected: bool,
    separated: bool,
    wide: bool,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let key = |prefix: &'static str| (ElementId::from(prefix), instance.path.clone());
    let main = instance.clone();
    let settings = instance.clone();
    let more = instance.clone();
    let launch = instance.clone();
    let icon_target = instance.path.clone();
    let (elapsed, last) = player_time(instance);
    let played = format!("{elapsed} · {last}");
    let channel = if instance.is_preview() {
        t!("common.preview")
    } else {
        t!("common.release")
    };
    let mut subtitle = format!("{} · {channel}", instance.subtitle());
    for loader in instance.mod_loaders.iter() {
        subtitle.push_str(" · ");
        subtitle.push_str(loader.name.as_ref());
    }
    let ink = c.text_primary;
    let actions = c.system_actions();
    let edit = Tooltip::new(t!("TopNav.edit_icon")).attach(
        div()
            .id(key("library-edit-icon"))
            .group("library-instance-art")
            .relative()
            .size(px(40.))
            .flex_none()
            .rounded(px(8.))
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(|s| {
                s.shadow(vec![BoxShadow {
                    color: actions.accent_text,
                    blur_radius: px(0.),
                    spread_radius: px(1.),
                    offset: point(px(0.), px(0.)),
                }])
            })
            .child(art(instance, px(40.), px(8.)))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(8.))
                    .bg(rgba(0x15181c88))
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(0.)
                    .group_hover("library-instance-art", |s| s.opacity(1.))
                    .child(themed_icon(lucide_gpui::icon!(pencil), 16., Hsla::white())),
            )
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                crate::ui::main_window::show_instance_icon_for(icon_target.clone(), cx);
            }),
    );
    Tooltip::new(format!(
        "{} · {subtitle} · {played}",
        instance.display_name()
    ))
    .attach(
        h_stack()
            .id(key("library-instance-row"))
            .group("library-instance-row-hover")
            .w_full()
            .h(px(ROW_HEIGHT))
            .min_w(px(0.))
            .px(px(6.))
            .gap(px(15.))
            .items_center()
            .when(separated, |row| row.border_t_1().border_color(c.border))
            .cursor_pointer()
            .tab_index(0)
            .hover(|s| s.bg(c.surface))
            .active(|s| s.bg(c.surface_hover))
            .focus_visible(|s| s.underline().text_color(c.accent_text))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.select_version(main.folder.clone(), cx);
            }))
            .child(edit)
            .child(
                v_stack()
                    .flex_1()
                    .min_w(px(0.))
                    .gap(px(1.))
                    .child(
                        h_stack()
                            .min_w(px(0.))
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(14.))
                                    .line_height(px(18.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ink)
                                    .group_hover("library-instance-row-hover", |label| {
                                        label.text_color(actions.accent_text)
                                    })
                                    .child(instance.display_name()),
                            )
                            .when(selected, |title| {
                                title.child(
                                    div()
                                        .flex_none()
                                        .px(px(9.))
                                        .py(px(3.))
                                        .rounded(px(7.))
                                        .bg(actions.accent_wash)
                                        .text_color(actions.accent_text)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_size(px(12.))
                                        .line_height(px(18.))
                                        .child(t!("TopNav.current")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(c.text_secondary)
                            .child(subtitle),
                    )
                    .when(!wide, |details| {
                        details.child(
                            div()
                                .truncate()
                                .text_size(px(11.))
                                .line_height(px(14.))
                                .text_color(c.text_secondary)
                                .child(played.clone()),
                        )
                    }),
            )
            .when(wide, |row| {
                row.child(
                    div()
                        .max_w(px(244.))
                        .truncate()
                        .text_size(px(13.))
                        .text_color(c.text_secondary)
                        .child(played),
                )
            })
            .child(
                h_stack()
                    .items_center()
                    .gap(px(4.))
                    .flex_none()
                    .child(
                        labelled_compact_icon_button(
                            c,
                            key("library-settings"),
                            lucide_gpui::icon!(sliders_horizontal),
                            t!("Library.preferences"),
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            if !select_for(&settings, cx) {
                                return;
                            }
                            view.set_tab(ManageTab::VersionSettings, cx);
                        })),
                    )
                    .child(
                        labelled_compact_icon_button(
                            c,
                            key("library-more"),
                            lucide_gpui::icon!(ellipsis),
                            t!("Library.more"),
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            // Opening commands on a row must not change the Home selection.
                            view.instance_menu = Some(InstanceMenu::Actions(more.path.clone()));
                            cx.notify();
                        })),
                    )
                    .child(
                        flat_action(&c.system_actions(), key("library-launch"), selected)
                            .child(filled_play(
                                15.,
                                if selected {
                                    c.system_actions().btn_primary_text
                                } else {
                                    ink
                                },
                            ))
                            .child(t!("Sidebar.launch"))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                if cx
                                    .global::<ManagePageState>()
                                    .versions
                                    .iter()
                                    .any(|v| v.path == launch.path)
                                {
                                    launch.launch(None, cx);
                                }
                            }),
                    ),
            ),
    )
    .into_any_element()
}

fn select_for(instance: &ManagedVersionEntry, cx: &mut App) -> bool {
    cx.update_global(|state: &mut ManagePageState, _| {
        state.select(&instance.folder, &instance.path)
            && state
                .selected()
                .is_some_and(|selected| selected.path == instance.path)
    })
}

fn empty_row(colors: &ThemeColors, searching: bool) -> AnyElement {
    h_stack()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(10.))
        .child(
            div()
                .text_size(px(13.))
                .text_color(colors.text_secondary)
                .child(if searching {
                    t!("Dock.no_matches")
                } else {
                    t!("ManagePage.no_versions_hint")
                }),
        )
        .when(!searching, |row| {
            row.child(
                ghost_button(
                    colors,
                    "library-empty-download",
                    t!("Library.install_version"),
                )
                .on_click(|_, window, cx| show_catalog(window, cx)),
            )
        })
        .into_any_element()
}

fn location_row(colors: &ThemeColors, location: &LibraryLocation) -> Div {
    let label = t!("ManagePage.active_count", count = &location.instance_count);
    let path = format!("{} · {label}", location.path);
    div()
        .w_full()
        .h(px(LOCATION_ROW_HEIGHT - 3.))
        .px(px(13.))
        .rounded(px(17.))
        .border_1()
        .border_color(colors.border)
        .bg(colors.paper)
        .flex()
        .items_center()
        .gap(px(11.))
        .child(
            center()
                .size(px(38.))
                .flex_none()
                .rounded(px(9.))
                .bg(colors.surface)
                .child(themed_icon(
                    lucide_gpui::icon!(folder),
                    18.,
                    colors.text_secondary,
                )),
        )
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(t!("Library.builtin")),
                )
                .child(
                    Tooltip::new(path.clone()).attach(
                        div()
                            .id("library-builtin-path")
                            .truncate()
                            .text_size(px(12.))
                            .text_color(colors.text_secondary)
                            .child(path),
                    ),
                ),
        )
        .child(
            ghost_button(
                colors,
                "library-manage-directories",
                t!("Library.manage_directories"),
            )
            .text_color(colors.accent_text)
            .on_click(|_, _, cx| {
                use crate::ui::views::settings::state::{SettingsPageState, SettingsTab};
                cx.update_global(|state: &mut SettingsPageState, _| state.tab = SettingsTab::Game);
                crate::ui::navigation::set_route(cx, AppRoute::Settings);
            }),
        )
}
