use super::*;

impl ManagePageView {
    pub(super) fn backup_map_asset(&mut self, asset: ManageAssetEntry, cx: &mut Context<Self>) {
        let map_name = asset.display_name.to_string();
        let folder_path = asset.file_path.to_string();
        cx.spawn(async move |_handle, cx| {
            let result = crate::tasks::runtime::blocking::run(
                crate::tasks::runtime::BlockingTaskOptions::hidden("备份地图"),
                move || data::backup_map(&folder_path, &map_name),
            )
            .await;

            let _ = cx.update(|cx| match result {
                Ok(path) => {
                    let _i18n = cx.global::<I18n>();
                    toast::success(cx, t!("ManagePage.map_backup_created", path = path));
                }
                Err(error) => {
                    toast::error(cx, SharedString::from(error));
                }
            });
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn export_map_asset(
        &mut self,
        asset: ManageAssetEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.defer(cx, move |_window, cx| {
            let default_file_name = format!("{}.mcworld", asset.display_name);
            let Some(target) = pick_save_path("Minecraft World", &["mcworld"], &default_file_name)
            else {
                return;
            };

            let folder_path = asset.file_path.to_string();
            cx.spawn(async move |cx| {
                let result = crate::tasks::runtime::blocking::run(
                    crate::tasks::runtime::BlockingTaskOptions::hidden("导出地图"),
                    move || data::export_map(&folder_path, &target),
                )
                .await;

                cx.update(|cx| match result {
                    Ok(()) => {
                        let _i18n = cx.global::<I18n>();
                        toast::success(cx, t!("ManagePage.map_exported"));
                    }
                    Err(error) => {
                        toast::error(cx, SharedString::from(error));
                    }
                })?;
                Ok::<(), anyhow::Error>(())
            })
            .detach();
        });
    }
}

const MAP_CARD_MIN_WIDTH: f32 = 265.;
pub(super) const MAP_CARD_GAP: f32 = 18.;
pub(super) const MAP_CARD_ROW_PITCH: f32 = 300.;
pub(super) const MAP_CARD_THUMBNAIL_HEIGHT: f32 = 170.;

pub(super) fn map_grid_geometry(width: f32) -> (usize, f32) {
    // The grid has stable columns: search results do not stretch a single map
    // or the final incomplete row into a full-width banner.
    let columns = (((width + MAP_CARD_GAP) / (MAP_CARD_MIN_WIDTH + MAP_CARD_GAP)).floor() as usize)
        .clamp(1, 3);
    let card_width = ((width - MAP_CARD_GAP * (columns - 1) as f32) / columns as f32).max(1.);
    (columns, card_width)
}

pub(super) fn render_map_loading(
    colors: &ThemeColors,
    viewport: Size<Pixels>,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let (columns, width) = map_grid_geometry(asset_content_width(viewport.width));
    render_manage_loading_grid(
        colors,
        viewport.height,
        columns,
        width,
        MAP_CARD_ROW_PITCH,
        MAP_CARD_GAP,
        MAP_CARD_THUMBNAIL_HEIGHT,
        cx,
    )
}

pub(super) fn render_map_grid(
    colors: &ThemeColors,
    version: &ManagedVersionEntry,
    state: &ManagePageState,
    indices: &[usize],
    scroll: &ScrollHandle,
    width: f32,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let (columns, column_width) = map_grid_geometry(width);
    let count = indices.len().div_ceil(columns);
    let indices = indices.to_vec();
    let assets = state.assets.clone();
    let selecting = state.asset_selection_mode;
    let selected: HashSet<_> = state.selected_asset_keys.iter().cloned().collect();
    let colors = colors.clone();
    let version = version.clone();
    uniform_list(
        "manage-map-grid",
        count,
        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
            let current = this.thumbnails.assets(&assets);
            range
                .map(|row| {
                    let start = row * columns;
                    h_stack()
                        .w_full()
                        .h(px(MAP_CARD_ROW_PITCH))
                        .pb(px(MAP_CARD_GAP))
                        .gap(px(MAP_CARD_GAP))
                        .children(
                            indices[start..(start + columns).min(indices.len())]
                                .iter()
                                .filter_map(|index| current_asset(&assets, &current, *index))
                                .filter(|asset| matches!(asset.kind, state::ManageAssetKind::Map))
                                .map(|asset| {
                                    let preview = this.thumbnails.asset(
                                        asset,
                                        ThumbnailRole::Map,
                                        &colors,
                                        cx,
                                    );
                                    div().w(px(column_width)).flex_none().h_full().child(
                                        render_map_card(
                                            &colors,
                                            &version,
                                            asset,
                                            selecting,
                                            selecting && selected.contains(&asset.key),
                                            preview,
                                            cx,
                                        ),
                                    )
                                }),
                        )
                })
                .collect()
        }),
    )
    .with_sizing_behavior(ListSizingBehavior::Auto)
    .with_item_height(px(MAP_CARD_ROW_PITCH))
    .track_scroll(UniformListScrollHandle::with_base_handle(scroll.clone()))
    .size_full()
    .min_h(px(0.))
    .min_w(px(0.))
    .into_any_element()
}

pub(super) fn open_map_workbench(
    version: ManagedVersionEntry,
    asset: ManageAssetEntry,
    window: &Window,
    cx: &mut App,
) {
    crate::ui::window::map_viewer::open(
        Some(crate::ui::window::map_viewer::Init {
            version: Some(version),
            world_path: std::path::PathBuf::from(asset.file_path.as_ref()),
            world_name: asset.display_name,
            initial_mode: bedrock_map_render::RenderMode::SurfaceBlocks,
        }),
        window,
        cx,
    );
}

fn render_map_card(
    c: &ThemeColors,
    version: &ManagedVersionEntry,
    asset: &ManageAssetEntry,
    selecting: bool,
    selected: bool,
    preview: AnyElement,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    use crate::ui::components::icon::themed_icon;
    let map_id = asset.key.clone();
    let open = {
        let key = map_id.clone();
        let version = version.clone();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            if let Some(asset) = resolve_asset_by_key(cx.global::<ManagePageState>(), &key) {
                open_map_workbench(version.clone(), asset, window, cx);
            }
        }
    };

