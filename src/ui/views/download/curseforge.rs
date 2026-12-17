use super::catalog;
use crate::ui::components::button::selectable;
use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::icon::themed_icon;
use crate::ui::components::input::Paste;
use crate::ui::components::modal;
use crate::ui::components::scroll::Scrollbar;
use crate::ui::hooks::local_versions::{LocalVersionsSnapshot, snapshot};
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::download::state::{DownloadPageState, DownloadTab, ResourceViewMode};
use gpui::AnimationExt;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::common::{
    format, format_count, format_date_ymd, sanitize_single_line, status_card,
    truncate_with_ellipsis,
};

mod compatibility;
pub(crate) use compatibility::VersionDisclosure;
mod detail;
mod install_dialog;
mod modals;
mod preview;
mod results_state;
mod share_actions;

/// Drop source-specific metadata and in-flight result generations after an API
/// endpoint change. The next visit to the resource tab reloads from the new host.
pub(crate) fn on_api_source_changed(cx: &mut App) {
    cx.update_global(|state: &mut DownloadPageState, cx| {
        state.curseforge_metadata_request_id = state.curseforge_metadata_request_id.wrapping_add(1);
        state.curseforge_loaded = false;
        state.curseforge_loading = false;
        state.curseforge_error = None;
        state.curseforge_categories.clear();
        state.curseforge_categories_revision = state.curseforge_categories_revision.wrapping_add(1);
        state.curseforge_versions.clear();
        state.curseforge_selected_root_id = None;
        state.curseforge_selected_sub_id = None;
        state.curseforge_selected_game_version = SharedString::from("");
        state.curseforge_page_index = 0;
        state.curseforge_total_count = None;
        // A different endpoint is not a refresh of the same data source.
        state.curseforge_mods.clear();
        state.curseforge_results_list_seq = state.curseforge_results_list_seq.wrapping_add(1);
        state.curseforge_view_epoch = state.curseforge_view_epoch.wrapping_add(1);
        results_state::invalidate_results_now(state, cx);
    });
}

pub(crate) use modals::handle_close_overlay;
pub(crate) use preview::PreviewProject;
pub(crate) use results_state::{
    apply_query_change, ensure_results_loaded, invalidate_results_now,
    load_page_results, schedule_invalidation,
};
pub(crate) use share_actions::{handle_clipboard_share_paste, render_share_import, ShareImport};
pub(super) use share_actions::production_share_import;


const RESULT_CARD_STAGGER_MS: u64 = 18;
const RESULT_CARD_ANIMATION_MS: u64 = 120;
pub(super) const LIST_PAGE_SIZE: u32 = 6;
const MAX_PAGE_SIZE: usize = 50;
const RESULT_LOGO_CACHE_ITEMS: usize = MAX_PAGE_SIZE;
const DETAIL_IMAGE_CACHE_ITEMS: usize = 24;
const DETAIL_IMAGE_BYTES_PER_ITEM: usize = 512 * 1024;

pub(crate) struct GlobalDetailImageCache(pub Entity<BoundedImageCache>);
impl gpui::Global for GlobalDetailImageCache {}

fn detail_image_cache_config() -> BoundedImageCacheConfig {
    BoundedImageCacheConfig {
        max_items: DETAIL_IMAGE_CACHE_ITEMS,
        max_bytes: DETAIL_IMAGE_CACHE_ITEMS.saturating_mul(DETAIL_IMAGE_BYTES_PER_ITEM),
    }
}

fn clamped_results_scroll_offset_y(state: &DownloadPageState) -> Pixels {
    let scroll_handle = &state.curseforge_results_scroll;
    let max_offset_y = scroll_handle.max_offset().height;
    scroll_handle.offset().y.clamp(-max_offset_y, px(0.))
}

fn clamp_results_scroll(state: &DownloadPageState) {
    let current_offset = state.curseforge_results_scroll.offset();
    let clamped_offset_y = clamped_results_scroll_offset_y(state);

    if current_offset.y == clamped_offset_y && current_offset.x == px(0.) {
        return;
    }

    state
        .curseforge_results_scroll
        .set_offset(point(px(0.), clamped_offset_y));
}

struct ResultCardProps {
    mod_id: i32,
    title: SharedString,
    summary: SharedString,
    authors: SharedString,
    primary_tag_label: Option<SharedString>,
    logo_url: Option<SharedString>,
    download_count_label: SharedString,
    date_modified_label: SharedString,
}

#[derive(PartialEq, Eq)]
struct ResourceSnapshot {
    view: u64,
    categories: u64,
    root: Option<i32>,
    sub: Option<i32>,
    mode: ResourceViewMode,
    detail: Option<DetailSnapshot>,
    loaded: bool,
    loading: bool,
    error: Option<SharedString>,
    list: u64,
    count: usize,
    page: usize,
    page_size: u32,
    search: SharedString,
}

