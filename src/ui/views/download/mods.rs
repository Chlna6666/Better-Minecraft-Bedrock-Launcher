use super::native::NativeModPanelRenderCache;
use crate::core::levilamina::{LeviLaminaModEntry, mod_matches_loader_version};
use crate::ui::components::button::{Button, IconButton};
use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::scroll::ScrollableElement as _;
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::download::state::{DownloadPageState, ModDetailState, ModReadmeState, ModSort};
use gpui::*;

const STARS_WIDTH: f32 = 76.;
const DOWNLOADS_WIDTH: f32 = 96.;
const UPDATED_WIDTH: f32 = 106.;
const ACTION_WIDTH: f32 = 76.;
const ROW_HEIGHT: f32 = 80.;
const ACTION_HEIGHT: f32 = 34.;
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
}

impl CatalogQuery {
    fn from_state(state: &DownloadPageState) -> Self {
        Self {
            revision: state.levilauncher_catalog_revision,
            count: state.levilauncher_all_mods.len(),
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

fn reset_page(state: &mut DownloadPageState) {
    state.levilauncher_page_index = 0;
    state.levilauncher_scroll.set_offset(point(px(0.), px(0.)));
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
    let version = query.loader_version.as_ref();
    // Index game versions are hints, not install-time compatibility proofs.
    // Match their numeric prefix against every exact supported build.
    let numeric = |value: &str| -> Option<Vec<u32>> {
        value.split('.').map(|part| part.parse().ok()).collect()
    };
    let supported = state.levilamina_support.versions.iter()
        .filter(|(_, releases)| releases.iter().any(|release| release == version))
        .filter_map(|(game, _)| numeric(game))
        .collect::<Vec<_>>();
    indices.clear();
    indices.extend(state.levilauncher_all_mods.iter().enumerate().filter_map(|(index, m)| {
        if m.downloads < query.min_downloads || m.stargazer_count < query.min_stars {
            return None;
        }
        if !search.is_empty()
            && !contains_ignore_ascii_case(&m.name, &search)
            && !contains_ignore_ascii_case(&m.description, &search)
            && !contains_ignore_ascii_case(&m.package_id, &search)
            && !m.tags.iter().any(|tag| contains_ignore_ascii_case(tag, &search))
        {
            return None;
        }
        if !mod_matches_loader_version(m, loader, "") {
            return None;
        }
        if !supported.is_empty() && !m.game_versions.is_empty()
            && !m.game_versions.iter().filter_map(|game| numeric(game)).any(|game| {
                supported.iter().any(|build| build.starts_with(&game))
            })
        {
            return None;
        }
        Some(index)
    }));
    indices.sort_unstable_by(|&a, &b| compare_entries(
        &state.levilauncher_all_mods[a],
        &state.levilauncher_all_mods[b],
        query.sort,
        query.descending,
    ));
}

pub(super) fn render_mod_panel(
    cx: &mut App,
    colors: &ThemeColors,
    cache: &mut ModPanelRenderCache,
    native_cache: &mut NativeModPanelRenderCache,
    image_cache: &Entity<BoundedImageCache>,
    window_height: Pixels,
) -> Div {
    let i18n = cx.global::<I18n>().clone();
    let native_source = cx.read_global(|state: &DownloadPageState, _cx| {
        state.levilauncher_selected_loader == "native"
    });
    if native_source {
        return super::native::render_panel(cx, colors, native_cache);
    }
    {
        let state = cx.global::<DownloadPageState>();
        if let Some(err) = state.levilauncher_error.clone() {
            return render_error_state(colors, &err, &i18n);
        }
        if !state.levilauncher_loaded {
            return render_loading_state(colors, state, window_height);
        }
    }

    let state = cx.global::<DownloadPageState>();
    let query = CatalogQuery::from_state(state);
    if cache.query.as_ref() != Some(&query) {
        rebuild_catalog(state, &query, &mut cache.indices);
        cache.query = Some(query);
    }

    let total_mods = cache.indices.len();
    let page_size = state.levilauncher_page_size.max(1);
    let total_pages = total_mods.div_ceil(page_size);
    let page_index = state.levilauncher_page_index.min(total_pages.saturating_sub(1));
    let start = page_index * page_size;
    let end = (start + page_size).min(total_mods);
    let main_content = if total_mods == 0 {
        render_empty_state(colors, &i18n)
    } else {
        render_list(colors, state, &cache.indices[start..end], image_cache)
    };

    div()
        .size_full()
        .flex()
        .flex_col()
        .child(render_filters(colors, state, Some(total_mods)))
        .child(render_list_header(colors, state))
        .child(
            div()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .track_scroll(&state.levilauncher_scroll)
                .child(main_content),
        )
        .child(render_pagination(colors, page_index, total_pages, total_mods, &i18n))
}

fn catalog_row_shell(colors: &ThemeColors) -> Div {
    div().w_full().h(px(ROW_HEIGHT)).flex_none().px(px(14.)).py(px(8.))
        .flex().items_center().gap(px(12.))
        .border_b_1().border_color(Hsla { a: 0.10, ..colors.border })
}

fn render_loading_state(colors: &ThemeColors, state: &DownloadPageState, window_height: Pixels) -> Div {
    use crate::ui::components::skeleton::{skeleton_count, skeleton_text, static_block};
    let count = skeleton_count(window_height, ROW_HEIGHT, state.levilauncher_page_size.max(1));
    let block = |width, height| static_block(px(width), px(height), px(4.), colors.text_secondary, 0.10);
    let column = |width, placeholder| div().w(px(width)).flex_none().flex().justify_end()
        .child(block(placeholder, 10.));
    div().size_full().flex().flex_col().overflow_hidden()
        .child(render_filters(colors, state, None))
        .child(render_list_header(colors, state))
        .child(div().flex_1().min_h(px(0.)).overflow_hidden().flex().flex_col()
            .children((0..count).map(|index| {
                catalog_row_shell(colors)
                    .child(div().flex_1().min_w(px(0.)).flex().items_center().gap(px(10.))
                        .child(block(40., 40.).flex_none())
                        .child(div().flex_1().min_w(px(0.)).overflow_hidden().child(
                            skeleton_text(SharedString::from(format!("levilamina-skeleton-text-{index}")),
                                div().w_full().flex().flex_col().gap(px(6.))
                                    .child(block(144., 13.).max_w(relative(1.)))
                                    .child(block(220., 10.).max_w(relative(1.)))
                                    .child(block(290., 10.).max_w(relative(1.))))
                        )))
                    .child(column(STARS_WIDTH, 36.))
                    .child(column(DOWNLOADS_WIDTH, 48.))
                    .child(column(UPDATED_WIDTH, 76.))
                    .child(block(ACTION_WIDTH, ACTION_HEIGHT).flex_none())
            })))
        .child(div().w_full().h(px(53.)).flex_none().bg(colors.surface)
            .border_t_1().border_color(Hsla { a: 0.08, ..colors.border })
            .flex().items_center().justify_center().child(block(104., 12.)))
}

fn render_error_state(colors: &ThemeColors, err: &SharedString, _i18n: &I18n) -> Div {
    let err_str = err.to_string();
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(16.))
        .child(
            div()
                .w(px(64.))
                .h(px(64.))
                .rounded(px(crate::ui::theme::tokens::radius::MD))
                .bg(Hsla {
                    a: 0.1,
                    ..colors.danger
                })
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path(lucide_gpui::icon!(info))
                        .size(px(32.))
                        .text_color(colors.danger),
                ),
        )
        .child(
            div()
                .text_size(px(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_primary)
                .child(t!("LeviLaminaMods.load_failed")),
        )
        .child(
            div()
                .text_size(px(13.))
                .text_color(colors.text_muted)
                .child(err_str),
        )
        .child(
            Button::new("retry-fetch-mods")
                .label(t!("LeviLaminaMods.reload"))
                .bg(colors.accent)
                .text_color(colors.btn_primary_text)
                .on_click(|_ev, _window, cx| {
                    crate::core::levilamina::clear_cache();
                    cx.update_global(|s: &mut DownloadPageState, _cx| {
                        s.levilauncher_loaded = false;
                        s.levilauncher_loading = false;
                        s.levilauncher_error = None;
                    });
                }),
        )
}

fn render_empty_state(colors: &ThemeColors, _i18n: &I18n) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .py(px(64.))
        .gap(px(12.))
        .child(
            svg()
                .path(lucide_gpui::icon!(search_x))
                .size(px(48.))
                .text_color(colors.text_muted),
        )
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.text_primary)
                .child(t!("LeviLaminaMods.empty")),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(colors.text_muted)
                .child(t!("LeviLaminaMods.empty_hint")),
        )
}