    let crumbs = [asset.size_label.as_ref(), asset.modified_label.as_ref()]
        .into_iter()
        .flatten()
        .map(|text| text.as_ref())
        .collect::<Vec<&str>>()
        .join(" · ");
    let menu_view = cx.entity().downgrade();
    let menu_key = map_id.clone();
    let edit_view = cx.entity().downgrade();
    let edit_key = map_id.clone();
    let workbench_label = t!("Dock.workspace");
    let mut choices = vec![
        DropdownOption::from(t!("LauncherSettings.logs.open")),
        DropdownOption::from(t!("MapViewer.menu.create_full_backup")),
        DropdownOption::from(t!("MapViewer.export")),
    ];
    let can_transfer = transfer::can_transfer_asset(cx.global::<ManagePageState>(), asset, cx);
    if can_transfer {
        choices.push(DropdownOption::from(t!("AccountTransfer.menu")));
    }
    let more = Dropdown::with_trigger(
        (ElementId::from("manage-map-more"), map_id.clone()),
        c,
        px(32.),
        px(32.),
        t!("Library.more"),
        choices,
        usize::MAX,
        true,
        |colors, _, _, _, _, _| {
            center()
                .size_full()
                .cursor_pointer()
                .child(themed_icon(
                    lucide_gpui::icon!(ellipsis),
                    16.,
                    colors.text_primary,
                ))
                .into_any_element()
        },
        move |index, window, cx| {
            let Some(asset) = resolve_asset_by_key(cx.global::<ManagePageState>(), &menu_key)
            else {
                return;
            };
            let _ = menu_view.update(cx, |this, cx| match index {
                0 => this.open_asset_folder(asset.open_path, cx),
                1 => this.backup_map_asset(asset, cx),
                2 => this.export_map_asset(asset, window, cx),
                3 if can_transfer => this.request_transfer(Some(menu_key.clone()), cx),
                _ => {}
            });
        },
    )
    .flat_trigger()
    .rounded(px(7.))
    .align_menu_end();

