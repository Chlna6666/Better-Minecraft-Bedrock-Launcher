use super::catalog;
use crate::core::levilamina::{LeviLaminaModEntry, mod_matches_loader_version};
use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::scroll::Scrollbar;
use crate::ui::components::tabs::{TabItem, Tabs};
use crate::ui::components::{
    button::secondary_button,
    icon::themed_icon,
};
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::download::state::{
    DownloadPageState, DownloadTab, ModDetailState, ModReadmeState, ModSort, ResourceViewMode,
};
use gpui::*;

mod project;

pub(super) const LIST_PAGE_SIZE: usize = 6;

// The whole LeviLamina client index. A literal "LeviLamina" would also
// filter the index by dependency/tag and hide entries without metadata.
pub(super) const LEVI_CATALOG_SOURCE: &str = "All";

const DOWNLOAD_THRESHOLDS: [u64; 8] = [0, 100, 500, 1000, 5000, 10000, 50000, 100000];
const STAR_THRESHOLDS: [u32; 8] = [0, 5, 10, 25, 50, 100, 250, 500];

#[derive(Clone, Eq, PartialEq)]
struct CatalogQuery {
    revision: u64,
    count: usize,
    search: SharedString,
    loader: SharedString,
    loader_version: SharedString,
    sort: ModSort,
    descending: bool,
    min_downloads: u64,
    min_stars: u32,
}

#[derive(Default)]
pub(in crate::ui::views) struct ModPanelRenderCache {
    query: Option<CatalogQuery>,
    indices: Vec<usize>,
    detail: project::ProjectPage,
    levi_rows: catalog::Rows<ModRow>,
    native_rows: catalog::Rows<ModRow>,
}

#[derive(Clone, PartialEq)]
enum ModEntry {
    Levi(LeviLaminaModEntry),
    Native(crate::core::native_mods::NativeModEntry),
}

#[derive(PartialEq)]
struct ModRow {
    entry: ModEntry,
    mode: ResourceViewMode,
    compact: bool,
    colors: ThemeColors,
    images: Entity<BoundedImageCache>,
    sort: ModSort,
    language: u64,
}

impl ModRow {
    fn key(&self) -> (bool, String) {
        match &self.entry {
            ModEntry::Levi(entry) => (false, entry.package_id.clone()),
            ModEntry::Native(entry) => (true, entry.id.clone()),
        }
    }
}

fn mod_row(row: &ModRow, _: &mut Window, _: &mut App) -> AnyElement {
    match &row.entry {
        ModEntry::Levi(entry) => render_row(row.mode, row.compact, &row.colors, entry, &row.images, row.sort).into_any_element(),
        ModEntry::Native(entry) => super::native::row(row.mode, row.compact, &row.colors, entry).into_any_element(),
    }
}

impl CatalogQuery {
    fn from_state(state: &DownloadPageState) -> Self {
        Self {
            revision: state.levilauncher_catalog_revision,
            count: if state.levilauncher_selected_loader == "native" {
                state.native_mods.len()
            } else {
                state.levilauncher_all_mods.len()
            },
            search: state.search_query.clone(),
            loader: state.levilauncher_selected_loader.clone(),
            loader_version: state.levilauncher_selected_loader_version.clone(),
            sort: state.levilauncher_sort,
            descending: state.levilauncher_sort_descending,
            min_downloads: state.levilauncher_min_downloads,
            min_stars: state.levilauncher_min_stars,
        }
    }
}

fn compare_entries(
    a: &LeviLaminaModEntry,
    b: &LeviLaminaModEntry,
    sort: ModSort,
    descending: bool,
) -> std::cmp::Ordering {
    let order = match sort {
        ModSort::Name => a.name.cmp(&b.name),
        ModSort::Stars => a.stargazer_count.cmp(&b.stargazer_count),
        ModSort::Downloads => a.downloads.cmp(&b.downloads),
        ModSort::Updated => a.updated_at.cmp(&b.updated_at),
    };
    (if descending { order.reverse() } else { order })
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.package_id.cmp(&b.package_id))
}

fn reflow_page(page: usize, previous_size: usize, anchor: Option<usize>, size: usize) -> (usize, usize) {
    let previous_size = previous_size.max(1);
    let anchor = anchor
        .filter(|index| index / previous_size == page)
        .unwrap_or_else(|| page.saturating_mul(previous_size));
    (anchor / size.max(1), anchor)
}

fn observe_catalog_capacity(mode: ResourceViewMode, total: usize) -> BoundsObserver {
    bounds_observer(move |bounds, window, cx| {
        if bounds.size.height <= px(0.) || bounds.size.width <= px(0.) {
            return;
        }
        let size = match mode {
            ResourceViewMode::List => LIST_PAGE_SIZE,
            ResourceViewMode::Grid => catalog::grid_capacity(window.viewport_size().width, bounds.size.height),
        };
        if cx.global::<DownloadPageState>().levilauncher_page_size == size {
            return;
        }
        cx.defer(move |cx| {
            let state = cx.global::<DownloadPageState>();
            if state.tab != DownloadTab::Mod
                || state.catalog_view_modes[DownloadTab::Mod.index()] != mode
                || state.levilauncher_page_size == size
                || project_open(state)
                || super::native::project_open(state)
            {
                return;
            }
            cx.update_global(|state: &mut DownloadPageState, _| {
                let before = catalog::Page::known(state.levilauncher_page_index, state.levilauncher_page_size, total);
                let (page, anchor) = reflow_page(before.index, before.size, state.mod_page_anchor, size);
                state.levilauncher_page_size = size;
                state.levilauncher_page_index = page;
                state.mod_page_anchor = Some(anchor);
                state.page_turns[DownloadTab::Mod.index()] = None;
                state.levilauncher_scroll.set_offset(point(px(0.), px(0.)));
            });
        });
    }).absolute().inset_0()
}