fn render_filters(colors: &ThemeColors, state: &DownloadPageState, count: Option<usize>) -> Div {
    let downloads = state.levilauncher_min_downloads;
    let stars = state.levilauncher_min_stars;
    let download_options = DOWNLOAD_THRESHOLDS.iter().map(|&value| {
        DropdownOption::from(if value == 0 {
            t!("common.all")
        } else {
            SharedString::from(format!("{value}+"))
        })
    }).collect();
    let star_options = STAR_THRESHOLDS.iter().map(|&value| {
        DropdownOption::from(if value == 0 {
            t!("common.all")
        } else {
            SharedString::from(format!("{value}+"))
        })
    }).collect();
    let downloads_select = Dropdown::new(
        "mod-min-downloads", colors, px(94.),
        if downloads == 0 { t!("common.all") } else { SharedString::from(format!("{downloads}+")) },
        download_options, DOWNLOAD_THRESHOLDS.iter().position(|&value| value == downloads).unwrap_or(0),
        true,
        |index, _window, cx| {
            if let Some(&value) = DOWNLOAD_THRESHOLDS.get(index) {
                cx.update_global(|state: &mut DownloadPageState, _cx| {
                    state.levilauncher_min_downloads = value;
                    reset_page(state);
                });
            }
        },
    ).with_height(px(28.));
    let stars_select = Dropdown::new(
        "mod-min-stars", colors, px(80.),
        if stars == 0 { t!("common.all") } else { SharedString::from(format!("{stars}+")) },
        star_options, STAR_THRESHOLDS.iter().position(|&value| value == stars).unwrap_or(0),
        true,
        |index, _window, cx| {
            if let Some(&value) = STAR_THRESHOLDS.get(index) {
                cx.update_global(|state: &mut DownloadPageState, _cx| {
                    state.levilauncher_min_stars = value;
                    reset_page(state);
                });
            }
        },
    ).with_height(px(28.));

    div().w_full().flex_none().flex().flex_wrap().items_center().gap(px(8.))
        .px(px(14.)).py(px(6.))
        .text_size(px(12.)).text_color(colors.text_secondary)
        .child(t!("LeviLaminaMods.min_stars"))
        .child(stars_select)
        .child(t!("LeviLaminaMods.min_downloads"))
        .child(downloads_select)
        .when(stars != 0 || downloads != 0, |element| {
            element.child(crate::ui::components::button::ghost_button(
                colors, "mod-reset-metrics", t!("LeviLaminaMods.reset_filters"),
            ).on_click(|_, _, cx| {
                cx.update_global(|state: &mut DownloadPageState, _cx| {
                    state.levilauncher_min_stars = 0;
                    state.levilauncher_min_downloads = 0;
                    reset_page(state);
                });
            }))
        })
        .child(div().ml_auto().text_color(colors.text_muted)
            .child(count.map_or_else(|| t!("common.loading"), |count| t!("LeviLaminaMods.count", count = count))))
}

