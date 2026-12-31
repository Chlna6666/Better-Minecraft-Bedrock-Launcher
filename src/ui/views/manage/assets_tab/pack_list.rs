use super::*;
use crate::ui::components::{
    dialog,
    dropdown::{Dropdown, DropdownOption},
    icon::themed_icon,
    modal,
    tooltip::Tooltip,
};
use std::{path::Path, rc::Rc};

pub(in crate::ui::views::manage) const ROW_HEIGHT: f32 = 76.;

#[derive(Clone)]
pub(in crate::ui::views::manage) struct PackDetails {
    instance: SharedString,
    asset: ManageAssetEntry,
    subtype: ManagePackSubtype,
}

impl PackDetails {
    pub(in crate::ui::views::manage) fn image_changed(
        &self,
        before: &[ManageAssetEntry],
        after: &[ManageAssetEntry],
        changed_paths: &[std::path::PathBuf],
    ) -> bool {
        let matches = |entry: &&ManageAssetEntry| {
            entry.key == self.asset.key && entry.file_path == self.asset.file_path
        };
        let old = before
            .iter()
            .find(matches)
            .and_then(|entry| entry.icon_path.as_ref());
        let next = after
            .iter()
            .find(matches)
            .and_then(|entry| entry.icon_path.as_ref());
        old != next
            || next.is_some_and(|path| {
                changed_paths
                    .iter()
                    .any(|changed| changed == Path::new(path.as_ref()))
            })
    }

    fn current(&self, cx: &App) -> bool {
        let state = cx.global::<ManagePageState>();
        state.tab == ManageTab::ResourcePack
            && state.pack_subtype == self.subtype
            && state
                .selected()
                .is_some_and(|entry| entry.path == self.instance)
    }
}

