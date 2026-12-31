use super::*;
use crate::ui::components::{
    button::{command, selectable},
    icon::themed_icon,
    tooltip::Tooltip,
};

const VISUAL_CARD_MIN_WIDTH: f32 = 265.;
const VISUAL_CARD_GAP: f32 = 18.;
const VISUAL_CARD_ROW_PITCH: f32 = 254.;
const VISUAL_CARD_PREVIEW_HEIGHT: f32 = 170.;
const VISUAL_CARD_RADIUS: f32 = 14.;

fn visual_grid_geometry(width: f32) -> (usize, f32) {
    let columns = (((width + VISUAL_CARD_GAP) / (VISUAL_CARD_MIN_WIDTH + VISUAL_CARD_GAP)).floor()
        as usize)
        .clamp(1, 3);
    let width = ((width - VISUAL_CARD_GAP * (columns - 1) as f32) / columns as f32).max(1.);
    (columns, width)
}

pub(super) fn render_skin_default_restore(
    c: &ThemeColors,
    cx: &mut Context<ManagePageView>,
) -> Stateful<Div> {
    command(c, "appearance-default-reset", false)
        .h(px(36.))
        .px(px(15.))
        .rounded(px(10.))
        .border_color(transparent_black())
        .font_weight(FontWeight::MEDIUM)
        .child(t!("TopNav.icon_default"))
        .on_click(cx.listener(|this, _, _, cx| this.clear_vanilla_skin_pack_redirect(cx)))
}

pub(super) fn render_appearance_toolbar(
    c: &ThemeColors,
    state: &ManagePageState,
    bulk: &Entity<bool>,
    has_assets: bool,
    cx: &mut Context<ManagePageView>,
) -> Div {
    let selecting = *bulk.read(cx);
    let bulk = bulk.clone();
    let button = |id, label| {
        command(c, id, false)
            .h(px(36.))
            .rounded(px(9.))
            .border_color(transparent_black())
            .child(label)
    };
    h_stack()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .when(has_assets || selecting, |row| {
            row.child(
                button(
                    "appearance-select",
                    if selecting {
                        t!("TopNav.icon_done")
                    } else {
                        t!("AssetManager.select")
                    },
                )
                .on_click(move |_, _, cx| {
                    bulk.update(cx, |active, cx| {
                        *active = !*active;
                        cx.notify();
                    });
                    cx.update_global(|state: &mut ManagePageState, _| {
                        state.selected_asset_keys.clear()
                    });
                }),
            )
        })
        .when(
            selecting && transfer::can_transfer_selection(state, cx),
            |row| {
                row.child(
                    button("appearance-transfer", t!("AccountTransfer.menu"))
                        .on_click(cx.listener(|this, _, _, cx| this.request_transfer(None, cx))),
                )
            },
        )
        .when(selecting && !state.selected_asset_keys.is_empty(), |row| {
            row.child(
                button("appearance-delete", t!("common.delete"))
                    .text_color(c.danger)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.request_delete_selected_assets(cx)),
                    ),
            )
        })
        .when(!selecting, |row| {
            row.child(
                command(c, "appearance-import", false)
                    .h(px(36.))
                    .rounded(px(9.))
                    .border_color(transparent_black())
                    .child(themed_icon(lucide_gpui::icon!(upload), 15., c.text_primary))
                    .child(t!("Library.import_asset"))
                    .on_click(cx.listener(|this, _, window, cx| this.import_assets(window, cx))),
            )
        })
}