fn sort_header(
    colors: &ThemeColors,
    state: &DownloadPageState,
    sort: ModSort,
    id: &'static str,
    label: SharedString,
    width: Option<f32>,
) -> AnyElement {
    let selected = state.levilauncher_sort == sort;
    let color = if selected { colors.accent } else { colors.text_muted };
    let mut header = div().id(id).flex().items_center().gap(px(4.))
        .cursor_pointer().text_size(px(11.)).text_color(color)
        .child(label)
        .when(selected, |element| {
            element.child(if state.levilauncher_sort_descending { "↓" } else { "↑" })
        })
        .on_click(move |_, _, cx| {
            cx.update_global(|state: &mut DownloadPageState, _cx| {
                if state.levilauncher_sort == sort {
                    state.levilauncher_sort_descending = !state.levilauncher_sort_descending;
                } else {
                    state.levilauncher_sort = sort;
                    state.levilauncher_sort_descending = sort != ModSort::Name;
                }
                reset_page(state);
            });
        });
    header = match width {
        Some(width) => header.w(px(width)).flex_none().justify_end(),
        None => header.flex_1().min_w(px(0.)),
    };
    header.into_any_element()
}

fn render_list_header(colors: &ThemeColors, state: &DownloadPageState) -> Div {
    div().w_full().flex_none().flex().items_center().gap(px(12.))
        .px(px(14.)).py(px(6.))
        .border_t_1().border_b_1().border_color(Hsla { a: 0.12, ..colors.border })
        .bg(Hsla { a: 0.035, ..colors.text_primary })
        .child(sort_header(colors, state, ModSort::Name, "mod-sort-name", t!("LeviLaminaMods.column_name"), None))
        .child(sort_header(colors, state, ModSort::Stars, "mod-sort-stars", t!("LeviLaminaMods.column_stars"), Some(STARS_WIDTH)))
        .child(sort_header(colors, state, ModSort::Downloads, "mod-sort-downloads", t!("LeviLaminaMods.column_downloads"), Some(DOWNLOADS_WIDTH)))
        .child(sort_header(colors, state, ModSort::Updated, "mod-sort-updated", t!("LeviLaminaMods.column_updated"), Some(UPDATED_WIDTH)))
        .child(div().w(px(ACTION_WIDTH)).flex_none())
}

fn render_list(
    colors: &ThemeColors,
    state: &DownloadPageState,
    indices: &[usize],
    image_cache: &Entity<BoundedImageCache>,
) -> Div {
    div().w_full().flex().flex_col().children(indices.iter().map(|&index| {
        render_row(colors, &state.levilauncher_all_mods[index], index, image_cache)
    }))
}

fn fallback_icon(colors: &ThemeColors) -> AnyElement {
    div().size(px(40.)).flex_none()
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .bg(Hsla { a: 0.08, ..colors.accent })
        .flex().items_center().justify_center()
        .child(svg().path(lucide_gpui::icon!(layers)).size(px(20.)).text_color(colors.accent))
        .into_any_element()
}

fn render_avatar(colors: &ThemeColors, url: &str, cache: Option<&Entity<BoundedImageCache>>) -> AnyElement {
    let Some(cache) = cache.filter(|_| !url.trim().is_empty()) else {
        return fallback_icon(colors);
    };
    let palette = *colors;
    img(url.to_owned()).size(px(40.)).flex_none()
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .object_fit(ObjectFit::Cover).image_cache(cache)
        .with_loading(move || fallback_icon(&palette))
        .with_fallback(move || fallback_icon(&palette))
        .into_any_element()
}

fn render_row(
    colors: &ThemeColors,
    entry: &LeviLaminaModEntry,
    index: usize,
    image_cache: &Entity<BoundedImageCache>,
) -> AnyElement {
    let avatar = render_avatar(colors, &entry.avatar_url, Some(image_cache));
    let versions = entry.game_versions.iter().take(3).map(String::as_str).collect::<Vec<_>>().join(" · ");
    let versions = if entry.game_versions.len() > 3 {
        format!("{versions} +{}", entry.game_versions.len() - 3)
    } else { versions };
    let mut metadata = entry.package_id.clone();
    for tag in entry.tags.iter().take(2) {
        metadata.push_str(" · ");
        metadata.push_str(tag);
    }
    let id = entry.package_id.clone();
    let install_id = id.clone();
    let hover = Hsla { a: 0.05, ..colors.accent };
    catalog_row_shell(colors).id(ElementId::NamedInteger("levilamina-row".into(), index as u64))
        .hover(move |element| element.bg(hover))
        .child(div().id(ElementId::NamedInteger("levilamina-row-detail".into(), index as u64))
            .flex_1().min_w(px(0.)).flex().items_center().gap(px(12.)).cursor_pointer()
        .child(
            div().flex_1().min_w(px(0.)).flex().items_center().gap(px(10.))
                .child(avatar)
                .child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(px(2.))
                    .child(div().flex().items_center().gap(px(8.)).min_w(px(0.))
                        .child(div().min_w(px(0.)).overflow_hidden().text_ellipsis()
                            .text_size(px(13.)).font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text_primary).child(entry.name.clone()))
                        .when(!versions.is_empty(), |element| element.child(
                            div().flex_none().max_w(px(155.)).overflow_hidden().text_ellipsis()
                                .text_size(px(10.)).text_color(colors.text_muted).child(versions)
                        )))
                    .child(div().text_size(px(11.)).text_color(colors.text_muted)
                        .overflow_hidden().text_ellipsis().child(metadata))
                    .child(div().text_size(px(12.)).text_color(colors.text_secondary)
                        .overflow_hidden().text_ellipsis().child(if entry.description.is_empty() {
                            t!("LeviLaminaMods.no_description").to_string()
                        } else { entry.description.clone() })))
        )
        .child(div().w(px(STARS_WIDTH)).flex_none().flex().justify_end().items_center().gap(px(4.))
            .text_size(px(12.)).text_color(colors.text_secondary)
            .child(svg().path(lucide_gpui::icon!(star)).size(px(12.)).text_color(colors.text_muted))
            .child(entry.stargazer_count.to_string()))
        .child(div().w(px(DOWNLOADS_WIDTH)).flex_none().flex().justify_end().items_center().gap(px(4.))
            .text_size(px(12.)).text_color(colors.text_secondary)
            .child(svg().path(lucide_gpui::icon!(download)).size(px(12.)).text_color(colors.text_muted))
            .child(entry.downloads.to_string()))
        .child(div().w(px(UPDATED_WIDTH)).flex_none().flex().justify_end()
            .text_size(px(11.)).text_color(colors.text_muted).child(entry.updated_at.clone()))
        .on_click(move |_, _, cx| open_catalog_entry(cx, index, &id, false)))
        .child(div().id(ElementId::NamedInteger("levilamina-row-install".into(), index as u64))
            .w(px(ACTION_WIDTH)).h(px(ACTION_HEIGHT)).flex_none()
            .flex().items_center().justify_center().gap(px(5.))
            .rounded(px(crate::ui::theme::tokens::radius::SM))
            .bg(colors.accent).text_color(colors.btn_primary_text)
            .cursor_pointer().hover({
                let hover = colors.accent_hover;
                move |style| style.bg(hover)
            })
            .child(svg().path(lucide_gpui::icon!(download)).size(px(14.)).flex_none().text_color(colors.btn_primary_text))
            .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child(t!("common.install")))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                open_catalog_entry(cx, index, &install_id, true);
            }))
        .into_any_element()
}