fn contains_ignore_ascii_case(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let haystack = haystack.as_bytes();
    let needle = needle_lower.as_bytes();
    if needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn rebuild_catalog(state: &DownloadPageState, query: &CatalogQuery, indices: &mut Vec<usize>) {
    let search = query.search.trim().to_ascii_lowercase();
    let loader = query.loader.as_ref();
    if loader == "native" {
        indices.clear();
        indices.extend(
            state
                .native_mods
                .iter()
                .enumerate()
                .filter_map(|(index, m)| {
                    [m.name.as_str(), &m.description, &m.id, &m.author]
                        .into_iter()
                        .chain(m.tags.iter().map(String::as_str))
                        .any(|text| contains_ignore_ascii_case(text, &search))
                        .then_some(index)
                }),
        );
        if query.sort == ModSort::Name {
            indices.sort_by(|&a, &b| state.native_mods[a].name.cmp(&state.native_mods[b].name));
            if query.descending {
                indices.reverse();
            }
        }
        return;
    }
    let version = query.loader_version.as_ref();
    // Index game versions are hints, not install-time compatibility proofs.
    // Match their numeric prefix against every exact supported build.
    let numeric = |value: &str| -> Option<Vec<u32>> {
        value.split('.').map(|part| part.parse().ok()).collect()
    };
    let supported = state
        .levilamina_support
        .versions
        .iter()
        .filter(|(_, releases)| releases.iter().any(|release| release == version))
        .filter_map(|(game, _)| numeric(game))
        .collect::<Vec<_>>();
    indices.clear();
    indices.extend(
        state
            .levilauncher_all_mods
            .iter()
            .enumerate()
            .filter_map(|(index, m)| {
                if m.downloads < query.min_downloads || m.stargazer_count < query.min_stars {
                    return None;
                }
                if !search.is_empty()
                    && !contains_ignore_ascii_case(&m.name, &search)
                    && !contains_ignore_ascii_case(&m.description, &search)
                    && !contains_ignore_ascii_case(&m.author, &search)
                    && !contains_ignore_ascii_case(&m.package_id, &search)
                    && !m
                        .tags
                        .iter()
                        .any(|tag| contains_ignore_ascii_case(tag, &search))
                {
                    return None;
                }
                if !mod_matches_loader_version(m, loader, "") {
                    return None;
                }
                if !supported.is_empty()
                    && !m.game_versions.is_empty()
                    && !m
                        .game_versions
                        .iter()
                        .filter_map(|game| numeric(game))
                        .any(|game| supported.iter().any(|build| build.starts_with(&game)))
                {
                    return None;
                }
                Some(index)
            }),
    );
    indices.sort_unstable_by(|&a, &b| {
        compare_entries(
            &state.levilauncher_all_mods[a],
            &state.levilauncher_all_mods[b],
            query.sort,
            query.descending,
        )
    });
}

pub(super) fn project_open(state: &DownloadPageState) -> bool {
    state.levilauncher_modal_open
        && (!state.levilauncher_targets_started || state.levilauncher_install_from_project)
        && state.levilauncher_selected_mod.is_some()
}

pub(super) fn render_mod_panel(
    cx: &mut App,
    window: &mut Window,
    c: &ThemeColors,
    cache: &mut ModPanelRenderCache,
    images: &Entity<BoundedImageCache>,
) -> AnyElement {
    let state = cx.global::<DownloadPageState>();
    // Keep one presentation identity across both sources. Opening an install
    // sheet doesn't change depth, nor does a README or disk scan finishing.
    let detail = project_open(state) || super::native::project_open(state);
    let enter = crate::ui::animation::section_entrance(
        window, "mods-navigation", usize::from(detail),
        crate::ui::animation::SectionMotion {
            travel: 11., from_opacity: 0.90, duration: std::time::Duration::from_millis(200),
        },
    );
    let content = if let Some(project) = super::native::render_project(c, state, window) {
        project
    } else if project_open(state)
        && let Some(entry) = state.levilauncher_selected_mod.as_ref()
    {
        cache.detail.render(c, cx, window, state, entry, images).into_any_element()
    } else {
        render_catalog(cx, window, c, cache, images).into_any_element()
    };
    enter(content)
}

fn render_catalog(
    cx: &mut App,
    window: &mut Window,
    c: &ThemeColors,
    cache: &mut ModPanelRenderCache,
    images: &Entity<BoundedImageCache>,
) -> Div {
    let s = cx.global::<DownloadPageState>();
    let native = s.levilauncher_selected_loader == "native";
    let loading = super::loading::should_render_loading(s);
    let error = if native { &s.native_mods_error } else { &s.levilauncher_error };
    let panel = v_stack().size_full().min_h(px(0.)).min_w(px(0.)).pt(px(5.));
    let mode = s.catalog_view_modes[DownloadTab::Mod.index()];
    let width = window.viewport_size().width;
    if loading {
        return panel.child(catalog::enter_content(s, window, catalog::loading_catalog(
            if native { "native-mods-loading" } else { "levi-mods-loading" },
            c, mode, width, s.levilauncher_page_size.max(1),
        )));
    }
    if let Some(error) = error.as_ref().filter(|_| if native { !s.native_mods_loaded } else { !s.levilauncher_loaded }) {
        return panel.child(catalog::enter_content(s, window,
            center()
                .flex_1()
                .flex_col()
                .gap(px(12.))
                .px(px(16.))
                .child(
                    div()
                        .text_color(c.danger)
                        .text_size(px(13.))
                        .child(error.clone()),
                )
                .child(
                    secondary_button(c, "retry-mods", t!("common.retry")).on_click(
                        move |_, _, cx| {
                            super::load_mod_catalog(native, true, cx);
                        },
                    ),
                ),
        ));
    }
    let query = CatalogQuery::from_state(s);
    if cache.query.as_ref() != Some(&query) {
        rebuild_catalog(s, &query, &mut cache.indices);
        cache.query = Some(query);
    }
    let page = catalog::Page::known(
        s.levilauncher_page_index,
        s.levilauncher_page_size,
        cache.indices.len(),
    );
    let compact = width <= px(760.);
    let rows = cache.indices.iter().skip(page.index * page.size).take(page.size)
        .map(|&index| ModRow {
            entry: if native { ModEntry::Native(s.native_mods[index].clone()) }
                else { ModEntry::Levi(s.levilauncher_all_mods[index].clone()) },
            mode, compact, colors: *c, images: images.clone(), sort: s.levilauncher_sort,
            language: cx.global::<I18n>().revision(),
        }).collect();
    let rows = if native { &mut cache.native_rows } else { &mut cache.levi_rows }.update(rows, ModRow::key, mod_row, cx);
    let s = cx.global::<DownloadPageState>();
    let error = if native { &s.native_mods_error } else { &s.levilauncher_error };
    let list = v_stack()
        .id(("mod-rows", mode as usize))
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .scrollbar_width(px(0.))
        .track_scroll(&s.levilauncher_scroll)
        .child(catalog::layout_items(mode, catalog::grid_columns(width), rows.iter().cloned().map(IntoElement::into_any_element)))
        .when(cache.indices.is_empty(), |list| {
            list.child(
                center()
                    .flex_1()
                    .text_size(px(13.))
                    .text_color(c.text_secondary)
                    .child(if native {
                        t!("NativeMods.empty")
                    } else {
                        t!("LeviLaminaMods.empty")
                    }),
            )
        });
    let footer = page.footer(c, go_to, cx, width);
    panel.child(
        div().relative().flex_1().min_h(px(0.)).overflow_hidden()
            .child(catalog::enter_content(s, window,
                catalog::present_page_turn(list, s, window, page.index),
            ))
            .child(observe_catalog_capacity(mode, cache.indices.len())),
    ).when_some(error.clone(), |panel, error| panel.child(super::loading::refresh_error(c, error))).child(footer)
}

pub(super) fn page_count(state: &DownloadPageState) -> usize {
    let mut matching = Vec::new();
    rebuild_catalog(state, &CatalogQuery::from_state(state), &mut matching);
    matching.len().div_ceil(state.levilauncher_page_size.max(1))
}

pub(super) fn go_to(page: usize, cx: &mut App) {
    cx.update_global(|s: &mut DownloadPageState, _| {
        let previous = s.levilauncher_page_index;
        catalog::commit_page_turn(s, DownloadTab::Mod, previous, page);
        s.levilauncher_page_index = page;
        s.mod_page_anchor = None;
        s.levilauncher_scroll.set_offset(point(px(0.), px(0.)));
    });
}

pub(super) fn source_picker(c: &ThemeColors, state: &DownloadPageState) -> Dropdown {
    let selected = usize::from(state.levilauncher_selected_loader == "native");
    let labels = [SharedString::from("LeviLamina"), t!("Catalog.native")];
    Dropdown::new(
        "catalog-mod-source", c, px(116.), labels[selected].clone(),
        labels.into_iter().map(DropdownOption::from).collect(), selected, true,
        move |index, _, cx| {
            let native = index == 1;
            let changed = cx.update_global(|s: &mut DownloadPageState, _| {
                if (s.levilauncher_selected_loader == "native") == native { return false; }
                s.levilauncher_selected_loader = if native { "native" } else { LEVI_CATALOG_SOURCE }.into();
                s.mod_catalog_filters_open = false;
                s.reset_mod_pagination();
                true
            });
            if !changed { return; }
            if native {
                super::ensure_native_mods_loaded(cx);
            } else {
                super::ensure_levilamina_support_loaded(cx);
                super::ensure_levilauncher_loaded(cx);
            }
        },
    ).with_height(px(super::toolbar::CONTROL_HEIGHT)).flat_trigger().on_open(dismiss_mod_filters)
}

fn dismiss_mod_filters(_: &mut Window, cx: &mut App) {
    if cx.global::<DownloadPageState>().mod_catalog_filters_open {
        cx.update_global(|s: &mut DownloadPageState, _| s.mod_catalog_filters_open = false);
    }
}

// The native index has no comparable dates, stars or download counts. Its
// published order is fixed, but its names can still be sorted both ways.
fn sort_keys(native: bool) -> &'static [ModSort] {
    if native {
        &[ModSort::Updated, ModSort::Name]
    } else {
        &[
            ModSort::Updated,
            ModSort::Name,
            ModSort::Stars,
            ModSort::Downloads,
        ]
    }
}