pub(super) fn render(
    c: &ThemeColors,
    state: &ManagePageState,
    indices: &[usize],
    scroll: &ScrollHandle,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    let count = indices.len();
    let indices = indices.to_vec();
    let assets = state.assets.clone();
    let selected: HashSet<_> = state.selected_asset_keys.iter().cloned().collect();
    let selecting = state.asset_selection_mode;
    let subtype = state.pack_subtype;
    let instance = state.selected().map(|entry| entry.path.clone());
    let c = *c;
    let scroll_at_edges = scroll.clone();
    let list = uniform_list(
        "manage-pack-list",
        count,
        cx.processor(move |this, rows: std::ops::Range<usize>, _, cx| {
            let current = this.thumbnails.assets(&assets);
            rows.filter_map(|index| {
                let entry = current_asset(&assets, &current, *indices.get(index)?)?;
                let role = match subtype {
                    ManagePackSubtype::Resource => ThumbnailRole::ResourcePack,
                    ManagePackSubtype::Behavior => ThumbnailRole::BehaviorPack,
                };
                let tile = this.thumbnails.asset(entry, role, &c, cx);
                Some(pack_row(
                    &c,
                    entry,
                    subtype,
                    instance.as_ref(),
                    selecting,
                    selecting && selected.contains(&entry.key),
                    index > 0,
                    tile,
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
    .on_scroll_wheel(move |event, window, cx| {
        clamp_scroll_at_edges(&scroll_at_edges, event, window, cx)
    });
    // One silhouette and one scroll owner: short results end at the last row;
    // a long catalog keeps only visible rows resident.
    div()
        .w_full()
        .flex_1()
        .max_h(px(ROW_HEIGHT * count as f32 + 2.))
        .min_h(px(0.))
        .min_w(px(0.))
        .rounded(px(17.))
        .border_1()
        .border_color(c.border)
        .bg(c.paper)
        .overflow_hidden()
        .child(list)
        .into_any_element()
}

fn pack_row(
    c: &ThemeColors,
    entry: &ManageAssetEntry,
    subtype: ManagePackSubtype,
    instance: Option<&SharedString>,
    selecting: bool,
    selected: bool,
    separated: bool,
    tile: AnyElement,
    cx: &mut Context<ManagePageView>,
) -> Stateful<Div> {
    let caption = match subtype {
        ManagePackSubtype::Resource => t!("Import.resourcePacks"),
        ManagePackSubtype::Behavior => t!("Import.behaviorPacks"),
    };
    let subtitle = [
        Some(caption),
        entry.detail.clone(),
        entry.size_label.clone(),
        entry.description.clone(),
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.trim().is_empty())
    .map(|part| part.to_string())
    .collect::<Vec<_>>()
    .join(" · ");
    let key = entry.key.clone();
    let details = instance.map(|instance| PackDetails {
        instance: instance.clone(),
        asset: entry.clone(),
        subtype,
    });
    let menu = if selecting {
        None
    } else {
        details.map(|details| pack_menu(c, details, cx))
    };

    let name = entry.display_name.clone();
    h_stack()
        .id((ElementId::from("manage-pack-row"), entry.key.clone()))
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex_none()
        .items_center()
        .gap(px(12.))
        .px(px(14.))
        .min_w(px(0.))
        .when(selecting, |row| row.cursor_pointer().tab_index(0))
        .when(separated, |s| s.border_t_1().border_color(c.border))
        .when(selected, |s| s.bg(c.accent_wash))
        .when(selecting, |row| {
            row.hover(|s| s.bg(if selected { c.accent_wash } else { c.surface }))
                .focus_visible(|s| s.bg(c.accent_wash).underline())
        })
        .when(selecting, |row| {
            row.child(super::layout::asset_selection_mark(c, selected))
        })
        .child(div().flex_none().child(tile))
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .justify_center()
                .gap(px(1.))
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.))
                        .line_height(px(17.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(formatted_single_line(name, c, px(14.), c.text_primary)),
                )
                .child(div().w_full().min_w(px(0.)).line_height(px(15.)).child(
                    formatted_single_line(subtitle, c, px(12.), c.text_secondary),
                )),
        )
        // A pack's presence on disk is not activation. World assignments are
        // independent of the installed package and not changed by this list.
        .children(menu)
        .when(selecting, |row| {
            row.on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                if event.standard_click() && cx.global::<ManagePageState>().asset_selection_mode {
                    view.toggle_asset_selection(key.clone(), cx);
                }
            }))
        })
}

fn pack_menu(c: &ThemeColors, details: PackDetails, cx: &mut Context<ManagePageView>) -> Dropdown {
    let owner = cx.entity().downgrade();
    let id = SharedString::from(format!("manage-pack-actions-{}", details.asset.file_path));
    let can_transfer =
        transfer::can_transfer_asset(cx.global::<ManagePageState>(), &details.asset, cx);
    let mut choices = vec![
        DropdownOption::from(t!("PackDetails.details")),
        DropdownOption::from(t!("PackDetails.folder")),
    ];
    if can_transfer {
        choices.push(DropdownOption::from(t!("AccountTransfer.menu")));
    }
    Dropdown::with_trigger(
        id,
        c,
        px(32.),
        px(32.),
        t!("Library.more"),
        choices,
        usize::MAX,
        true,
        |c, _, _, _, _, _| {
            center()
                .size_full()
                .cursor_pointer()
                .child(themed_icon(
                    lucide_gpui::icon!(ellipsis),
                    18.,
                    c.text_secondary,
                ))
                .into_any_element()
        },
        move |choice, _, cx| {
            if !details.current(cx) {
                return;
            }
            let _ = owner.update(cx, |view, cx| match choice {
                0 => {
                    view.pack_details = Some(details.clone());
                    cx.notify();
                }
                1 => view.open_asset_folder(details.asset.open_path.clone(), cx),
                2 if can_transfer => view.request_transfer(Some(details.asset.key.clone()), cx),
                _ => {}
            });
        },
    )
    .align_menu_end()
    .flat_trigger()
}

fn subtype_label(subtype: ManagePackSubtype) -> SharedString {
    match subtype {
        ManagePackSubtype::Resource => t!("Import.resourcePacks"),
        ManagePackSubtype::Behavior => t!("Import.behaviorPacks"),
    }
}

fn metadata_row(
    c: &ThemeColors,
    label: SharedString,
    value: SharedString,
    tooltip: Option<SharedString>,
    divided: bool,
) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .min_h(px(48.))
        .px(px(13.))
        .py(px(9.))
        .items_center()
        .gap(px(12.))
        .when(divided, |row| row.border_t_1().border_color(c.border))
        .child(div().flex_1().min_w(px(0.)).text_size(px(13.)).child(label))
        .child(
            Tooltip::new(tooltip.unwrap_or_else(|| value.clone())).attach(
                div()
                    .id(value.clone())
                    .min_w(px(0.))
                    .max_w(relative(0.65))
                    .truncate()
                    .text_size(px(13.))
                    .text_color(c.text_secondary)
                    .child(value),
            ),
        )
}

pub(in crate::ui::views::manage) fn render_details(
    c: &ThemeColors,
    details: &PackDetails,
    view: &Entity<ManagePageView>,
    cx: &App,
) -> Option<AnyElement> {
    if !details.current(cx) {
        return None;
    }
    let owner = view.downgrade();
    let dismiss: Rc<dyn Fn(&mut App)> = Rc::new(move |cx| {
        let _ = owner.update(cx, |view, cx| {
            view.pack_details = None;
            cx.notify();
        });
    });
    let asset = view
        .read(cx)
        .thumbnails
        .latest_asset(&details.asset.key, Some(&details.asset.file_path))?;
    let kind = subtype_label(details.subtype);
    let manifest = SharedString::from(
        Path::new(asset.file_path.as_ref())
            .join("manifest.json")
            .to_string_lossy()
            .into_owned(),
    );
    let icon = match details.subtype {
        ManagePackSubtype::Resource => lucide_gpui::icon!(package),
        ManagePackSubtype::Behavior => lucide_gpui::icon!(layers),
    };
    let tile = asset.icon_path.as_ref().map_or_else(
        || {
            center()
                .size(px(36.))
                .rounded(px(6.))
                .bg(c.surface)
                .child(themed_icon(icon, 18., c.text_secondary))
                .into_any_element()
        },
        |path| rounded_manage_thumbnail(c, path, icon.into(), c.surface),
    );
    let description = asset.description.clone();
    let summary = h_stack()
        .w_full()
        .items_center()
        .gap(px(12.))
        .child(div().flex_none().child(tile))
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(3.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(asset.display_name.clone()),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(c.text_secondary)
                        .child(kind.clone()),
                ),
        );
    let rows = v_stack()
        .w_full()
        .rounded(px(12.))
        .overflow_hidden()
        .border_1()
        .border_color(c.border)
        .child(metadata_row(
            c,
            t!("PackDetails.manifest"),
            "manifest.json".into(),
            Some(manifest),
            false,
        ))
        .child(metadata_row(
            c,
            t!("PackDetails.version"),
            asset.detail.clone().unwrap_or_else(|| "—".into()),
            None,
            true,
        ));
    let x = dismiss.clone();
    let card = dialog::container(c, px(472.))
        .child(dialog::title_bar(c, t!("PackDetails.title"), move |cx| {
            x(cx)
        }))
        .child(
            div()
                .id("manage-pack-info-scroll")
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .px(px(22.))
                .py(px(12.))
                .child(
                    v_stack()
                        .w_full()
                        .gap(px(11.))
                        .child(summary)
                        .when_some(description, |content, note| {
                            content.child(
                                div()
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .text_color(c.text_secondary)
                                    .child(note),
                            )
                        })
                        .child(rows),
                ),
        );
    Some(modal::dismissible_layer(
        card,
        c.backdrop,
        dismiss,
        modal::DismissOptions::default(),
    ))
}