fn open_catalog_entry(cx: &mut App, index: usize, id: &str, prepare: bool) {
    let entry = cx.read_global(|state: &DownloadPageState, _| {
        state.levilauncher_all_mods.get(index).filter(|entry| entry.package_id == id).cloned()
    });
    if let Some(entry) = entry {
        super::mod_install::open_modal(entry, prepare, cx);
    }
}


fn render_pagination(
    colors: &ThemeColors,
    page_index: usize,
    total_pages: usize,
    _total_mods: usize,
    _i18n: &I18n,
) -> Div {
    if total_pages <= 1 {
        return div();
    }

    let prev_disabled = page_index == 0;
    let next_disabled = page_index + 1 >= total_pages;

    div()
        .w_full()
        .px(px(20.))
        .py(px(10.))
        .bg(colors.surface)
        .border_t_1()
        .border_color(Hsla {
            a: 0.08,
            ..colors.border
        })
        .flex()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .child(
            IconButton::new("mod-prev-page", lucide_gpui::icon!(chevron_left))
                .icon_color(colors.text_secondary)
                .w(px(32.))
                .h(px(32.))
                .disabled(prev_disabled)
                .on_click(move |_ev, _window, cx| {
                    cx.update_global(|s: &mut DownloadPageState, _cx| {
                        if page_index > 0 {
                            s.levilauncher_page_index = page_index - 1;
                            s.levilauncher_scroll.set_offset(point(px(0.), px(0.)));
                        }
                    });
                }),
        )
        .child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.text_primary)
                .child(t!(
                    "LeviLaminaMods.page_info",
                    current = page_index + 1,
                    total = total_pages
                )),
        )
        .child(
            IconButton::new("mod-next-page", lucide_gpui::icon!(chevron_right))
                .icon_color(colors.text_secondary)
                .w(px(32.))
                .h(px(32.))
                .disabled(next_disabled)
                .on_click(move |_ev, _window, cx| {
                    cx.update_global(|s: &mut DownloadPageState, _cx| {
                        if page_index + 1 < total_pages {
                            s.levilauncher_page_index = page_index + 1;
                            s.levilauncher_scroll.set_offset(point(px(0.), px(0.)));
                        }
                    });
                }),
        )
}