fn apply_sort(s: &mut DownloadPageState, sort: ModSort, descending: bool) {
    s.mod_catalog_filters_open = false;
    if s.levilauncher_sort != sort || s.levilauncher_sort_descending != descending {
        s.levilauncher_sort = sort;
        s.levilauncher_sort_descending = descending;
        s.reset_mod_pagination();
    }
}

pub(super) fn sort_control(c: &ThemeColors, s: &DownloadPageState) -> Div {
    use crate::ui::components::{button::icon_action, tooltip::Tooltip};
    let native = s.levilauncher_selected_loader == "native";
    let keys = sort_keys(native);
    let selected = keys
        .iter()
        .position(|key| *key == s.levilauncher_sort)
        .unwrap_or(0);
    let key = keys[selected];
    let descending = s.levilauncher_sort_descending;
    let options = keys
        .iter()
        .map(|key| {
            DropdownOption::from(match key {
                ModSort::Updated if native => t!("Catalog.index"),
                ModSort::Updated => t!("Catalog.updated"),
                ModSort::Name => t!("Catalog.name"),
                ModSort::Stars => t!("LeviLaminaMods.column_stars"),
                ModSort::Downloads => t!("CurseForge.sort_downloads"),
            })
        })
        .collect::<Vec<_>>();
    let height = px(super::toolbar::CONTROL_HEIGHT);
    let field = Dropdown::with_trigger(
        "catalog-mod-sort",
        c,
        px(132.),
        height - px(2.),
        options[selected].label.clone(),
        options,
        selected,
        true,
        |c, _, _, _, motion, label| {
            h_stack()
                .size_full()
                .items_center()
                .pl(px(10.))
                .pr(px(8.))
                .gap(px(6.))
                .text_size(px(13.))
                .child(div().flex_1().min_w(px(0.)).truncate().child(label.clone()))
                .child(motion.chevron(themed_icon(
                    lucide_gpui::icon!(chevrons_up_down),
                    14.,
                    c.text_secondary,
                )))
                .into_any_element()
        },
        move |i, _, cx| {
            let Some(&sort) = keys.get(i) else { return };
            cx.update_global(|s: &mut DownloadPageState, _| {
                // Re-selecting the same key must not silently reverse the order.
                let desc = if sort == key && !(native && sort == ModSort::Updated) {
                    s.levilauncher_sort_descending
                } else {
                    sort != ModSort::Name
                };
                apply_sort(s, sort, desc);
            });
        },
    )
    .flat_trigger()
    .rounded(px(9.))
    .fit_trigger_label_with_metrics(px(13.), px(40.))
    .on_open(dismiss_mod_filters);
    let group = h_stack()
        .flex_none()
        .h(height)
        .items_center()
        .rounded(px(10.))
        .border_1()
        .border_color(c.border)
        .bg(c.surface)
        .child(field);
    if native && key == ModSort::Updated {
        return group;
    }
    let (icon, help) = if descending {
        (
            lucide_gpui::icon!(arrow_down),
            t!("Catalog.sort_switch_ascending"),
        )
    } else {
        (
            lucide_gpui::icon!(arrow_up),
            t!("Catalog.sort_switch_descending"),
        )
    };
    group.child(div().w(px(1.)).h(px(17.)).bg(c.border)).child(
        Tooltip::new(help).attach(
            icon_action(c, "catalog-mod-direction", icon)
                .size(height - px(2.))
                .rounded(px(9.))
                .on_click(move |_, _, cx| {
                    cx.update_global(|s: &mut DownloadPageState, _| {
                        let next = !s.levilauncher_sort_descending;
                        apply_sort(s, key, next);
                    });
                }),
        ),
    )
}

pub(super) fn version_picker(c: &ThemeColors, state: &DownloadPageState) -> Dropdown {
    let versions = &state.levilauncher_loader_versions;
    let selected = versions.iter().position(|v| v == &state.levilauncher_selected_loader_version)
        .map_or(0, |i| i + 1);
    let options = std::iter::once(DropdownOption::from(t!("common.all_versions")))
        .chain(versions.iter().cloned().map(DropdownOption::from)).collect::<Vec<_>>();
    Dropdown::new("catalog-mod-version", c, px(112.), options[selected].label.clone(),
        options, selected, true, move |index, _, cx| {
            cx.update_global(|s: &mut DownloadPageState, _| {
                s.levilauncher_selected_loader_version = index.checked_sub(1)
                    .and_then(|i| s.levilauncher_loader_versions.get(i)).cloned().unwrap_or_default();
                s.reset_mod_pagination();
            });
        }).with_height(px(super::toolbar::CONTROL_HEIGHT)).flat_trigger().on_open(dismiss_mod_filters)
}