#[derive(PartialEq, Eq)]
struct DetailSnapshot {
    request: u64,
    loading: bool,
    document: u64,
    error: Option<SharedString>,
    files_request: u64,
    files_stage: u8,
    files_count: usize,
    files_error: Option<SharedString>,
}

impl ResourceSnapshot {
    fn read(s: &DownloadPageState) -> Self {
        Self {
            view: s.curseforge_view_epoch,
            categories: s.curseforge_categories_revision,
            root: s.curseforge_selected_root_id,
            sub: s.curseforge_selected_sub_id,
            mode: s.catalog_view_modes[DownloadTab::ResourcePack.index()],
            detail: s.curseforge_mod_page_open.then(|| DetailSnapshot {
                request: s.curseforge_mod_page_request_id,
                loading: s.curseforge_mod_page_loading,
                document: s.curseforge_mod_page_document_revision,
                error: s.curseforge_mod_page_error.clone(),
                files_request: s.curseforge_install_files_request_id,
                files_stage: s.curseforge_install_stage as u8,
                files_count: s.curseforge_install_files.len(),
                files_error: s.curseforge_install_error.clone(),
            }),
            loaded: s.curseforge_loaded,
            loading: s.curseforge_results_loading
                || s.curseforge_pending_page_index.is_some()
                || s.curseforge_page_commit_task.is_some(),
            error: s
                .curseforge_results_error
                .clone()
                .or_else(|| s.curseforge_error.clone()),
            list: s.curseforge_results_list_seq,
            count: s.curseforge_mods.len(),
            page: s.curseforge_pending_page_index.unwrap_or(s.curseforge_page_index),
            page_size: s.curseforge_page_size,
            search: s.search_query.clone(),
        }
    }
}

pub(crate) struct ResourcePanelView {
    _subscriptions: Vec<Subscription>,
    focus_handle: FocusHandle,
    detail: detail::DetailNavigation,
    last: Option<ResourceSnapshot>,
    active: bool,
    cached_page_card_props: Rc<[ResultCardProps]>,
    result_logo_cache: Entity<BoundedImageCache>,
    signature: Option<(u64, u64, u64, usize)>,
    pending_resize: Option<(u32, Task<()>)>,
    resize_request: Option<(u32, u64)>,
    measured_mode: Option<ResourceViewMode>,
}

impl ResourcePanelView {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let cache = BoundedImageCache::new(detail_image_cache_config(), cx);
        cx.set_global(GlobalDetailImageCache(cache));
        let subscriptions = vec![
            cx.observe_global::<DownloadPageState>(|this, cx| {
                if !this.active {
                    return;
                }
                let state = cx.global::<DownloadPageState>();
                let next = ResourceSnapshot::read(state);
                let current_epoch = state.curseforge_results_epoch;
                let page_size = state.curseforge_page_size;
                let detail_open = state.curseforge_mod_page_open;
                if this.last.as_ref() != Some(&next) {
                    clamp_results_scroll(state);
                    this.last = Some(next);
                    cx.notify();
                }
                if let Some((size, epoch)) = this.resize_request {
                    if current_epoch != epoch || page_size == size {
                        this.resize_request = None;
                    } else if detail_open {
                        this.resize_request = None;
                        cx.defer(move |cx| results_state::cancel_resize(epoch, cx));
                    }
                }
            }),
            cx.observe_global::<crate::ui::state::theme::ThemeState>(|this, cx| {
                if this.active {
                    cx.notify();
                }
            }),
            cx.observe_global::<I18n>(|this, cx| {
                this.signature = None;
                if this.active {
                    cx.notify();
                }
            }),
        ];
        Self {
            _subscriptions: subscriptions,
            focus_handle: cx.focus_handle(),
            detail: detail::DetailNavigation::default(),
            active: false,
            last: None,
            cached_page_card_props: Rc::from([]),
            signature: None,
            pending_resize: None,
            resize_request: None,
            measured_mode: None,
            result_logo_cache: BoundedImageCache::new(
                BoundedImageCacheConfig {
                    max_items: RESULT_LOGO_CACHE_ITEMS,
                    max_bytes: RESULT_LOGO_CACHE_ITEMS * 384 * 1024,
                },
                cx,
            ),
        }
    }

    pub(crate) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        self.pending_resize = None;
        self.measured_mode = None;
        if let Some((_, epoch)) = self.resize_request.take() {
            cx.defer(move |cx| results_state::cancel_resize(epoch, cx));
        }
        if active {
            self.last = Some(ResourceSnapshot::read(cx.global::<DownloadPageState>()));
            cx.notify();
        }
    }
}

fn result_capacity(mode: ResourceViewMode, width: Pixels, height: Pixels) -> u32 {
    if mode == ResourceViewMode::List {
        return LIST_PAGE_SIZE;
    }
    let columns = catalog::grid_columns(width);
    // Keep whole rows even at the remote search limit.
    catalog::grid_capacity(width, height).min(MAX_PAGE_SIZE / columns * columns) as u32
}