pub(super) fn render_skin_pack_management(
    colors: &ThemeColors,
    version: &ManagedVersionEntry,
    state: &ManagePageState,
    filtered_asset_indices: &[usize],
    asset_scroll_handle: &ScrollHandle,
    selection_mode: bool,
    window: &mut Window,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    if state.assets_loading || state.assets_error.is_some() || filtered_asset_indices.is_empty() {
        return render_asset_list(
            colors,
            version,
            state,
            filtered_asset_indices,
            asset_scroll_handle,
            window,
            cx,
        );
    }

    let (columns, card_width) =
        visual_grid_geometry(asset_content_width(window.viewport_size().width));
    let indices = filtered_asset_indices.to_vec();
    let assets = state.assets.clone();
    let colors = *colors;
    let row_count = indices.len().div_ceil(columns);
    let selected: HashSet<_> = state.selected_asset_keys.iter().cloned().collect();
    let redirect = state.version_config.vanilla_skin_pack_redirect.clone();
    let supports_skin_redirect = state.tab == ManageTab::SkinPack && version.is_gdk();
    let grid_name = if state.tab == ManageTab::SkinPack {
        "manage-skin-grid"
    } else {
        "manage-cape-grid"
    };
    uniform_list(
        grid_name,
        row_count,
        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
            let current = this.thumbnails.assets(&assets);
            range
                .map(|row| {
                    let start = row * columns;
                    h_stack()
                        .w_full()
                        .h(px(VISUAL_CARD_ROW_PITCH))
                        .pb(px(VISUAL_CARD_GAP))
                        .gap(px(VISUAL_CARD_GAP))
                        .children(
                            indices[start..(start + columns).min(indices.len())]
                                .iter()
                                .filter_map(|index| current_asset(&assets, &current, *index))
                                .map(|asset| {
                                    let is_default = supports_skin_redirect
                                        && redirect.as_ref().is_some_and(|target| {
                                            asset_path_matches(&asset.open_path, target)
                                        });
                                    let role = if matches!(asset.kind, state::ManageAssetKind::Cape)
                                    {
                                        ThumbnailRole::Cape
                                    } else {
                                        ThumbnailRole::Skin
                                    };
                                    let preview = this.thumbnails.asset(asset, role, &colors, cx);
                                    div().w(px(card_width)).h_full().flex_none().child(
                                        appearance_card(
                                            &colors,
                                            asset,
                                            selection_mode,
                                            selected.contains(&asset.key),
                                            is_default,
                                            supports_skin_redirect,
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
    .with_item_height(px(VISUAL_CARD_ROW_PITCH))
    .track_scroll(UniformListScrollHandle::with_base_handle(
        asset_scroll_handle.clone(),
    ))
    .size_full()
    .min_h(px(0.))
    .min_w(px(0.))
    .into_any_element()
}

pub(super) fn render_appearance_loading(
    c: &ThemeColors,
    viewport: Size<Pixels>,
    tab: ManageTab,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    use crate::ui::components::skeleton::{skeleton_text, static_block, text_lines};
    let c = *c;
    let (columns, card_width) = visual_grid_geometry(asset_content_width(viewport.width));
    let id = if tab == ManageTab::SkinPack {
        "manage-skin-loading"
    } else {
        "manage-cape-loading"
    };
    super::shared::loading_viewport(id, viewport.height, VISUAL_CARD_ROW_PITCH, cx, move |row| {
        h_stack()
            .w_full()
            .h(px(VISUAL_CARD_ROW_PITCH))
            .pb(px(VISUAL_CARD_GAP))
            .gap(px(VISUAL_CARD_GAP))
            .children((0..columns).map(|column| {
                v_stack()
                    .w(px(card_width))
                    .h_full()
                    .flex_none()
                    .min_w(px(0.))
                    .rounded(px(VISUAL_CARD_RADIUS))
                    .border_1()
                    .border_color(c.border)
                    .bg(c.paper)
                    .overflow_hidden()
                    .child(
                        center()
                            .w_full()
                            .h(px(VISUAL_CARD_PREVIEW_HEIGHT))
                            .flex_none()
                            .bg(c.surface)
                            .child(static_block(
                                px(112.),
                                px(112.),
                                px(12.),
                                c.text_secondary,
                                0.08,
                            )),
                    )
                    .child(
                        h_stack()
                            .px(px(10.))
                            .flex_1()
                            .min_h(px(0.))
                            .items_center()
                            .gap(px(8.))
                            .child(div().flex_1().min_w(px(0.)).child(skeleton_text(
                                format!("{id}-{row}-{column}").into(),
                                text_lines(&c, &[(112., 10.), (66., 8.)], px(7.)),
                            )))
                            .child(
                                static_block(px(30.), px(30.), px(8.), c.text_secondary, 0.08)
                                    .flex_none(),
                            ),
                    )
            }))
    })
}

fn appearance_card(
    c: &ThemeColors,
    asset: &ManageAssetEntry,
    selecting: bool,
    selected: bool,
    is_default: bool,
    supports_skin_redirect: bool,
    preview: AnyElement,
    cx: &mut Context<ManagePageView>,
) -> Div {
    let id = asset.key.clone();
    let cape = matches!(asset.kind, state::ManageAssetKind::Cape);
    let label = asset.skin_count.map_or_else(
        || {
            asset
                .detail
                .clone()
                .or_else(|| asset.size_label.clone())
                .unwrap_or_default()
        },
        |count| t!("AssetManager.skin_count", count = count),
    );
    let open_key = id.clone();
    let checkbox_key = id.clone();
    let preview_key = id.clone();
    let menu_key = id.clone();
    let view = cx.entity().downgrade();
    let mut choices = vec![DropdownOption::from(t!("LauncherSettings.logs.open"))];
    if supports_skin_redirect && !is_default {
        choices.push(DropdownOption::from(t!("GameDirectories.set_default")));
    }
    let delete_index = choices.len();
    choices.push(DropdownOption::from(t!("common.delete")));
    let transfer_index = choices.len();
    let can_transfer = transfer::can_transfer_asset(cx.global::<ManagePageState>(), asset, cx);
    if can_transfer {
        choices.push(DropdownOption::from(t!("AccountTransfer.menu")));
    }
    let more = Dropdown::with_trigger(
        (ElementId::from("manage-appearance-more"), id.clone()),
        c,
        px(30.),
        px(30.),
        t!("Library.more"),
        choices,
        usize::MAX,
        true,
        |colors, width, height, open, _, _| {
            center()
                .w(width)
                .h(height)
                .rounded(px(8.))
                .cursor_pointer()
                .when(open, |s| s.bg(colors.surface_hover))
                .hover(|s| s.bg(colors.surface_hover))
                .child(themed_icon(
                    lucide_gpui::icon!(ellipsis),
                    17.,
                    colors.text_primary,
                ))
                .into_any_element()
        },
        move |index, _, cx| {
            let Some(asset) = resolve_asset_by_key(cx.global::<ManagePageState>(), &menu_key)
            else {
                return;
            };
            let _ = view.update(cx, |this, cx| match index {
                0 => this.open_asset_folder(asset.open_path, cx),
                1 if supports_skin_redirect && !is_default => {
                    this.set_skin_pack_as_default(menu_key.clone(), cx)
                }
                index if index == transfer_index && can_transfer => {
                    this.request_transfer(Some(menu_key.clone()), cx)
                }
                index if index == delete_index => {
                    this.select_asset_only(menu_key.clone(), cx);
                    this.request_delete_selected_assets(cx);
                }
                _ => {}
            });
        },
    )
    .align_menu_end()
    .flat_trigger();

    v_stack()
        .w_full()
        .h_full()
        .min_w(px(0.))
        .rounded(px(VISUAL_CARD_RADIUS))
        .border_1()
        .border_color(if selected { c.accent } else { c.border })
        .overflow_hidden()
        .bg(c.paper)
        .child(
            Tooltip::new(asset.display_name.clone()).attach(
                selectable(c, (ElementId::from("manage-appearance-preview"), id))
                    .w_full()
                    .h(px(VISUAL_CARD_PREVIEW_HEIGHT))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(c.surface)
                    .child(preview)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if selecting {
                            this.toggle_asset_selection(open_key.clone(), cx);
                        } else if let Some(asset) =
                            resolve_asset_by_key(cx.global::<ManagePageState>(), &open_key)
                        {
                            if cape {
                                this.open_cape_preview_asset(asset, cx);
                            } else {
                                this.open_skin_preview_asset(asset, cx);
                            }
                        }
                    })),
            ),
        )
        .child(
            h_stack()
                .flex_1()
                .min_h(px(0.))
                .min_w(px(0.))
                .items_center()
                .gap(px(8.))
                .px(px(10.))
                .when(selecting, |item| {
                    item.child(
                        Tooltip::new(t!("AssetManager.select")).attach(
                            selectable(
                                c,
                                (
                                    ElementId::from("manage-appearance-check"),
                                    checkbox_key.clone(),
                                ),
                            )
                            .size(px(20.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .border_1()
                            .border_color(if selected { c.accent } else { c.border })
                            .bg(if selected { c.accent } else { c.paper })
                            .when(selected, |check| {
                                check.child(themed_icon(
                                    lucide_gpui::icon!(check),
                                    13.,
                                    c.btn_primary_text,
                                ))
                            })
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.toggle_asset_selection(checkbox_key.clone(), cx)
                                },
                            )),
                        ),
                    )
                })
                .child(
                    v_stack()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(2.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(14.))
                                .line_height(px(18.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(asset.display_name.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(c.text_secondary)
                                .child(label),
                        ),
                )
                .when(is_default, |item| {
                    item.child(
                        div()
                            .flex_none()
                            .rounded_full()
                            .px(px(6.))
                            .py(px(2.))
                            .bg(c.accent_wash)
                            .text_color(c.accent_text)
                            .text_size(px(11.))
                            .child(t!("CustomizationSettings.background_options.default")),
                    )
                })
                .when(!selecting, |item| {
                    item.child(
                        Tooltip::new(t!("SkinPreview.title")).attach(
                            crate::ui::components::button::icon_action(
                                c,
                                (
                                    ElementId::from("manage-appearance-preview-action"),
                                    preview_key.clone(),
                                ),
                                lucide_gpui::icon!(eye),
                            )
                            .size(px(32.))
                            .on_click(cx.listener(
                                move |this, event: &ClickEvent, _, cx| {
                                    if event.standard_click()
                                        && let Some(asset) = resolve_asset_by_key(
                                            cx.global::<ManagePageState>(),
                                            &preview_key,
                                        )
                                    {
                                        if cape {
                                            this.open_cape_preview_asset(asset, cx);
                                        } else {
                                            this.open_skin_preview_asset(asset, cx);
                                        }
                                    }
                                },
                            )),
                        ),
                    )
                    .child(more)
                }),
        )
}

#[cfg(test)]
mod visual_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn appearance_columns_are_responsive_and_never_exceed_three() {
        assert_eq!(visual_grid_geometry(500.), (1, 500.));
        assert_eq!(visual_grid_geometry(660.), (2, 321.));
        assert_eq!(visual_grid_geometry(936.), (3, 300.));
        assert_eq!(visual_grid_geometry(1400.).0, 3);
    }
}

impl ManagePageView {
    pub(super) fn set_skin_pack_as_default(
        &mut self,
        asset_key: SharedString,
        cx: &mut Context<Self>,
    ) {
        let (version, config, asset) = {
            let state = cx.global::<ManagePageState>();
            let Some(version) = state.selected().cloned() else {
                return;
            };
            let Some(asset) = resolve_asset_by_key(state, &asset_key)
                .filter(|asset| asset.kind == state::ManageAssetKind::SkinPack)
            else {
                let _i18n = cx.global::<I18n>().clone();
                toast::error(cx, t!("ManagePage.skin_pack_missing"));
                return;
            };
            (version, state.version_config.clone(), asset)
        };

        cx.spawn(async move |handle, cx| {
            let saved_version = version.clone();
            let result = gpui_tokio::Tokio::spawn_result(cx, async move {
                data::set_vanilla_skin_pack_redirect(&version, &config, Some(&asset))
                    .await
                    .map_err(anyhow::Error::msg)
            })
            .await;
            let _ = handle.update(cx, |this, cx| {
                match result {
                    Ok(next_config) => {
                        let _i18n = cx.global::<I18n>().clone();
                        this.save_config_snapshot(&saved_version, next_config, cx);
                        toast::success(cx, t!("ManagePage.default_skin_updated"));
                    }
                    Err(error) => {
                        toast::error(cx, SharedString::from(error.to_string()));
                    }
                }
                cx.notify();
            });
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn clear_vanilla_skin_pack_redirect(&mut self, cx: &mut Context<Self>) {
        let (version, config) = {
            let state = cx.global::<ManagePageState>();
            let Some(version) = state.selected().cloned() else {
                return;
            };
            (version, state.version_config.clone())
        };

        cx.spawn(async move |handle, cx| {
            let saved_version = version.clone();
            let result = gpui_tokio::Tokio::spawn_result(cx, async move {
                data::set_vanilla_skin_pack_redirect(&version, &config, None)
                    .await
                    .map_err(anyhow::Error::msg)
            })
            .await;
            let _ = handle.update(cx, |this, cx| {
                match result {
                    Ok(next_config) => {
                        let _i18n = cx.global::<I18n>().clone();
                        this.save_config_snapshot(&saved_version, next_config, cx);
                        toast::success(cx, t!("ManagePage.default_skin_cleared"));
                    }
                    Err(error) => {
                        toast::error(cx, SharedString::from(error.to_string()));
                    }
                }
                cx.notify();
            });
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }
}