    v_stack()
        .size_full()
        .rounded(px(16.))
        .border_1()
        .border_color(if selected { c.accent } else { c.border })
        .bg(c.paper)
        .overflow_hidden()
        .child(
            div()
                .id((ElementId::from("manage-map-preview"), map_id.clone()))
                .w_full()
                .h(px(MAP_CARD_THUMBNAIL_HEIGHT))
                .flex_none()
                .bg(c.surface)
                .cursor_pointer()
                .tab_index(0)
                .focus_visible(|s| s.border_2().border_color(c.accent))
                .child(preview)
                .on_click(open.clone()),
        )
        .child(
            h_stack()
                .items_center()
                .gap(px(7.))
                .px(px(12.))
                .pt(px(7.))
                .when(selecting, |row| {
                    row.child(
                        labelled_compact_icon_button(
                            c,
                            (ElementId::from("manage-map-check"), map_id.clone()),
                            if selected {
                                lucide_gpui::icon!(square_check)
                            } else {
                                lucide_gpui::icon!(square)
                            },
                            if selected {
                                t!("ManagePage.mod_clear_selection")
                            } else {
                                asset.display_name.clone()
                            },
                        )
                        .text_color(if selected {
                            c.accent_text
                        } else {
                            c.text_secondary
                        })
                        .tab_index(0)
                        .on_click({
                            let key = map_id.clone();
                            cx.listener(move |this, _, _, cx| {
                                this.toggle_asset_selection(key.clone(), cx)
                            })
                        }),
                    )
                })
                .child(
                    v_stack()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(1.))
                        .child(formatted_single_line(
                            asset.display_name.clone(),
                            c,
                            px(14.),
                            c.text_primary,
                        ))
                        .when(!crumbs.is_empty(), |meta| {
                            meta.child(
                                div()
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(c.text_secondary)
                                    .child(crumbs),
                            )
                        }),
                )
                .child(
                    labelled_compact_icon_button(
                        c,
                        (ElementId::from("manage-map-edit"), map_id.clone()),
                        lucide_gpui::icon!(file_pen_line),
                        t!("LevelDat.title"),
                    )
                    .tab_index(0)
                    .on_click(move |_, window, cx| {
                        if let Some(asset) =
                            resolve_asset_by_key(cx.global::<ManagePageState>(), &edit_key)
                        {
                            let _ = edit_view.update(cx, |this, cx| {
                                this.open_level_dat_editor(asset, window, cx)
                            });
                        }
                    }),
                )
                .child(more),
        )
        .child(
            h_stack()
                .items_center()
                .gap(px(8.))
                .px(px(12.))
                .pt(px(8.))
                .pb(px(10.))
                .child(
                    flat_action(
                        c,
                        (ElementId::from("manage-map-workbench"), map_id.clone()),
                        false,
                    )
                    .flex_1()
                    .child(themed_icon(lucide_gpui::icon!(map), 15., c.text_secondary))
                    .child(div().truncate().child(workbench_label))
                    .on_click(open),
                )
                .child(
                    flat_action(
                        c,
                        (ElementId::from("manage-map-launch"), map_id.clone()),
                        false,
                    )
                    .flex_1()
                    .child(filled_play(15., c.text_primary))
                    .child(div().truncate().child(t!("Sidebar.launch")))
                    .on_click({
                        let version = version.clone();
                        let view = cx.entity().downgrade();
                        move |_, _, cx| {
                            if let Some(asset) =
                                resolve_asset_by_key(cx.global::<ManagePageState>(), &map_id)
                            {
                                let _ = view.update(cx, |this, cx| {
                                    launch_map_version(this, &version, &asset, cx)
                                });
                            }
                        }
                    }),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::map_grid_geometry;

    #[test]
    fn map_columns_respond_only_to_width_not_result_count() {
        assert_eq!(map_grid_geometry(240.), (1, 240.));
        assert_eq!(map_grid_geometry(547.), (1, 547.));
        assert_eq!(map_grid_geometry(548.), (2, 265.));
        assert_eq!(map_grid_geometry(972.), (3, 312.));
        assert_eq!(map_grid_geometry(1125.), (3, 363.));
    }
}