// Keep both thresholds in a single popover. The eight discrete values can be
// picked directly instead of opening another menu above the first one.
fn threshold_choices(
    c: &ThemeColors,
    id: &'static str,
    caption: SharedString,
    values: [u64; 8],
    current: u64,
    update: fn(&mut DownloadPageState, u64),
) -> Div {
    use crate::ui::components::button::selectable;
    let mut group = v_stack().gap(px(5.)).child(
        div()
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(c.text_secondary)
            .child(caption),
    );
    for row in values.chunks_exact(4) {
        let mut choices = h_stack().w_full().gap(px(4.));
        for &value in row {
            let selected = current == value;
            let label = if value == 0 {
                t!("common.all")
            } else {
                SharedString::from(format!("{value}+"))
            };
            let color = if selected {
                c.accent_text
            } else {
                c.text_primary
            };
            let hover = if selected {
                c.accent_wash
            } else {
                c.surface_hover
            };
            choices = choices.child(
                selectable(&ThemeColors { surface_hover: hover, ..*c }, (id, value as usize))
                    .flex_1()
                    .min_w(px(0.))
                    .h(px(28.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(transparent_black())
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .text_color(color)
                    .when(selected, |b| {
                        b.font_weight(FontWeight::SEMIBOLD).bg(c.accent_wash)
                    })

                    .child(label)
                    .on_click(move |_, _, cx| {
                        if !selected {
                            cx.update_global(|s: &mut DownloadPageState, _| {
                                update(s, value);
                                s.reset_mod_pagination();
                            });
                        }
                    }),
            );
        }
        group = group.child(choices);
    }
    group
}

pub(super) fn advanced_filter_button(c: &ThemeColors, s: &DownloadPageState) -> Div {
    use crate::ui::components::{button, page_shell::card_shadow};
    let open = s.mod_catalog_filters_open;
    let count =
        usize::from(s.levilauncher_min_stars > 0) + usize::from(s.levilauncher_min_downloads > 0);
    let filter = t!("DownloadPage.catalog_filters");
    let label = if count == 0 {
        filter
    } else {
        format!("{filter} {count}").into()
    };
    let height = px(super::toolbar::CONTROL_HEIGHT);
    let trigger = button::secondary_button(c, "catalog-mod-filters", label).min_w(px(84.))
        .h(height)
        .when(open || count != 0, |b| {
            b.bg(c.accent_wash).text_color(c.accent_text)
        })
        .child(themed_icon(
            if open {
                lucide_gpui::icon!(chevron_up)
            } else {
                lucide_gpui::icon!(chevron_down)
            },
            13.,
            c.text_secondary,
        ))
        .on_click(move |_, _, cx| {
            cx.update_global(|s: &mut DownloadPageState, _| s.mod_catalog_filters_open = !open);
        });
    let wrapper = div().relative().flex_none().child(trigger);
    if !open {
        return wrapper;
    }
    let trigger_bounds = std::rc::Rc::new(std::cell::Cell::new(None::<Bounds<Pixels>>));
    let measured = trigger_bounds.clone();
    wrapper
        .on_children_prepainted(move |children, _, _| measured.set(children.first().copied()))
        .child(deferred(
            v_stack()
                .id("catalog-mod-filter-popover")
                .absolute()
                .top(height + px(6.))
                .right_0()
                .w(px(302.))
                .p(px(13.))
                .gap(px(10.))
                .rounded(px(15.))
                .border_1()
                .border_color(c.border)
                .bg(c.paper)
                .shadow(card_shadow())
                .occlude()
                .on_mouse_down_out(move |event, window, cx| {
                    if !trigger_bounds
                        .get()
                        .is_some_and(|bounds| bounds.contains(&event.position))
                    {
                        // Deliberately let the same click open the next control.
                        dismiss_mod_filters(window, cx);
                    }
                })
                .on_key_down(|event, window, cx| {
                    if event.keystroke.key == "escape" {
                        dismiss_mod_filters(window, cx);
                        cx.stop_propagation();
                    }
                })
                .child(threshold_choices(
                    c,
                    "catalog-mod-stars",
                    t!("LeviLaminaMods.min_stars"),
                    STAR_THRESHOLDS.map(u64::from),
                    s.levilauncher_min_stars.into(),
                    |s, v| s.levilauncher_min_stars = v as u32,
                ))
                .child(div().w_full().h(px(1.)).bg(c.border))
                .child(threshold_choices(
                    c,
                    "catalog-mod-downloads",
                    t!("LeviLaminaMods.min_downloads"),
                    DOWNLOAD_THRESHOLDS,
                    s.levilauncher_min_downloads,
                    |s, v| s.levilauncher_min_downloads = v,
                )),
        ))
}

fn fallback_icon(colors: &ThemeColors, edge: Pixels) -> AnyElement {
    div()
        .size(edge)
        .flex_none()
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .bg(Hsla {
            a: 0.08,
            ..colors.accent
        })
        .flex()
        .items_center()
        .justify_center()
        .child(
            svg()
                .path(lucide_gpui::icon!(layers))
                .size(px(20.))
                .text_color(colors.accent),
        )
        .into_any_element()
}

fn render_avatar(
    colors: &ThemeColors,
    url: &str,
    cache: Option<&Entity<BoundedImageCache>>,
    edge: Pixels,
) -> AnyElement {
    let Some(cache) = cache.filter(|_| !url.trim().is_empty()) else {
        return fallback_icon(colors, edge);
    };
    let palette = *colors;
    catalog::Thumbnail {
        cache: cache.clone(),
        source: AssetLocation::Uri(url.to_owned().into()),
        edge,
        radius: px(crate::ui::theme::tokens::radius::SM),
        fit: ObjectFit::Cover,
        placeholder: move || fallback_icon(&palette, edge),
    }.into_any_element()
}

pub(super) fn discovery_row(
    c: &ThemeColors, id: impl Into<ElementId>, compact: bool,
    icon: impl IntoElement, title: SharedString, byline: SharedString, summary: SharedString,
    stats: impl IntoElement, action: impl IntoElement,
) -> Stateful<Div> {
    crate::ui::components::button::selectable(c, id).w_full().min_w(px(0.))
        .h(px(catalog::DISCOVERY_ROW_HEIGHT)).flex_none().px(px(10.)).gap(px(if compact { 10. } else { 14. }))
        .flex().items_center().border_b_1().border_color(c.border)
        .child(center().size(px(38.)).flex_none().rounded(px(8.)).overflow_hidden().child(icon))
        .child(v_stack().flex_1().min_w(px(0.)).gap(px(4.))
            .child(div().flex().min_w(px(0.))
                .when(compact, |header| header.flex_col().gap(px(1.)))
                .when(!compact, |header| header.items_baseline().gap(px(9.)))
                .child(div().min_w(px(0.)).truncate().text_size(px(14.)).line_height(px(18.))
                    .font_weight(FontWeight::MEDIUM).child(title))
                .when(!byline.is_empty(), |header| header.child(div().min_w(px(0.)).truncate()
                    .text_size(px(12.)).line_height(px(16.)).text_color(c.text_secondary).child(byline))))
            .child(div().truncate().text_size(px(13.)).line_height(px(18.))
                .text_color(c.text_secondary).child(summary)))
        .children((!compact).then_some(stats))
        .child(action)
}

// Index versions are hints, not a continuous compatibility range. Keep the
// registry's order; the complete set is available in the project overview.
fn game_hint(versions: &[String]) -> SharedString {
    let mut versions = versions.iter().map(|s| s.trim()).filter(|s| !s.is_empty());
    let Some(first) = versions.next() else {
        return "LeviLamina".into();
    };
    match versions.count() {
        0 => format!("MC {first}").into(),
        more => format!("MC {first} +{more}").into(),
    }
}

pub(super) fn mod_metric(c: &ThemeColors, icon: &'static str, value: u64) -> Div {
    h_stack()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .text_size(px(12.))
        .text_color(c.text_secondary)
        .child(themed_icon(icon, 13., c.text_secondary))
        .child(super::common::format_count(value as f64))
}

pub(super) fn mod_grid_meta(hint: SharedString, metric: Div) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .items_center()
        .gap(px(8.))
        .pr(px(5.))
        .text_size(px(12.))
        .child(div().flex_1().min_w(px(0.)).truncate().child(hint))
        .child(metric)
}

fn render_row(
    mode: ResourceViewMode,
    compact: bool,
    c: &ThemeColors,
    entry: &LeviLaminaModEntry,
    cache: &Entity<BoundedImageCache>,
    sort: ModSort,
) -> Stateful<Div> {
    let avatar = render_avatar(c, &entry.avatar_url, Some(cache), px(if mode == ResourceViewMode::Grid { 40. } else { 38. }));
    let hint = game_hint(&entry.game_versions);
    let downloads = || mod_metric(c, lucide_gpui::icon!(download), entry.downloads);
    let stars = || mod_metric(c, lucide_gpui::icon!(star), entry.stargazer_count.into());
    let id = entry.package_id.clone();
    let install = id.clone();
    let action = catalog::install(c, SharedString::from(format!("levilamina-install-{id}"))).on_click(move |_, _, cx| {
        cx.stop_propagation();
        open_catalog_entry(cx, &install, true);
    });
    let summary = if entry.description.trim().is_empty() {
        t!("LeviLaminaMods.no_description")
    } else {
        super::common::sanitize_single_line(&entry.description).into()
    };
    if mode == ResourceViewMode::List {
        let stats = h_stack().flex_none().items_center().gap(px(12.))
            .text_size(px(12.)).text_color(c.text_secondary)
            .child(downloads())
            .child(stars())
            .when(!entry.updated_at.trim().is_empty(), |row| {
                row.child(super::common::format_date_ymd(&entry.updated_at))
            });
        discovery_row(c, SharedString::from(format!("levilamina-row-{id}")), compact, avatar,
            entry.name.clone().into(), hint, summary, stats, action)
    } else {
        let meta = mod_grid_meta(hint, if sort == ModSort::Stars { stars() } else { downloads() });
        catalog::item_for(mode, c, SharedString::from(format!("levilamina-row-{id}")), avatar,
            entry.name.clone().into(), summary, meta, action)
    }
    .on_click(move |_, _, cx| open_catalog_entry(cx, &id, false))
}

fn open_catalog_entry(cx: &mut App, id: &str, prepare: bool) {
    let entry = cx.read_global(|state: &DownloadPageState, _| {
        state
            .levilauncher_all_mods
            .iter()
            .find(|entry| entry.package_id == id)
            .cloned()
    });
    if let Some(entry) = entry {
        super::mod_install::open_modal(entry, prepare, cx);
    }
}

/// The same compact identity line anchors both mod sources. Keep the primary
/// action on the trailing edge even when a translation or a project name is long.
pub(super) fn project_lead(
    colors: &ThemeColors,
    compact: bool,
    icon: impl IntoElement,
    name: &str,
    author: &str,
) -> Div {
    h_stack().w_full().flex_none().min_w(px(0.)).items_center().gap(px(14.))
        .child(icon)
        .child(v_stack().flex_1().min_w(px(0.)).gap(px(3.))
            .child(div().truncate().text_size(px(if compact { 20. } else { 24. }))
                .line_height(relative(1.2)).font_weight(FontWeight::BOLD).child(name.to_owned()))
            .child(div().truncate().text_size(px(13.)).text_color(colors.text_secondary)
                .child(if author.trim().is_empty() {
                    t!("CurseForge.unknown_author")
                } else {
                    SharedString::from(author.to_owned())
                })))
}

pub(super) fn render_detail_modal_content(
    colors: &ThemeColors,
    cx: &App,
    mod_entry: &LeviLaminaModEntry,
    viewport: Size<Pixels>,
    handle: crate::ui::components::modal::DismissHandle,
) -> Div {
    use super::mod_install_dialog as ui;
    use crate::ui::components::button::primary_button;
    let layout = ui::Layout::new(viewport);
    let mod_id = mod_entry.package_id.clone();

    let state = cx.global::<DownloadPageState>();
    let targets = &state.levilauncher_install_targets;
    let targets_loading = state.levilauncher_install_targets_loading;
    let selected_target_path = state.levilauncher_install_target_path.clone();
    let selected_ver: &str = state.levilauncher_selected_version.as_ref();
    let install_busy = state.levilauncher_install_busy;
    let install_error = state.levilauncher_install_error.clone();
    let detail_state = state.levilauncher_detail_state;
    let targets_started = state.levilauncher_targets_started;
    let request_id = state.levilauncher_install_targets_request_id;
    let selected_target_index = selected_target_path
        .as_ref()
        .and_then(|path| targets.iter().position(|target| &target.path == path))
        .unwrap_or(usize::MAX);
    let selected_target = selected_target_path.as_ref().and_then(|path| {
        targets
            .get(selected_target_index)
            .filter(|target| &target.path == path)
    });
    let versions = selected_target.map_or_else(Vec::new, |target| {
        super::mod_install::compatible_releases(mod_entry, target.loader_version.as_ref())
    });
    let current_ver = versions
        .iter()
        .find(|version| version.as_str() == selected_ver)
        .cloned()
        .unwrap_or_default();

    let variant = selected_target.and_then(|target| {
        crate::core::levilamina::client_variant_for_loader(
            mod_entry,
            &current_ver,
            target.loader_version.as_ref(),
        )
    });
    let registration = selected_target
        .and_then(|target| target.registrations.as_ref())
        .and_then(|records| {
            variant.and_then(|variant| {
                records
                    .iter()
                    .find(|record| record.variant == variant.label)
            })
        });
    let install_label = match registration {
        Some(record) if record.version == current_ver => t!("LeviLaminaMods.reinstall"),
        Some(record)
            if crate::core::levilamina::compare_version_desc(&current_ver, &record.version)
                .is_lt() =>
        {
            t!("LeviLaminaMods.update")
        }
        Some(_) => t!("LeviLaminaMods.downgrade"),
        None => t!("common.install"),
    };
    let registration_known = selected_target.is_some_and(|target| target.registrations.is_some());
    let unsupported_format = mod_entry
        .release_formats
        .get(&current_ver)
        .is_some_and(|format| !matches!(*format, 3 | 4));

    let version_options = versions
        .iter()
        .map(|version| DropdownOption::from(SharedString::from(version.clone())))
        .collect();

    let selected_version_index = versions
        .iter()
        .position(|v| v == &current_ver)
        .unwrap_or(usize::MAX);

    let versions_for_closure = versions.clone();
    let version_target_path = selected_target_path.clone();

    let version_select = Dropdown::new(
        "mod-modal-version-dropdown",
        colors,
        layout.field,
        if targets_loading {
            t!("LeviLaminaMods.checking")
        } else if selected_target.is_none() {
            t!("LeviLaminaMods.select_game_version")
        } else if current_ver.is_empty() {
            t!("LeviLaminaMods.no_compatible_version")
        } else {
            SharedString::from(current_ver.clone())
        },
        version_options,
        selected_version_index,
        !versions.is_empty() && !install_busy,
        move |ix, _window, cx| {
            if let Some(ver) = versions_for_closure.get(ix) {
                let ver_str = ver.clone();
                cx.update_global(|s: &mut DownloadPageState, _cx| {
                    if s.levilauncher_install_targets_request_id == request_id
                        && s.levilauncher_install_target_path == version_target_path
                        && !s.levilauncher_install_busy
                        && !s.levilauncher_install_targets_loading
                    {
                        s.levilauncher_selected_version = SharedString::from(ver_str);
                        s.levilauncher_install_error = None;
                    }
                });
            }
        },
    )
    .with_height(px(35.))
    .rounded(px(crate::ui::theme::tokens::radius::SM));
    let version_select = layout.choice(
        (versions.len() == 1 && !current_ver.is_empty()).then(|| current_ver.clone().into()),
        version_select,
    );

    let target_label = selected_target.map_or_else(
        || {
            SharedString::from(if targets_loading {
                t!("LeviLaminaMods.checking_instances")
            } else if targets.is_empty() {
                t!("LeviLaminaMods.no_compatible_instances")
            } else {
                t!("LeviLaminaMods.select_game_version")
            })
        },
        |target| target.label.clone(),
    );
    let target_options = targets
        .iter()
        .map(|target| DropdownOption::from(target.label.clone()))
        .collect::<Vec<_>>();
    let target_paths = targets
        .iter()
        .map(|target| target.path.clone())
        .collect::<Vec<_>>();
    let target_select = Dropdown::new(
        "mod-modal-target-dropdown",
        colors,
        layout.field,
        target_label,
        target_options,
        selected_target_index,
        !targets_loading && !targets.is_empty() && !install_busy,
        move |index, _window, cx| {
            let Some(path) = target_paths.get(index) else {
                return;
            };
            cx.update_global(|state: &mut DownloadPageState, _cx| {
                if state.levilauncher_install_targets_request_id != request_id
                    || state.levilauncher_install_busy
                    || state.levilauncher_install_targets_loading
                {
                    return;
                }
                let Some(target) = state
                    .levilauncher_install_targets
                    .iter()
                    .find(|target| &target.path == path)
                else {
                    return;
                };
                let selected_version = state
                    .levilauncher_selected_mod
                    .as_ref()
                    .and_then(|entry| {
                        super::mod_install::compatible_releases(
                            entry,
                            target.loader_version.as_ref(),
                        )
                        .into_iter()
                        .next()
                    })
                    .unwrap_or_default();
                state.levilauncher_install_target_path = Some(target.path.clone());
                state.levilauncher_install_target_version = target.game_version.clone();
                state.levilauncher_selected_version = SharedString::from(selected_version);
                state.levilauncher_install_error = None;
            });
        },
    )
    .with_height(px(35.))
    .rounded(px(crate::ui::theme::tokens::radius::SM));
    let target_select = layout.choice(
        selected_target.filter(|_| targets.len() == 1).map(|target| target.label.clone()),
        target_select,
    );

    let image_cache = state.mod_image_cache.as_ref().and_then(|cache| cache.upgrade());
    let header = layout.header(
        colors, render_avatar(colors, &mod_entry.avatar_url, image_cache.as_ref(), px(42.)),
        &mod_entry.name, t!("DownloadPage.filter_levilamina"), &mod_id,
    );
    let installed_label = match (selected_target, registration) {
        (Some(_), Some(record)) => format!(
            "v{} · {}",
            record.version,
            if record.enabled {
                t!("LeviLaminaMods.enabled")
            } else {
                t!("LeviLaminaMods.disabled")
            }
        ),
        (Some(target), None) if target.registrations.is_some() => {
            t!("LeviLaminaMods.not_registered").to_string()
        }
        _ => t!("LeviLaminaMods.status_unknown").to_string(),
    };
    let can_install = detail_state == ModDetailState::Ready
        && targets_started
        && !install_busy
        && !targets_loading
        && !unsupported_format
        && variant.is_some()
        && selected_target.is_some()
        && !current_ver.is_empty();
    let needs_download = detail_state == ModDetailState::Ready
        && targets_started
        && !targets_loading
        && targets.is_empty();

    let mut configuration = ui::body();
    if detail_state == ModDetailState::Loading || targets_loading {
        // Same field widths and row pitch as the populated form.
        let placeholder = || h_stack().w_full().min_h(px(49.)).items_center().justify_between()
            .px(px(12.))
            .child(crate::ui::components::skeleton::text_lines(colors, &[(68., 12.)], px(0.)))
            .child(crate::ui::components::skeleton::text_lines(colors, &[(f32::from(layout.field), 32.)], px(0.)));
        configuration = configuration
            .child(ui::form(colors).child(placeholder()).child(placeholder()))
            .child(ui::note(colors, if targets_loading {
                t!("LeviLaminaMods.checking_instances")
            } else {
                t!("LeviLaminaMods.loading")
            }, false));
    } else if detail_state == ModDetailState::Error {
        configuration = configuration.child(ui::note(colors, t!("LeviLaminaMods.load_failed"), true));
    } else if needs_download {
        // Creating a new game instance is a distinct action, not an empty selector.
        if install_error.is_none() {
            configuration = configuration.child(section_title(colors, t!("LeviLaminaMods.no_compatible_instances")));
        }
        configuration = configuration.child(ui::note(colors, t!("LeviLaminaMods.download_install_hint"), false));
    } else if detail_state == ModDetailState::Ready && targets_started {
        configuration = configuration.child(ui::form(colors)
            .child(ui::row(colors, t!("CurseForgeInstall.target_instance"), target_select, false))
            .child(ui::row(colors, t!("NativeMods.select_version"), version_select, true)));
        if let Some(target) = selected_target {
            configuration = configuration.child(ui::path(colors, target.path.clone()));
            if let Some(variant) = variant {
                let manifest = mod_entry.release_formats.get(&current_ver).map(|format| {
                    let label = t!("LeviLaminaMods.lip_manifest_format", format = format);
                    SharedString::from(format!("{label} · win-x64"))
                });
                let variant_name = if variant.label.is_empty() {
                    t!("LeviLaminaMods.default_variant")
                } else {
                    SharedString::from(format!("#{}", variant.label))
                };
                configuration = configuration
                    .child(ui::fact(colors, t!("LeviLaminaMods.installed_version"), installed_label.into()))
                    .when(!registration_known, |body| body.child(status_notice(
                        colors, t!("LeviLaminaMods.registration_unknown_hint"), false,
                    )))
                    .child(ui::ReleaseDetails {
                        id: ("mod-release-details", request_id as usize).into(),
                        colors: *colors,
                        game: target.game_version.clone(),
                        loader: target.loader_version.clone(),
                        variant: variant_name,
                        manifest,
                        dependencies: variant.dependencies.clone(),
                    });
            }
        }
        let hint = if unsupported_format {
            t!("LeviLaminaMods.unsupported_manifest")
        } else if selected_target.is_none() {
            t!("LeviLaminaMods.select_game_version")
        } else if !can_install && !install_busy {
            t!("LeviLaminaMods.no_compatible_version")
        } else {
            t!("LeviLaminaMods.install_task_hint")
        };
        configuration = configuration.child(ui::note(colors, hint, unsupported_format));
    }
    configuration = configuration.children(install_error.map(|error| status_notice(colors, error, true)));

    let actions = colors.system_actions();
    let action = if detail_state == ModDetailState::Error {
        primary_button(&actions, "mod-retry-detail", t!("common.retry"))
            .on_click(move |_, _, cx| {
                let entry = cx.read_global(|state: &DownloadPageState, _| {
                    (state.levilauncher_install_targets_request_id == request_id
                        && state.levilauncher_detail_state == ModDetailState::Error)
                        .then(|| state.levilauncher_selected_mod.clone())
                        .flatten()
                });
                if let Some(entry) = entry {
                    super::mod_install::open_modal(entry, targets_started, cx);
                }
            })
    } else if needs_download && !install_busy {
        primary_button(&actions, "mod-download-install", t!("DownloadPage.create_install_mod"))
            .on_click(move |_, _, cx| super::mod_install::download_and_install(cx, request_id))
    } else if can_install {
        let install_mod_id = variant.map(|variant| format!("{mod_id}#{}", variant.label)).unwrap_or_default();
        let expected_path = selected_target.map(|target| target.path.clone());
        primary_button(&actions, "mod-modal-install", install_label)
            .on_click(move |_, _, cx| {
                start_mod_install(cx, request_id, install_mod_id.clone(), current_ver.clone(), expected_path.as_ref());
            })
    } else {
        let label = if install_busy { t!("LeviLaminaMods.installing") } else { install_label };
        primary_button(&actions, "mod-modal-install", label)
            .opacity(0.45).tab_stop(false).cursor_default()
    };
    layout.shell(colors, handle, header, configuration,
        Some(&state.levilauncher_install_scroll), action.h(px(34.)).min_w(px(76.)))
}

fn render_project(
    colors: &ThemeColors,
    state: &DownloadPageState,
    entry: &LeviLaminaModEntry,
    request_id: u64,
) -> Div {
    if let ModReadmeState::Ready {
        document,
        items,
        list_state,
    } = &state.levilauncher_readme
    {
        let (document, items, palette) = (document.clone(), items.clone(), *colors);
        let rows = list(list_state.clone(), move |index, _, cx| {
            if index == 0 {
                let state = cx.global::<DownloadPageState>();
                return state.levilauncher_selected_mod.as_ref().map_or_else(
                    || div().into_any_element(),
                    |entry| {
                        render_project_intro(&palette, state, entry, request_id)
                            .pt(px(6.)).pb(px(12.))
                            .into_any_element()
                    },
                );
            }
            div()
                .id(ElementId::NamedInteger(
                    "mod-readme-row".into(),
                    index as u64,
                ))
                .children(items.get(index - 1).map(|item| {
                    crate::ui::components::markdown::render_item(
                        &document,
                        *item,
                        &palette,
                        palette.bg.l < 0.5,
                    )
                }))
                .into_any_element()
        })
        .size_full();
        return div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .overflow_hidden()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .pr(px(8.))
                    .child(rows),
            )
            .child(Scrollbar::for_list(
                "mod-readme-scrollbar",
                list_state,
                colors,
            ));
    }

    let mut intro = render_project_intro(colors, state, entry, request_id);
    match &state.levilauncher_readme {
        ModReadmeState::Loading => {
            intro = intro.child(super::common::document_skeleton(
                colors,
                t!("common.loading"),
            ));
        }
        ModReadmeState::Error(error) => {
            intro = intro.child(status_notice(colors, error.clone(), true));
            if let Some(file) = state.levilauncher_readme_file.clone() {
                intro = intro.child(
                    crate::ui::components::button::secondary_button(
                        colors,
                        "mod-readme-retry",
                        t!("common.retry"),
                    )
                    .on_click(move |_, _, cx| {
                        super::mod_install::load_readme(cx, request_id, file.clone())
                    }),
                );
            }
        }
        _ => {}
    }
    scroll_detail(colors, &state.levilauncher_detail_scroll, intro)
}