fn observe_capacity(owner: WeakEntity<ResourcePanelView>) -> BoundsObserver {
    bounds_observer(move |bounds, window, cx| {
        if bounds.size.height <= px(0.) || bounds.size.width <= px(0.) {
            return;
        }
        let Some(owner) = owner.upgrade() else { return };
        let state = cx.global::<DownloadPageState>();
        let mode = state.catalog_view_modes[DownloadTab::ResourcePack.index()];
        let capacity = result_capacity(mode, window.viewport_size().width, bounds.size.height);
        let panel = owner.read(cx);
        // Keep a failed capacity tied to this measurement: no retry loop on
        // each frame, but changing mode or crossing a row boundary can retry.
        let request = panel.resize_request.filter(|&(_, epoch)| epoch == state.curseforge_results_epoch);
        let desired = (capacity != state.curseforge_page_size
            && (request.is_some() || results_state::can_resize(state))).then_some(capacity);
        let scheduled = request.map(|(size, _)| size)
            .or_else(|| panel.pending_resize.as_ref().map(|(size, _)| *size));
        if !panel.active || (panel.measured_mode == Some(mode) && scheduled == desired) {
            return;
        }
        // A deliberate view switch needn't wait for the window resize debounce.
        cx.defer(move |cx| {
            owner.update(cx, |panel, cx| {
                if !panel.active { return; }
                let mode_changed = panel.measured_mode.replace(mode) != Some(mode);
                panel.pending_resize = None;
                if let Some((_, epoch)) = panel.resize_request.take() {
                    results_state::cancel_resize(epoch, cx);
                }
                let Some(size) = desired else { return };
                if mode_changed {
                    panel.resize_request = results_state::resize_page(size, cx).map(|epoch| (size, epoch));
                    return;
                }
                let task = cx.spawn(async move |view, cx| {
                    Timer::after(Duration::from_millis(120)).await;
                    let _ = view.update(cx, |panel, cx| {
                        panel.pending_resize = None;
                        if panel.active {
                            panel.resize_request = results_state::resize_page(size, cx).map(|epoch| (size, epoch));
                        }
                    });
                });
                panel.pending_resize = Some((size, task));
            });
        });
    }).absolute().inset_0()
}

impl Render for ResourcePanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx
            .global::<crate::ui::state::theme::ThemeState>()
            .colors(window.animation_time());
        let state = cx.global::<DownloadPageState>();
        let i18n = cx.global::<I18n>();
        let detail_requested = state.curseforge_mod_page_open;
        let entrance = crate::ui::animation::section_entrance(
            window, "cf-project-list-detail-slide", usize::from(detail_requested),
            crate::ui::animation::SectionMotion {
                travel: 11., from_opacity: 1., duration: Duration::from_millis(205),
            },
        );
        let content = if detail_requested {
            self.detail.sync(state.curseforge_mod_page_request_id);
            // The detail owns the route surface. Do not build or cover the old
            // list beneath it; its query, cursor and scroll handle are retained.
            entrance(div().size_full().min_w(px(0.)).min_h(px(0.)).relative()
                .when_some(cx.try_global::<GlobalDetailImageCache>(), |body, cache| {
                    let selected = cx.global::<crate::ui::views::manage::state::ManagePageState>()
                        .selected_folder.clone();
                    body.child(self.detail.render(
                        &colors, i18n, state, &cache.0, selected,
                        &snapshot(cx), window, cx.entity().downgrade(),
                    ))
                }).into_any_element())
        } else {
            let page = current_page(state);
            let width = window.viewport_size().width;
            // Keep the last good page in memory, not behind a transparent input
            // shield. Only the destination belongs in the interactive scene.
            let (results, footer) = if state.curseforge_pending_page_index.is_some() {
                let mode = state.catalog_view_modes[DownloadTab::ResourcePack.index()];
                (
                    catalog::loading_catalog("cf-page-loading", &colors, mode, width, page.showing),
                    page.footer_pending(&colors, request_page, cx, width),
                )
            } else {
                (
                    render_results_list(self, &colors, window, cx),
                    page.footer(&colors, request_page, cx, width),
                )
            };
            let state = cx.global::<DownloadPageState>();
            let results = catalog::enter_content(state, window,
                catalog::present_page_turn(results, state, window, page.index),
            );
            v_stack().size_full().min_w(px(0.)).min_h(px(0.))
                .pt(px(5.))
                .child(entrance(div().w_full().flex_1().min_h(px(0.)).relative()
                    .child(results)
                    .child(observe_capacity(cx.entity().downgrade()))
                    .into_any_element()))
                .child(footer)
                .into_any_element()
        };
        let focus = self.focus_handle.clone();
        div().size_full().min_w(px(0.)).min_h(px(0.)).child(content)
            .key_context("Download")
            .track_focus(&self.focus_handle)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if !focus.contains_focused(window, cx) {
                    focus.focus(window, cx);
                }
            })
            .on_action(|_: &Paste, _, cx| handle_clipboard_share_paste(cx))
    }
}