pub(super) fn render_detail_modal_content(
    colors: &ThemeColors,
    cx: &App,
    mod_entry: &LeviLaminaModEntry,
    window_width: Pixels,
) -> Div {
    let i18n = cx.global::<I18n>();
    let compact = window_width < px(700.);
    let mod_id = mod_entry.package_id.clone();
    let mod_name = mod_entry.name.clone();
    let mod_desc = mod_entry.description.clone();
    let mod_updated = mod_entry.updated_at.clone();
    let mod_stars = mod_entry.stargazer_count;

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
    let selected_target = selected_target_path.as_ref()
        .and_then(|path| targets.get(selected_target_index).filter(|target| &target.path == path));
    let versions = selected_target.map_or_else(Vec::new, |target| {
        super::mod_install::compatible_releases(mod_entry, target.loader_version.as_ref())
    });
    let current_ver = versions
        .iter()
        .find(|version| version.as_str() == selected_ver)
        .cloned()
        .unwrap_or_default();

    let variant = selected_target.and_then(|target| {
        crate::core::levilamina::client_variant_for_loader(mod_entry, &current_ver, target.loader_version.as_ref())
    });
     let registration = selected_target.and_then(|target| target.registrations.as_ref())
        .and_then(|records| variant.and_then(|variant| records.iter().find(|record| record.variant == variant.label)));
    let install_label = match registration {
        Some(record) if record.version == current_ver => t!("LeviLaminaMods.reinstall"),
        Some(record) if crate::core::levilamina::compare_version_desc(&current_ver, &record.version).is_lt() => t!("LeviLaminaMods.update"),
        Some(_) => t!("LeviLaminaMods.downgrade"),
        None => t!("common.install"),
    };
    let registration_known = selected_target.is_some_and(|target| target.registrations.is_some());
    let unsupported_format = mod_entry.release_formats.get(&current_ver).is_some_and(|format| !matches!(*format, 3 | 4));

    let mut version_options: Vec<DropdownOption> = Vec::with_capacity(versions.len());
    for version in &versions {
        let label = match mod_entry.release_formats.get(version) {
            Some(format) => format!("{version} · Lip {format}"),
            None => version.clone(),
        };
        version_options.push(DropdownOption::from(SharedString::from(label)));
    }

    let selected_version_index = versions.iter().position(|v| v == &current_ver).unwrap_or(usize::MAX);

    let versions_for_closure = versions.clone();
    let version_target_path = selected_target_path.clone();

    let version_select = Dropdown::new(
        "mod-modal-version-dropdown",
        colors,
        px(if compact { 160. } else { 196. }),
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
    .with_height(px(32.))
    .rounded(px(crate::ui::theme::tokens::radius::SM))
    .into_any_element();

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
    let target_paths = targets.iter().map(|target| target.path.clone()).collect::<Vec<_>>();
    let target_select = Dropdown::new(
        "mod-modal-target-dropdown",
        colors,
        px(if compact { 230. } else { 340. }),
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
                let Some(target) = state.levilauncher_install_targets.iter().find(|target| &target.path == path) else {
                    return;
                };
                let selected_version = state.levilauncher_selected_mod.as_ref()
                    .and_then(|entry| super::mod_install::compatible_releases(entry, target.loader_version.as_ref()).into_iter().next())
                    .unwrap_or_default();
                state.levilauncher_install_target_path = Some(target.path.clone());
                state.levilauncher_install_target_version = target.game_version.clone();
                state.levilauncher_selected_version = SharedString::from(selected_version);
                state.levilauncher_install_error = None;
            });
        },
    )
    .with_height(px(32.))
    .rounded(px(crate::ui::theme::tokens::radius::SM))
    .into_any_element();

    let image_cache = state.mod_image_cache.as_ref().and_then(|cache| cache.upgrade());
    let header = div().w_full().flex_none().px(px(20.)).py(px(14.))
        .border_b_1().border_color(Hsla { a: 0.12, ..colors.border })
        .flex().items_center().gap(px(12.))
        .child(render_avatar(colors, &mod_entry.avatar_url, image_cache.as_ref()))
        .child(div().flex_1().min_w(px(0.)).flex().flex_col().gap(px(3.))
            .child(div().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_primary).overflow_hidden().text_ellipsis().child(mod_name))
            .child(div().text_size(px(11.)).text_color(colors.text_muted)
                .overflow_hidden().text_ellipsis().child(mod_id.clone())))
        .child(IconButton::new("mod-modal-header-close", lucide_gpui::icon!(x))
            .icon_color(colors.text_muted).w(px(28.)).h(px(28.))
            .on_click(|_, _, cx| super::mod_install::dismiss_modal(cx)));

    let mut overview = div().w_full().min_w(px(0.))
        .flex().flex_col().gap(px(8.))
        .child(section_title(colors, t!("LeviLaminaMods.overview")))
        .child(div().text_size(px(13.)).line_height(px(19.)).text_color(colors.text_primary)
            .child(if mod_desc.trim().is_empty() {
                t!("LeviLaminaMods.no_description").to_string()
            } else { mod_desc }))
        .child(div().w_full().flex().flex_wrap().gap(px(16.))
            .child(metric_item(colors, t!("LeviLaminaMods.column_stars"), mod_stars.to_string()))
            .child(metric_item(colors, t!("LeviLaminaMods.column_downloads"), mod_entry.downloads.to_string()))
            .child(metric_item(colors, t!("LeviLaminaMods.column_updated"), mod_updated)))
        .when(!mod_entry.author.is_empty(), |element| element.child(
            info_row(colors, t!("CurseForge.author"), mod_entry.author.clone())
        ))
        .when(!mod_entry.license.is_empty(), |element| element.child(
            info_row(colors, t!("AboutSection.dependencies.license"), mod_entry.license.clone())
        ))
        .when(!mod_entry.game_versions.is_empty(), |element| element.child(
            info_row(colors, SharedString::from("Minecraft"), mod_entry.game_versions.join(" · "))
        ))
        .when(!mod_entry.tags.is_empty(), |element| element.child(
            div().flex().flex_wrap().gap(px(5.)).children(mod_entry.tags.iter().map(|tag| {
                div().px(px(6.)).py(px(2.)).text_size(px(11.)).text_color(colors.text_muted)
                    .bg(Hsla { a: 0.04, ..colors.text_primary })
                    .rounded(px(crate::ui::theme::tokens::radius::XS)).child(tag.clone())
            }))
        ));
    if detail_state == ModDetailState::Ready {
        let release_count = mod_entry.client_versions.len();
        overview = overview.child(info_row(colors, t!("LeviLaminaMods.client_releases"), release_count.to_string()));
        if !targets_started && release_count != 0 {
            let mut releases = mod_entry.client_versions.iter().take(8).map(|version| {
                match mod_entry.release_formats.get(version) {
                    Some(format) => format!("{version} · Lip {format}"),
                    None => version.clone(),
                }
            }).collect::<Vec<_>>();
            if release_count > 8 {
                releases.push(format!("+{}", release_count - 8));
            }
            overview = overview.child(div().flex().flex_wrap().gap(px(6.))
                .children(releases.into_iter().map(|release| {
                    div().px(px(6.)).py(px(3.)).text_size(px(11.))
                        .text_color(colors.text_secondary)
                        .bg(Hsla { a: 0.04, ..colors.text_primary })
                        .rounded(px(crate::ui::theme::tokens::radius::XS))
                        .child(release)
                })));
        }
    }
    if detail_state == ModDetailState::Ready && !mod_entry.readmes.is_empty()
        && state.levilauncher_readme_file.is_none() {
        overview = overview.child(modal_separator(colors))
            .child(render_readme(colors, state, mod_entry, request_id));
    }
    let installed_label = match (selected_target, registration) {
        (Some(_), Some(record)) => format!("v{} · {}", record.version,
            if record.enabled { t!("LeviLaminaMods.enabled") } else { t!("LeviLaminaMods.disabled") }),
        (Some(target), None) if target.registrations.is_some() => t!("LeviLaminaMods.not_registered").to_string(),
        _ => t!("LeviLaminaMods.status_unknown").to_string(),
    };
    let mut configuration = div().w_full().min_w(px(0.))
        .flex().flex_col().gap(px(10.))
        .child(section_title(colors, t!("LeviLaminaMods.install_configuration")));
    if detail_state == ModDetailState::Ready && !targets_started {
        configuration = configuration.child(div().text_size(px(12.)).text_color(colors.text_muted)
            .child(t!("LeviLaminaMods.prepare_hint")));
    } else if detail_state == ModDetailState::Loading {
        configuration = configuration.child(div().text_size(px(12.)).text_color(colors.text_muted)
            .child(t!("common.loading")));
    } else if detail_state == ModDetailState::Error {
        configuration = configuration.child(crate::ui::components::button::secondary_button(
            colors, "mod-retry-detail", t!("common.retry"),
        ).on_click(move |_, _, cx| {
            let entry = cx.read_global(|state: &DownloadPageState, _| {
                (state.levilauncher_install_targets_request_id == request_id
                    && state.levilauncher_detail_state == ModDetailState::Error)
                    .then(|| state.levilauncher_selected_mod.clone()).flatten()
            });
            if let Some(entry) = entry {
                super::mod_install::open_modal(entry, targets_started, cx);
            }
        }));
    } else if detail_state == ModDetailState::Ready && targets_started {
        if targets_loading {
            configuration = configuration.child(status_notice(colors, t!("LeviLaminaMods.checking_instances"), false));
        } else if targets.is_empty() {
            if install_error.is_none() {
                configuration = configuration.child(status_notice(colors, t!("LeviLaminaMods.no_compatible_instances"), false));
            }
            configuration = configuration.child(
                crate::ui::components::button::secondary_button(colors, "mod-retry-targets", t!("common.retry"))
                    .on_click(move |_, _, cx| {
                        if cx.global::<DownloadPageState>().levilauncher_install_targets_request_id == request_id {
                            super::mod_install::prepare_targets(cx);
                        }
                    }),
            );
        } else {
            configuration = configuration
                .child(div().w_full().flex().flex_wrap().items_start().gap(px(12.))
                    .child(div().flex().flex_col().gap(px(5.))
                        .child(div().text_size(px(12.)).text_color(colors.text_muted).child(t!("LeviLaminaMods.install_to_game")))
                        .child(target_select))
                    .child(div().flex().flex_col().gap(px(5.))
                        .child(div().text_size(px(12.)).text_color(colors.text_muted).child(t!("LeviLaminaMods.select_version")))
                        .child(version_select)));
            if let Some(target) = selected_target {
                configuration = configuration
                    .child(div().w_full().flex().flex_wrap().gap(px(16.))
                        .child(metric_item(colors, SharedString::from("Minecraft"), target.game_version.to_string()))
                        .child(metric_item(colors, SharedString::from("LeviLamina"), target.loader_version.to_string())))
                    .child(div().w_full().flex().flex_col().gap(px(3.))
                        .child(div().text_size(px(11.)).text_color(colors.text_muted)
                            .child(t!("LeviLaminaMods.install_path")))
                        .child(div().w_full().min_w(px(0.)).text_size(px(12.))
                            .text_color(colors.text_primary).child(target.path.clone())));
            }
            if let Some(variant) = variant {
                let format = mod_entry.release_formats.get(&current_ver).copied();
                let mut summary = div().w_full().flex().flex_col().gap(px(8.))
                    .child(section_title(colors, t!("LeviLaminaMods.version_dependencies")))
                    .child(div().w_full().flex().flex_wrap().gap(px(16.))
                        .child(metric_item(colors, t!("LeviLaminaMods.installed_version"), installed_label))
                        .child(metric_item(colors, t!("LeviLaminaMods.target_release"), current_ver.clone())))
                    .child(info_row(colors, t!("LeviLaminaMods.variant"),
                        if variant.label.is_empty() { t!("LeviLaminaMods.default_variant").to_string() } else { format!("#{}", variant.label) }));
                if let Some(format) = format {
                    summary = summary.child(info_row(colors, SharedString::from("Lip"), format!("Format {format} · win-x64")));
                }
                if !registration_known {
                    summary = summary.child(status_notice(colors, t!("LeviLaminaMods.registration_unknown_hint"), false));
                }
                configuration = configuration.child(modal_separator(colors)).child(summary)
                    .child(modal_separator(colors))
                    .child(section_title(colors, t!("LeviLaminaMods.direct_dependencies", count = variant.dependencies.len())))
                    .child(render_dependencies_list(colors, &variant.dependencies, i18n))
                    .child(div().text_size(px(11.)).text_color(colors.text_muted)
                        .child(t!("LeviLaminaMods.direct_dependencies_hint")));
            }
            if unsupported_format {
                configuration = configuration.child(status_notice(colors, t!("LeviLaminaMods.unsupported_manifest"), true));
            }
        }
    }
    configuration = configuration.children(install_error.map(|error| status_notice(colors, error, true)));

    let separator = modal_separator(colors);
    let sections = div().w_full().flex().flex_col().gap(px(14.));
    let sections = if targets_started {
        sections.child(configuration).child(separator).child(overview)
    } else if detail_state == ModDetailState::Ready {
        sections.child(overview)
    } else {
        sections.child(overview).child(separator).child(configuration)
    };
    let readme_open = state.levilauncher_readme_file.is_some();
    let body = if readme_open {
        // One native scroll owner. The document replaces the overview while
        // open; do not nest a virtual list in an unconstrained scroll div.
        div().flex_1().min_h(px(0.)).px(px(20.)).py(px(14.))
            .child(render_readme(colors, state, mod_entry, request_id))
    } else {
        div().flex_1().min_h(px(0.)).overflow_y_scrollbar().px(px(20.)).py(px(14.))
            .child(sections)
    };

    let install_mod_id = variant.map(|variant| format!("{mod_id}#{}", variant.label)).unwrap_or_default();
    let install_mod_version = current_ver.clone();
    let expected_path = selected_target.map(|target| target.path.clone());
    let can_install = detail_state == ModDetailState::Ready && targets_started
        && !install_busy && !targets_loading && !unsupported_format
        && variant.is_some() && selected_target.is_some() && !current_ver.is_empty();
    let ready_to_prepare = detail_state == ModDetailState::Ready && !targets_started;
    let footer_hint = if ready_to_prepare {
        t!("LeviLaminaMods.prepare_hint")
    } else if detail_state == ModDetailState::Loading {
        t!("common.loading")
    } else if detail_state == ModDetailState::Error {
        t!("LeviLaminaMods.load_failed")
    } else if targets_loading {
        t!("LeviLaminaMods.checking_instances")
    } else if targets.is_empty() {
        t!("LeviLaminaMods.no_compatible_instances")
    } else if selected_target.is_none() {
        t!("LeviLaminaMods.select_game_version")
    } else if !can_install {
        t!("LeviLaminaMods.no_compatible_version")
    } else {
        t!("LeviLaminaMods.install_task_hint")
    };
    let mut footer_actions = div().flex_none().flex().items_center().gap(px(8.))
        .child(crate::ui::components::button::secondary_button(colors, "mod-modal-close", t!("common.close"))
            .on_click(|_, _, cx| super::mod_install::dismiss_modal(cx)));
    if ready_to_prepare {
        footer_actions = footer_actions.child(
            crate::ui::components::button::primary_button(colors, "mod-prepare-install", t!("LeviLaminaMods.prepare_install"))
                .on_click(move |_, _, cx| {
                    if cx.global::<DownloadPageState>().levilauncher_install_targets_request_id == request_id {
                        super::mod_install::prepare_targets(cx);
                    }
                }),
        );
    } else if targets_started && detail_state == ModDetailState::Ready {
        if can_install {
            footer_actions = footer_actions.child(
                crate::ui::components::button::primary_button(colors, "mod-modal-install", install_label)
                    .on_click(move |_, _, cx| {
                        start_mod_install(cx, request_id, install_mod_id.clone(), install_mod_version.clone(), expected_path.as_ref());
                    }),
            );
        } else {
            // No interactive element or callback while the action is unavailable.
            footer_actions = footer_actions.child(div().px(px(16.)).py(px(10.))
                .rounded(px(crate::ui::theme::tokens::radius::SM))
                .bg(Hsla { a: 0.08, ..colors.text_primary })
                .text_size(px(13.)).font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_muted)
                .child(if install_busy { t!("LeviLaminaMods.installing") } else { install_label }));
        }
    }
    let footer = div().flex_none().px(px(16.)).py(px(10.))
        .border_t_1().border_color(Hsla { a: 0.12, ..colors.border })
        .flex().flex_wrap().items_center().gap(px(8.))
        .child(div().flex_1().min_w(px(120.)).text_size(px(11.)).text_color(colors.text_muted)
            .child(footer_hint))
        .child(footer_actions);

    div().w(px(720.)).max_w(relative(0.94)).max_h(relative(0.92))
        .when(readme_open, |element| element.h(relative(0.86)))
        .bg(colors.surface).rounded(px(crate::ui::theme::tokens::radius::SM))
        .border_1().border_color(colors.border).flex().flex_col().overflow_hidden()
        .child(header).child(body).child(footer)
}