fn scroll_detail(colors: &ThemeColors, scroll: &ScrollHandle, content: Div) -> Div {
    div().flex_1().min_h(px(0.)).flex().overflow_hidden()
        .child(div().id("mod-detail-scroll").flex_1().min_w(px(0.)).h_full()
            .overflow_y_scroll().track_scroll(scroll).pr(px(8.)).pt(px(6.)).pb(px(18.)).child(content))
        .child(Scrollbar::new("mod-detail-scrollbar", scroll, colors))
}

fn render_project_intro(
    colors: &ThemeColors,
    state: &DownloadPageState,
    entry: &LeviLaminaModEntry,
    request_id: u64,
) -> Div {
    let tags = visible_tags(&entry.tags).collect::<Vec<_>>();
    let readmes = entry.readmes.iter().map(|readme| {
        let file = SharedString::from(readme.file.clone());
        let active = state.levilauncher_readme_file.as_ref() == Some(&file);
        let label: SharedString = if readme.lang.trim().is_empty() { file.clone() } else { readme.lang.clone().into() };
        TabItem::new(file.clone(), label, active, move |_, cx| {
            super::mod_install::load_readme(cx, request_id, file.clone());
        })
    }).collect::<Vec<_>>();
    let metrics = [
        (t!("LeviLaminaMods.column_downloads"), super::common::format_count(entry.downloads as f64)),
        (t!("LeviLaminaMods.column_stars"), entry.stargazer_count.to_string().into()),
        (t!("LeviLaminaMods.column_updated"), super::common::format_date_ymd(&entry.updated_at)),
    ];
    v_stack().w_full().min_w(px(0.)).gap(px(12.))
        .child(h_stack().w_full().items_center().flex_wrap().gap(px(16.))
            .children(metrics.into_iter().map(|(label, value)| {
                h_stack().items_center().gap(px(5.)).text_size(px(13.))
                    .child(div().text_color(colors.text_secondary).child(label))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(value))
            })))
        .when(!entry.description.trim().is_empty(), |intro| intro.child(
            div().text_size(px(14.)).line_height(relative(1.5)).child(entry.description.clone()),
        ))
        .when(!entry.license.is_empty(), |intro| intro.child(info_row(
            colors, t!("AboutSection.dependencies.license"), entry.license.clone(),
        )))
        .when(!entry.game_versions.is_empty(), |intro| intro.child(info_row(
            colors, SharedString::from("Minecraft"), overview_tags(colors, entry.game_versions.iter().map(String::as_str)),
        )))
        .when(!tags.is_empty(), |intro| intro.child(overview_tags(colors, tags)))
        .when(readmes.len() > 1, |intro| intro.child(Tabs::new("mod-readme-language", colors, readmes)
            .section_tabs().height(px(34.))))
}