fn normalize_tag_key(value: &str) -> String {
    let mut normalized = value
        .trim()
        .to_lowercase()
        .replace('+', " plus ")
        .replace('&', " and ")
        .replace(['’', '\''], "")
        .replace([',', '(', ')'], " ");
    normalized = normalized
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    normalized = normalized
        .split('_')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    if normalized
        .chars()
        .next()
        .is_some_and(|character| character.is_ascii_digit())
    {
        format!("tag_{normalized}")
    } else {
        normalized
    }
}

fn truncate_list_text(
    value: &SharedString,
    available_width_px: f32,
    min_chars: usize,
    max_chars: usize,
    pixels_per_char: f32,
) -> SharedString {
    let computed = (available_width_px / pixels_per_char).floor() as usize;
    let limit = computed.clamp(min_chars, max_chars);
    truncate_with_ellipsis(value.as_ref(), limit)
}

fn build_result_card_props(state: &DownloadPageState, i18n: &I18n) -> Vec<ResultCardProps> {
    let category_by_id = state
        .curseforge_categories
        .iter()
        .map(|category| (category.id, category))
        .collect::<HashMap<_, _>>();

    state
        .curseforge_mods
        .iter()
        .map(|mod_entry| {
            let title = SharedString::from(sanitize_single_line(mod_entry.name.as_ref()));

            let summary = match mod_entry.summary.as_ref() {
                Some(summary) if !summary.trim().is_empty() => {
                    SharedString::from(sanitize_single_line(summary.as_ref()))
                }
                _ => t!("CurseForgeMod.no_description"),
            };

            let authors = if mod_entry.author_names.is_empty() {
                t!("CurseForge.unknown_author")
            } else {
                let joined = mod_entry
                    .author_names
                    .iter()
                    .take(3)
                    .map(|author_name| author_name.as_ref())
                    .collect::<Vec<_>>()
                    .join(", ");
                SharedString::from(sanitize_single_line(&joined))
            };

            let primary_tag_category = mod_entry
                .category_ids
                .iter()
                .find_map(|category_id| {
                    category_by_id
                        .get(category_id)
                        .copied()
                        .filter(|category| category.icon_url.is_some())
                })
                .or_else(|| {
                    mod_entry
                        .category_ids
                        .iter()
                        .find_map(|category_id| category_by_id.get(category_id).copied())
                });
            let primary_tag_label = primary_tag_category.map(|category| {
                localize_tag(i18n, category.name.as_ref(), Some(category.slug.as_ref()))
            });

            ResultCardProps {
                mod_id: mod_entry.id,
                title,
                summary,
                authors,
                primary_tag_label,
                logo_url: mod_entry.logo_url.clone(),
                download_count_label: format_count(mod_entry.download_count),
                date_modified_label: format_date_ymd(mod_entry.date_modified.as_ref()),
            }
        })
        .collect()
}

fn scroll_delta_y(event: &ScrollWheelEvent, line_height: Pixels) -> Pixels {
    event.delta.pixel_delta(line_height).y
}

fn localize_tag(i18n: &I18n, name: &str, slug: Option<&str>) -> SharedString {
    let key = slug
        .map(normalize_tag_key)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| normalize_tag_key(name));

    let locale_key = match key.as_str() {
        "16x" => Some("x16"),
        "32x" => Some("x32"),
        "64x" => Some("x64"),
        "128x" => Some("x128"),
        "mini_game" => Some("minigame"),
        "vanilla" => Some("vanilla_plus"),
        key if matches!(
            key,
            "addons"
                | "adventure"
                | "armor_tools_and_weapons"
                | "cosmetics"
                | "creation"
                | "ctm"
                | "custom_terrain"
                | "data_packs"
                | "fantasy"
                | "food"
                | "horror"
                | "magic"
                | "maps"
                | "minecraft_addon_maker"
                | "miscellaneous"
                | "mobs"
                | "modjam_2025"
                | "multiplayer"
                | "parkour"
                | "performance"
                | "players"
                | "puzzle"
                | "pvp"
                | "realistic"
                | "redstone"
                | "roleplay"
                | "rollercoaster"
                | "scripts"
                | "shaders"
                | "simplistic"
                | "skin_packs"
                | "skins"
                | "survival"
                | "technology"
                | "texture_packs"
                | "texture_packs_and_tools"
                | "themed"
                | "utility"
                | "vanilla_plus"
        ) =>
        {
            Some(key)
        }
        _ => None,
    };

    locale_key
        .and_then(|key| i18n.lookup(&format!("CurseForge.tags.{key}")))
        .unwrap_or_else(|| SharedString::from(name.to_string()))
}