fn render_readme(colors: &ThemeColors, state: &DownloadPageState, entry: &LeviLaminaModEntry, request_id: u64) -> Div {
    let selected = state.levilauncher_readme_file.as_ref();
    let busy = matches!(&state.levilauncher_readme, ModReadmeState::Loading);
    let mut panel = div().w_full().min_w(px(0.)).flex().flex_col().gap(px(8.))
        .child(section_title(colors, SharedString::from("README")))
        .child(div().flex().flex_wrap().items_center().gap(px(6.))
            .children(entry.readmes.iter().enumerate().map(|(index, descriptor)| {
                let file = SharedString::from(descriptor.file.clone());
                let active = selected == Some(&file);
                let label = if descriptor.lang.is_empty() { file.clone() } else {
                    SharedString::from(format!("{} · {}", descriptor.file, descriptor.lang))
                };
                let button = div().id(ElementId::NamedInteger("mod-readme-file".into(), index as u64))
                    .flex().items_center().gap(px(5.)).px(px(8.)).py(px(6.))
                    .rounded(px(crate::ui::theme::tokens::radius::SM))
                    .bg(Hsla { a: if active { 0.14 } else { 0.05 }, ..colors.accent })
                    .text_size(px(12.)).text_color(if active { colors.accent } else { colors.text_primary })
                    .child(svg().path(lucide_gpui::icon!(file_text)).size(px(14.)).flex_none())
                    .child(label);
                if busy { button.into_any_element() } else {
                    button.cursor_pointer().on_click(move |_, _, cx| {
                        super::mod_install::load_readme(cx, request_id, file.clone());
                    }).into_any_element()
                }
            })));
    if let Some(file) = selected {
        panel = panel.child(div().w_full().flex().items_center().gap(px(8.))
            .child(div().flex_1().min_w(px(0.)).text_size(px(11.)).text_color(colors.text_muted)
                .overflow_hidden().text_ellipsis().child(file.clone()))
            .child(crate::ui::components::button::ghost_button(colors, "mod-readme-close", t!("common.close"))
                .on_click(move |_, _, cx| super::mod_install::close_readme(cx, request_id))));
    }
    match &state.levilauncher_readme {
        ModReadmeState::Idle => panel,
        ModReadmeState::Loading => panel.child(status_notice(colors, t!("common.loading"), false)),
        ModReadmeState::Error(error) => {
            let file = selected.cloned();
            panel.child(status_notice(colors, error.clone(), true))
                .child(crate::ui::components::button::secondary_button(colors, "mod-readme-retry", t!("common.retry"))
                    .on_click(move |_, _, cx| {
                        if let Some(file) = file.clone() {
                            super::mod_install::load_readme(cx, request_id, file);
                        }
                    }))
        }
        ModReadmeState::Ready { document, items, list_state } => panel.size_full().min_h(px(0.)).child(
            div().flex_1().w_full().min_h(px(0.)).overflow_hidden()
                .child(crate::ui::components::markdown::render_list(
                    document.clone(), items.clone(), list_state.clone(), *colors, colors.bg.l < 0.5,
                ))
        ),
    }
}