fn status_notice(colors: &ThemeColors, message: SharedString, error: bool) -> Div {
    let color = if error {
        colors.danger
    } else {
        colors.text_secondary
    };
    div()
        .w_full()
        .flex()
        .items_start()
        .gap(px(8.))
        .px(px(10.))
        .py(px(8.))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .bg(Hsla { a: 0.06, ..color })
        .child(
            svg()
                .path(lucide_gpui::icon!(info))
                .size(px(14.))
                .flex_none()
                .text_color(color),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(12.))
                .text_color(color)
                .child(message),
        )
}

fn section_title(colors: &ThemeColors, label: SharedString) -> Div {
    div()
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_primary)
        .child(label)
}

fn visible_tags(tags: &[String]) -> impl Iterator<Item = &str> {
    tags.iter().map(|tag| tag.trim()).filter(|tag| {
        !tag.is_empty()
            && !tag.split_once(':').is_some_and(|(key, _)| {
                key.eq_ignore_ascii_case("platform") || key.eq_ignore_ascii_case("type")
            })
    })
}

fn overview_tags<'a>(colors: &ThemeColors, tags: impl IntoIterator<Item = &'a str>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap(px(5.))
        .children(tags.into_iter().map(|tag| {
            div()
                .max_w(relative(1.))
                .truncate()
                .px(px(6.))
                .py(px(2.))
                .text_size(px(11.))
                .text_color(colors.text_muted)
                .bg(Hsla {
                    a: 0.04,
                    ..colors.text_primary
                })
                .rounded(px(crate::ui::theme::tokens::radius::XS))
                .child(tag.to_owned())
        }))
}