pub(super) fn render_install_overlay(
    colors: &ThemeColors,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let state = cx.global::<DownloadPageState>();
    if state.tab != DownloadTab::ResourcePack || !state.curseforge_install_open {
        return None;
    }
    let selected = &cx.global::<crate::ui::views::manage::state::ManagePageState>().selected_folder;
    let images = cx.try_global::<GlobalDetailImageCache>().map(|cache| &cache.0);
    Some(install_dialog::render(
        colors, cx.global::<I18n>(), state, selected.as_ref(), &snapshot(cx), images,
        window.viewport_size(),
    ))
}

fn category(root: Option<i32>, sub: Option<i32>, cx: &mut App) {
    cx.update_global(|s: &mut DownloadPageState, cx| {
        if (s.curseforge_selected_root_id, s.curseforge_selected_sub_id) == (root, sub) {
            return;
        }
        s.curseforge_selected_root_id = root;
        s.curseforge_selected_sub_id = sub;
        s.curseforge_page_index = 0;
        invalidate_results_now(s, cx);
    });
    ensure_results_loaded(cx);
}

fn catalog_class_order(slug: &str) -> u8 {
    match normalize_tag_key(slug).as_str() {
        "addons" | "add_ons" => 0,
        "maps" | "worlds" => 1,
        "texture_packs" | "resource_packs" | "texture_packs_and_tools" => 2,
        "skins" | "skin_packs" => 3,
        "scripts" | "script" => 4,
        _ => 5,
    }
}

pub(super) fn category_dropdown(c: &ThemeColors, i18n: &I18n, s: &DownloadPageState) -> Dropdown {
    // Keep additional classes from the live catalogue after the common ones.
    let mut classes: Vec<_> = s.curseforge_categories.iter().filter(|tag| tag.is_class).collect();
    classes.sort_by_key(|tag| (catalog_class_order(&tag.slug), tag.id));
    let mut ids = vec![None];
    let mut options = vec![DropdownOption::from(t!("common.all"))];
    for tag in classes {
        ids.push(Some(tag.id));
        options.push(DropdownOption::from(localize_tag(i18n, &tag.name, Some(&tag.slug))));
    }
    let selected = ids.iter().position(|&id| id == s.curseforge_selected_root_id).unwrap_or(0);
    let label = if selected == 0 {
        t!("CurseForge.categories")
    } else {
        options[selected].label.clone()
    };
    cf_popup(
        "cf-class", c, px(111.), label, options, selected, ids.len() > 1, false,
        move |index, _, cx| {
            if let Some(&root) = ids.get(index) {
                category(root, None, cx);
            }
        },
    )
}