fn modal_separator(colors: &ThemeColors) -> Div {
    div().w_full().h(px(1.)).flex_none().bg(Hsla { a: 0.12, ..colors.border })
}

fn status_notice(colors: &ThemeColors, message: SharedString, error: bool) -> Div {
    let color = if error { colors.danger } else { colors.text_secondary };
    div().w_full().flex().items_start().gap(px(8.)).px(px(10.)).py(px(8.))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .bg(Hsla { a: 0.06, ..color })
        .child(svg().path(lucide_gpui::icon!(info)).size(px(14.)).flex_none().text_color(color))
        .child(div().flex_1().min_w(px(0.)).text_size(px(12.)).text_color(color).child(message))
}

fn section_title(colors: &ThemeColors, label: SharedString) -> Div {
    div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_primary).child(label)
}

fn metric_item(colors: &ThemeColors, label: SharedString, value: String) -> Div {
    div().min_w(px(76.)).flex().flex_col().gap(px(3.))
        .child(div().text_size(px(11.)).text_color(colors.text_muted).child(label))
        .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD)
            .text_color(colors.text_primary).child(value))
}

fn info_row(colors: &ThemeColors, label: SharedString, value: impl Into<SharedString>) -> Div {
    div().w_full().flex().items_start().gap(px(10.))
        .child(div().flex_none().text_size(px(11.)).text_color(colors.text_muted).child(label))
        .child(div().flex_1().min_w(px(0.)).text_size(px(12.)).text_color(colors.text_primary).child(value.into()))
}