fn info_row(colors: &ThemeColors, label: SharedString, value: impl IntoElement) -> Div {
    div()
        .w_full()
        .flex()
        .items_start()
        .gap(px(10.))
        .child(
            div()
                .flex_none()
                .text_size(px(11.))
                .text_color(colors.text_muted)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(12.))
                .text_color(colors.text_primary)
                .child(value),
        )
}

fn start_mod_install(
    cx: &mut App,
    request_id: u64,
    package_id: String,
    version: String,
    expected_path: Option<&SharedString>,
) {
    let valid = cx.read_global(|state: &DownloadPageState, _| {
        state.levilauncher_modal_open
            && state.levilauncher_detail_state == ModDetailState::Ready
            && state.levilauncher_install_targets_request_id == request_id
            && !state.levilauncher_install_busy
            && !state.levilauncher_install_targets_loading
            && state.levilauncher_install_target_path.as_ref() == expected_path
            && state.levilauncher_selected_version.as_ref() == version.as_str()
            && state
                .levilauncher_selected_mod
                .as_ref()
                .is_some_and(|entry| {
                    state
                        .levilauncher_install_targets
                        .iter()
                        .find(|target| Some(&target.path) == expected_path)
                        .and_then(|target| {
                            crate::core::levilamina::client_variant_for_loader(
                                entry,
                                &version,
                                target.loader_version.as_ref(),
                            )
                        })
                        .is_some_and(|variant| {
                            package_id == format!("{}#{}", entry.package_id, variant.label)
                        })
                })
    });
    if !valid {
        return;
    }
    if version.trim().is_empty() {
        cx.update_global(|state: &mut DownloadPageState, _cx| {
            state.levilauncher_install_error = Some(t!("LeviLaminaMods.no_version"));
        });
        return;
    }
    let target = cx.read_global(|state: &DownloadPageState, _cx| {
        state
            .levilauncher_install_target_path
            .clone()
            .map(|path| (path, state.levilauncher_install_target_version.to_string()))
    });
    let Some((game_directory, game_version)) = target else {
        cx.update_global(|state: &mut DownloadPageState, _cx| {
            state.levilauncher_install_error = Some(t!("LeviLaminaMods.select_game_version"));
        });
        return;
    };
    cx.update_global(|state: &mut DownloadPageState, _cx| {
        state.levilauncher_install_busy = true;
        state.levilauncher_install_error = None;
    });
    let request = crate::core::levilamina::LeviLaminaInstallRequest::Mod {
        game_directory: std::path::PathBuf::from(game_directory.as_ref()),
        game_version,
        package_id,
        version,
    };
    match crate::core::levilamina::start_install(request) {
        Ok(_handle) => super::mod_install::dismiss_modal(cx),
        Err(error) => {
            cx.update_global(|state: &mut DownloadPageState, _cx| {
                state.levilauncher_install_busy = false;
                state.levilauncher_install_error = Some(SharedString::from(error));
            });
        }
    }
}