// AppKit-style single-selection pop-up: keep the chosen value on the trigger
// and give every field the same up/down affordance. Menus stay virtualized and
// reuse the normal keyboard controls, checkmarks and theme.
pub(super) fn cf_popup(
    id: &'static str,
    c: &ThemeColors,
    max_width: Pixels,
    label: SharedString,
    options: Vec<DropdownOption>,
    selected: usize,
    enabled: bool,
    sort: bool,
    change: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Dropdown {
    let c = c.system_actions();
    let filtered = selected != 0;
    Dropdown::with_trigger(
        id, &c, max_width, px(super::toolbar::CONTROL_HEIGHT - 4.),
        label, options, selected, enabled,
        move |c, _, _, enabled, motion, label| {
            let ink = if filtered && enabled { c.accent_text } else { c.text_primary };
            h_stack().size_full().items_center().px(px(8.)).gap(px(5.))
                .rounded(px(7.))
                .when(filtered && enabled, |row| row.bg(c.accent_wash))
                .when(sort, |row| row.child(themed_icon(
                    lucide_gpui::icon!(arrow_down_wide_narrow), 13., c.text_secondary)))
                .child(div().flex_1().min_w(px(0.)).truncate().text_size(px(13.))
                    .text_color(if enabled { ink } else { c.text_secondary })
                    .when(filtered, |label| label.font_weight(FontWeight::MEDIUM))
                    .child(label.clone()))
                .child(motion.chevron(themed_icon(
                    lucide_gpui::icon!(chevrons_up_down), 12.,
                    if filtered && enabled { c.accent_text } else { c.text_secondary })))
                .into_any_element()
        },
        change,
    )
    .fit_trigger_label_with_metrics(px(13.), px(if sort { 54. } else { 36. }))
    .rounded(px(8.))
    .flat_trigger()
}

pub(super) fn subcategory_picker(c: &ThemeColors, i18n: &I18n, s: &DownloadPageState) -> Dropdown {
    let root = s.curseforge_selected_root_id;
    let mut ids = vec![(root, None)];
    let mut options = vec![DropdownOption::from(t!("CurseForge.all_subcategories"))];
    for tag in s.curseforge_categories.iter().filter(|tag| {
        !tag.is_class && root.is_none_or(|root| tag.class_id == Some(root) || tag.parent_category_id == Some(root))
    }) {
        let parent = root.or(tag.class_id).or(tag.parent_category_id);
        ids.push((parent, Some(tag.id)));
        options.push(DropdownOption::from(localize_tag(i18n, &tag.name, Some(&tag.slug))));
    }
    let selected = ids.iter().position(|(_, id)| *id == s.curseforge_selected_sub_id).unwrap_or(0);
    let label = if selected == 0 {
        t!("TopNav.subcategory")
    } else {
        options[selected].label.clone()
    };
    cf_popup(
        "cf-subcategory", c, px(128.), label, options, selected, ids.len() > 1, false,
        move |index, _, cx| {
            if let Some(&(root, sub)) = ids.get(index) { category(root, sub, cx); }
        },
    )
}

pub(super) fn share_button(c: &ThemeColors) -> Stateful<Div> {
    use crate::ui::components::{button::icon_action_with_hover, tooltip::Tooltip};
    Tooltip::new(t!("CurseForge.share_import_hint")).attach(
        icon_action_with_hover(c, "share-import", lucide_gpui::icon!(link), Some(c.surface_hover))
            .size(px(super::toolbar::CONTROL_HEIGHT)).rounded_full().border_color(transparent_black())
            .on_click(|_, _, cx| share_actions::open_share_import(cx)),
    )
}

fn render_results_list(
    this: &mut ResourcePanelView,
    colors: &ThemeColors,
    window: &mut Window,
    cx: &mut Context<ResourcePanelView>,
) -> Div {
    let frame_now = window.animation_time();
    let i18n = cx.global::<I18n>().clone();
    let state = cx.global::<DownloadPageState>();
    let results_loading = state.curseforge_results_loading;
    let awaiting_metadata = !state.curseforge_loaded && state.curseforge_error.is_none();
    let results_error = state
        .curseforge_results_error
        .clone()
        .or_else(|| state.curseforge_error.clone());
    let mode = state.catalog_view_modes[DownloadTab::ResourcePack.index()];
    let compact = window.viewport_size().width <= px(760.);
    let results_transition_at = state.curseforge_results_transition_at;
    let failed_page_index = state.curseforge_failed_page_index;
    let signature = (
        state.curseforge_view_epoch,
        state.curseforge_categories_revision,
        state.curseforge_results_list_seq,
        state.curseforge_mods.len(),
    );
    if this.signature != Some(signature) {
        this.cached_page_card_props = build_result_card_props(state, &i18n).into();
        this.signature = Some(signature);
    }
    let has_cached_cards = !this.cached_page_card_props.is_empty();

    let show_loading_overlay = results_loading && has_cached_cards;

    if (results_loading || awaiting_metadata) && !has_cached_cards {
        return catalog::loading_catalog(
            "curseforge-loading", colors, mode, window.viewport_size().width,
            state.curseforge_page_size.max(1) as usize,
        );
    }

    if let Some(err) = results_error.as_ref().filter(|_| !has_cached_cards) {
        return div().size_full().p(px(12.)).child(status_card(
            colors,
            &t!("CurseForge.load_failed", error = err),
            Some(colors.danger),
        ));
    }
    if !has_cached_cards {
        return div().size_full().p(px(12.)).child(status_card(
            colors,
            &t!("CurseForge.no_results"),
            None,
        ));
    }

    let props = Rc::clone(&this.cached_page_card_props);
    let row_count = props.len();
    let row_colors = *colors;
    let result_logo_cache = this.result_logo_cache.clone();
    let default_install_target = default_install_target_for_results(cx);
    let results_scroll = cx
        .global::<DownloadPageState>()
        .curseforge_results_scroll
        .clone();
    let scrollbar = Scrollbar::new("cf-results-scrollbar", &results_scroll, colors).transient();
    let list = if mode == ResourceViewMode::Grid {
        let tiles = (0..row_count).map(|index| render_result_card(
            mode, compact, &row_colors, &props[index], &result_logo_cache,
            default_install_target.clone(), results_transition_at, frame_now, index,
        ));
        div().id("curseforge-results-grid").size_full().min_h(px(0.)).min_w(px(0.))
            .overflow_y_scroll().scrollbar_width(px(0.)).track_scroll(&results_scroll)
            .child(catalog::layout_items(mode, catalog::grid_columns(window.viewport_size().width), tiles))
            .into_any_element()
    } else {
    let handle = UniformListScrollHandle::with_base_handle(results_scroll.clone());
    uniform_list_each(
        "curseforge-results-scroll",
        row_count,
        move |index, _, _| {
            render_result_card(
                mode,
                compact,
                &row_colors,
                &props[index],
                &result_logo_cache,
                default_install_target.clone(),
                results_transition_at,
                frame_now,
                index,
            )
        },
    )
    .with_sizing_behavior(ListSizingBehavior::Auto)
    .with_item_height(px(catalog::DISCOVERY_ROW_HEIGHT))
    .track_scroll(handle)
    .size_full()
    .min_h(px(0.))
    .min_w(px(0.))
    .scrollbar_width(px(0.))
    .on_scroll_wheel(move |event, window, cx| {
        let offset = results_scroll.offset();
        let max_offset = results_scroll.max_offset();
        let delta_y = scroll_delta_y(event, window.line_height());
        if (offset.y <= -max_offset.height && delta_y < Pixels::ZERO)
            || (offset.y >= px(0.) && delta_y > Pixels::ZERO)
        {
            results_scroll.set_offset(point(offset.x, offset.y.clamp(-max_offset.height, px(0.))));
            window.prevent_default();
            cx.stop_propagation();
        }
    }).into_any_element()
    };
    let content = div()
        .size_full()
        .flex()
        .child(div().flex_1().min_w(px(0.)).h_full().child(list))
        .child(scrollbar);

    let mut content = div()
        .size_full()
        .relative()
        .overflow_hidden()
        .child(content);
    if show_loading_overlay {
        // Keep old rows mounted (including their decoded images) but prevent
        // actions until the requested filter has committed.
        content = content.child(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation()),
        );
    } else if let Some(target) = failed_page_index {
        // Retry just the destination that failed; the visible page stays active.
        let c = colors.system_actions();
        content = content.child(div().absolute().bottom_0().left_0().right_0().child(
            h_stack().w_full().min_w(px(0.)).items_center().gap(px(8.))
                .px(px(12.)).py(px(4.)).bg(c.paper)
                .border_t_1().border_color(c.border)
                .child(div().text_size(px(12.)).text_color(c.text_secondary)
                    .flex_1().min_w(px(0.)).truncate()
                    .child(t!("CurseForge.page_load_retained", page = &(target + 1).to_string())))
                .child(crate::ui::components::button::tinted_action(&c, "cf-retry-target-page")
                    .h(px(28.)).text_size(px(12.)).child(t!("common.retry"))
                    .on_click(move |_, _, cx| request_page(target, cx))),
        ));
    } else if let Some(error) = results_error.as_ref() {
        content = content.child(div().absolute().bottom_0().left_0().right_0().child(
            super::loading::refresh_error(colors, t!("CurseForge.load_failed", error = error)),
        ));
    }

    content
}