fn start_mod_install(cx: &mut App, request_id: u64, package_id: String, version: String, expected_path: Option<&SharedString>) {
    let valid = cx.read_global(|state: &DownloadPageState, _| {
        state.levilauncher_modal_open && state.levilauncher_detail_state == ModDetailState::Ready
            && state.levilauncher_install_targets_request_id == request_id
            && !state.levilauncher_install_busy
            && !state.levilauncher_install_targets_loading
            && state.levilauncher_install_target_path.as_ref() == expected_path
            && state.levilauncher_selected_version.as_ref() == version.as_str()
            && state.levilauncher_selected_mod.as_ref().is_some_and(|entry| {
                state.levilauncher_install_targets.iter().find(|target| Some(&target.path) == expected_path)
                    .and_then(|target| crate::core::levilamina::client_variant_for_loader(entry, &version, target.loader_version.as_ref()))
                    .is_some_and(|variant| package_id == format!("{}#{}", entry.package_id, variant.label))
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

fn render_dependencies_list(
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

    let mut list = div().w_full().flex().flex_col()
        .border_t_1().border_color(Hsla { a: 0.12, ..colors.border });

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
                .border_b_1().border_color(Hsla { a: 0.10, ..colors.border })
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(colors.text_primary)
                        .flex_1().min_w(px(0.))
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
    use super::*;

    #[test]
    fn catalog_search_matches_ascii_case_without_allocating_the_haystack() {
        assert!(contains_ignore_ascii_case("LeviLamina", "levilamina"));
        assert!(contains_ignore_ascii_case("github.com/Test/Mod", "test/mod"));
        assert!(!contains_ignore_ascii_case("mod", "longer"));
        assert!(contains_ignore_ascii_case("mod", ""));
    }

    #[test]
    fn catalog_metric_sort_uses_exact_values_and_stable_ties() {
        let a = LeviLaminaModEntry {
            name: "A".into(), package_id: "github.com/Test/A".into(),
            stargazer_count: 17, downloads: 1000, updated_at: "2026-11-01".into(),
            ..Default::default()
        };
        let b = LeviLaminaModEntry {
            name: "B".into(), package_id: "github.com/Test/B".into(),
            stargazer_count: 20, downloads: 999, updated_at: "2026-11-02".into(),
            ..Default::default()
        };
        assert!(compare_entries(&a, &b, ModSort::Downloads, true).is_lt());
        assert!(compare_entries(&a, &b, ModSort::Stars, true).is_gt());
        assert!(compare_entries(&a, &b, ModSort::Updated, true).is_gt());
        assert!(compare_entries(&a, &b, ModSort::Name, false).is_lt());
        assert!(compare_entries(&a, &b, ModSort::Downloads, false).is_gt());
    }
}