pub(super) fn render_dependencies_list(
    colors: &ThemeColors,
    deps: &std::collections::HashMap<String, String>,
    _i18n: &I18n,
) -> AnyElement {
    if deps.is_empty() {
        return div()
            .text_size(px(12.))
            .text_color(colors.text_muted)
            .child(t!("LeviLaminaMods.no_dependencies"))
            .into_any_element();
    }

    let mut list = div()
        .w_full()
        .flex()
        .flex_col()
        .border_t_1()
        .border_color(Hsla {
            a: 0.12,
            ..colors.border
        });

    let mut ordered = deps.iter().collect::<Vec<_>>();
    ordered.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    for (dep_name, dep_req) in ordered {
        list = list.child(
            div()
                .flex()
                .items_start()
                .gap(px(10.))
                .px(px(4.))
                .py(px(6.))
                .border_b_1()
                .border_color(Hsla {
                    a: 0.10,
                    ..colors.border
                })
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(colors.text_primary)
                        .flex_1()
                        .min_w(px(0.))
                        .child(dep_name.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.text_secondary)
                        .max_w(relative(0.42))
                        .child(dep_req.clone()),
                ),
        );
    }

    list.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{LeviLaminaModEntry, ModSort, compare_entries, contains_ignore_ascii_case};

    #[test]
    fn game_hint_does_not_imply_a_continuous_range_or_invent_support() {
        assert_eq!(super::game_hint(&[]).as_ref(), "LeviLamina");
        assert_eq!(super::game_hint(&[" 1.26.60 ".into()]).as_ref(), "MC 1.26.60");
        let games = [" ".into(), "1.26.40".into(), "1.26.60".into(), "1.26.70".into()];
        assert_eq!(super::game_hint(&games).as_ref(), "MC 1.26.40 +2");
    }

    #[test]
    fn catalog_search_matches_ascii_case_without_allocating_the_haystack() {
        assert!(contains_ignore_ascii_case("LeviLamina", "levilamina"));
        assert!(contains_ignore_ascii_case(
            "github.com/Test/Mod",
            "test/mod"
        ));
        assert!(!contains_ignore_ascii_case("mod", "longer"));
        assert!(contains_ignore_ascii_case("mod", ""));
    }

    #[test]
    fn sort_menu_has_one_row_per_supported_key() {
        use ModSort::{Downloads, Name, Stars, Updated};
        assert_eq!(super::sort_keys(false), &[Updated, Name, Stars, Downloads]);
        assert_eq!(super::sort_keys(true), &[Updated, Name]);
    }

    #[test]
    fn catalog_metric_sort_uses_exact_values_and_stable_ties() {
        let a = LeviLaminaModEntry {
            name: "A".into(),
            package_id: "github.com/Test/A".into(),
            stargazer_count: 17,
            downloads: 1000,
            updated_at: "2026-11-01".into(),
            ..Default::default()
        };
        let b = LeviLaminaModEntry {
            name: "B".into(),
            package_id: "github.com/Test/B".into(),
            stargazer_count: 20,
            downloads: 999,
            updated_at: "2026-11-02".into(),
            ..Default::default()
        };
        assert!(compare_entries(&a, &b, ModSort::Downloads, true).is_lt());
        assert!(compare_entries(&a, &b, ModSort::Stars, true).is_gt());
        assert!(compare_entries(&a, &b, ModSort::Updated, true).is_gt());
        assert!(compare_entries(&a, &b, ModSort::Name, false).is_lt());
        assert!(compare_entries(&a, &b, ModSort::Downloads, false).is_gt());
    }
}


#[cfg(test)]
mod mod_grid_capacity_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn grid_uses_whole_rows_and_resize_retains_the_original_result() {
        assert_eq!(catalog::grid_capacity(px(1069.), px(428.)), 9);
        assert_eq!(catalog::grid_capacity(px(760.), px(405.)), 6);
        assert_eq!(catalog::grid_capacity(px(1280.), px(565.)), 16);
        assert_eq!(LIST_PAGE_SIZE, 6);
        let (page, anchor) = reflow_page(1, 6, None, 9);
        assert_eq!((page, anchor), (0, 6));
        let (page, anchor) = reflow_page(page, 9, Some(anchor), 16);
        assert_eq!((page, anchor), (0, 6));
        assert_eq!(reflow_page(page, 16, Some(anchor), 6), (1, 6));
        assert_eq!(reflow_page(2, 6, Some(6), 9), (1, 12));
    }
}