fn default_install_target_for_results(cx: &App) -> Option<SharedString> {
    let selected_folder = cx.read_global(
        |state: &crate::ui::views::manage::state::ManagePageState, _cx| {
            state.selected_folder.clone()
        },
    );
    let local_versions = snapshot(cx);
    modals::default_install_target(selected_folder, &local_versions)
}

fn render_result_card(
    mode: ResourceViewMode,
    compact: bool,
    colors: &ThemeColors,
    props: &ResultCardProps,
    cache: &Entity<BoundedImageCache>,
    target: Option<SharedString>,
    started: Option<Instant>,
    now: Instant,
    index: usize,
) -> AnyElement {
    let c = *colors;
    let id = props.mod_id;
    let key = id as usize;
    let placeholder = move || catalog::logo(&c, lucide_gpui::icon!(image)).into_any_element();
    let logo = props.logo_url.clone().map_or_else(placeholder, |url| {
        img(url)
            .image_cache(cache)
            .size_full()
            .object_fit(ObjectFit::Cover)
            .with_loading(placeholder)
            .with_fallback(placeholder)
            .into_any_element()
    });
    let byline = props.primary_tag_label.as_ref().map_or_else(
        || props.authors.clone(),
        |kind| format!("{kind} · {}", props.authors).into(),
    );
    let stats = h_stack().items_center().flex_none().gap(px(8.))
        .text_size(px(12.)).line_height(px(16.)).text_color(c.text_secondary)
        .child(themed_icon(lucide_gpui::icon!(download), 14., c.text_secondary))
        .child(props.download_count_label.clone()).child(props.date_modified_label.clone());
    let install = catalog::install(&c, ("cf-install", key)).on_click(move |_, _, cx| {
        cx.stop_propagation();
        let state = cx.global::<DownloadPageState>();
        if !state.curseforge_results_loading && !state.curseforge_mod_page_open {
            modals::open_install_modal(id, target.clone(), cx);
        }
    });
    let card = if mode == ResourceViewMode::Grid {
        catalog::item_for(mode, &c, ("cf-resource", key), logo, props.title.clone(),
            props.summary.clone(), stats, install)
    } else {
        let detail = div().min_w(px(0.)).truncate().text_size(px(12.)).line_height(px(16.))
            .text_color(c.text_secondary).child(byline);
        selectable(&c, ("cf-resource", key))
            .w_full().h(px(catalog::DISCOVERY_ROW_HEIGHT)).min_w(px(0.)).flex_none().px(px(9.))
            .flex().items_center().gap(px(if compact { 10. } else { 14. }))
            .border_b_1().border_color(c.border)
            .child(center().size(px(38.)).flex_none().rounded(px(8.)).overflow_hidden().child(logo))
            .child(v_stack().flex_1().min_w(px(0.)).gap(px(4.))
                .child(div().flex().min_w(px(0.))
                    .when(compact, |row| row.flex_col().gap(px(1.)))
                    .when(!compact, |row| row.items_baseline().gap(px(9.)))
                    .child(div().min_w(px(0.)).truncate().text_size(px(14.)).line_height(px(18.))
                        .font_weight(FontWeight::MEDIUM).child(props.title.clone()))
                    .child(detail))
                .child(div().truncate().text_size(px(13.)).line_height(px(18.))
                    .text_color(c.text_secondary).child(props.summary.clone())))
            .children((!compact).then_some(stats))
            .child(install)
    }
    .on_click(move |_, _, cx| {
        let state = cx.global::<DownloadPageState>();
        if !state.curseforge_results_loading && !state.curseforge_mod_page_open {
            modals::open_mod_page(id, cx)
        }
    });
    if let Some(animation) = started.and_then(|at| result_card_animation(at, now, index)) {
        card.with_visual_animation(("cf-result", key), animation)
            .expect("row translation and opacity")
            .into_any_element()
    } else {
        card.into_any_element()
    }
}

fn result_card_animation(
    started_at: Instant,
    now: Instant,
    visible_index: usize,
) -> Option<Animation> {
    let elapsed_ms = now
        .saturating_duration_since(started_at)
        .as_millis()
        .min(u128::from(u64::MAX)) as u64;
    let stagger_ms = (visible_index.min(5) as u64).saturating_mul(RESULT_CARD_STAGGER_MS);
    let local_elapsed_ms = elapsed_ms.saturating_sub(stagger_ms);
    if local_elapsed_ms >= RESULT_CARD_ANIMATION_MS {
        return None;
    }

    let initial_progress = local_elapsed_ms as f32 / RESULT_CARD_ANIMATION_MS as f32;
    let initial_eased = crate::ui::animation::ease_out_cubic(initial_progress);
    let remaining_easing_range = 1.0 - initial_eased;
    if remaining_easing_range <= f32::EPSILON {
        return None;
    }

    let remaining_duration =
        Duration::from_millis(RESULT_CARD_ANIMATION_MS.saturating_sub(local_elapsed_ms));
    let remaining_delay = Duration::from_millis(stagger_ms.saturating_sub(elapsed_ms));
    // Results should settle into their final row positions immediately. A
    // second translation here made the list jump again when the request completed.
    let initial_opacity = 0.68 + initial_eased * 0.32;
    let animation = Animation::new(remaining_duration)
        .delay(remaining_delay)
        .fill_mode(FillMode::Both)
        .with_easing(move |progress| {
            let resumed_progress = initial_progress + progress * (1.0 - initial_progress);
            ((crate::ui::animation::ease_out_cubic(resumed_progress) - initial_eased)
                / remaining_easing_range)
                .clamp(0.0, 1.0)
        })
        .with_property(AnimationProperty::opacity(initial_opacity, 1.0));
    Some(animation)
}

pub(super) fn current_page(state: &DownloadPageState) -> catalog::Page {
    let pending = state.curseforge_pending_page_index;
    let committed = state.curseforge_page_index;
    let index = pending.unwrap_or(committed);
    let size = state.curseforge_page_size.max(1) as usize;
    let total = state.curseforge_total_count.map(|n| n as usize);
    let showing = if pending.is_some() {
        // Only allocate slots that can exist, especially on the last page.
        total.map_or(size, |n| n.saturating_sub(index.saturating_mul(size)).min(size))
    } else {
        state.curseforge_mods.len()
    };
    catalog::Page {
        index, size, total, showing,
        more: index < committed || state.curseforge_has_more,
        loading: (state.curseforge_results_loading && pending.is_none())
            || state.curseforge_invalidate_task.is_some()
            || state.curseforge_search_commit_task.is_some(),
    }
}

pub(super) fn request_page(page: usize, cx: &mut App) {
    let load = cx.update_global(|s: &mut DownloadPageState, _| {
        results_state::begin_page_transition(s, page)
    });
    if load {
        load_page_results(page, cx);
    }
}

#[cfg(test)]
mod capacity_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn capacity_tracks_whole_rows_and_leaves_list_paging_independent() {
        let width = px(1069.);
        assert_eq!(result_capacity(ResourceViewMode::Grid, width, px(432.)), 9);
        assert_eq!(result_capacity(ResourceViewMode::Grid, width, px(494.)), 9);
        assert_eq!(result_capacity(ResourceViewMode::Grid, width, px(495.)), 12);
        assert_eq!(result_capacity(ResourceViewMode::List, width, px(495.)), 6);
        for w in [500., 760., 1069., 1600.] {
            let columns = catalog::grid_columns(px(w));
            assert_eq!(result_capacity(ResourceViewMode::Grid, px(w), px(1.)) as usize, columns);
            let capped = result_capacity(ResourceViewMode::Grid, px(w), px(10000.)) as usize;
            assert_eq!(capped % columns, 0);
            assert!(capped <= MAX_PAGE_SIZE && capped + columns > MAX_PAGE_SIZE);
        }
    }
}
