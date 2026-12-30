use crate::ui::components::button::IconButton;
use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::icon::themed_icon;
use crate::ui::components::input::Input;
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::download::state::{
    DownloadChannelFilter, DownloadLoaderFilter, DownloadPageState, DownloadTab, ResourceViewMode,
};
use gpui::prelude::FluentBuilder as _;
use gpui::*;

pub(super) const CONTROL_HEIGHT: f32 = 36.;
const CONTROL_GAP: f32 = 9.;
const STACK_SEARCH_WIDTH: f32 = 560.;
const INLINE_TOGGLE_WIDTH: f32 = 540.;

fn search_width(viewport_width: Pixels) -> Pixels {
    px((viewport_width / px(1.) * 0.23).clamp(164., 276.).round())
}

const RESOURCE_VERSION_WIDTH: f32 = 126.;
const RESOURCE_SORT_WIDTH: f32 = 132.;

pub(super) fn render_toolbar(
    colors: &ThemeColors,
    state: &DownloadPageState,
    i18n: &I18n,
    viewport_width: Pixels,
    cx: &App,
) -> Div {
    let stack_search = viewport_width <= px(STACK_SEARCH_WIDTH);
    let view_in_heading = viewport_width > px(INLINE_TOGGLE_WIDTH);
    let search = render_toolbar_search(colors, state, cx)
        .when(stack_search, |search| search.w_full())
        .when(!stack_search, |search| search.w(search_width(viewport_width)));
    #[cfg(test)]
    let search = search.debug_selector(|| "catalog-toolbar-search".to_owned());

    v_stack()
        .relative()
        .w_full()
        .flex_none()
        .px(crate::ui::components::tabs::section_content_inset(viewport_width))
        .gap(px(8.))
        .child(render_tabs(colors, state, view_in_heading))
        .child(render_toolbar_controls(
            colors, state, i18n, search, view_in_heading,
        ))
        .when(cfg!(test), |toolbar| { #[cfg(test)] let toolbar = toolbar.child(tests::observe_shell_bounds("toolbar")); toolbar })
}

fn search_placeholder(tab: DownloadTab) -> SharedString {
    match tab {
        DownloadTab::Game => t!("DownloadPage.search_game"),
        DownloadTab::ResourcePack => t!("DownloadPage.search_resource"),
        DownloadTab::Mod => t!("DownloadPage.search_mods"),
        DownloadTab::Plugin => t!("DownloadPage.search_plugins"),
    }
}

fn render_toolbar_search(
    colors: &ThemeColors,
    state: &DownloadPageState,
    cx: &App,
) -> Stateful<Div> {
    let search = h_stack()
        .id("catalog-search")
        .relative()
        .flex_none()
        .min_w(px(0.))
        .h(px(CONTROL_HEIGHT))
        .rounded(px(10.))
        .border_1()
        .border_color(colors.border)
        .bg(colors.canvas_field)
        .items_center()
        .px(px(11.))
        .gap(px(7.))
        .child(themed_icon(
            lucide_gpui::icon!(search),
            16.,
            colors.text_secondary,
        ));
    if let Some(input) = state.search_input.as_ref() {
        let focus = input.read(cx).focus_handle(cx);
        let ring = colors.accent_text;
        search
            .track_focus(&focus)
            .focus(move |st| {
                st.border_color(ring).shadow(vec![BoxShadow {
                    color: ring,
                    blur_radius: px(0.),
                    spread_radius: px(1.),
                    offset: point(px(0.), px(0.)),
                }])
            })
            .child(
                Input::new(input)
                    .appearance(false)
                    .bordered(false)
                    .focus_bordered(false)
                    .cleanable(true)
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .with_size(crate::ui::components::input::InputSize::Small),
            )
    } else {
        search.child(
            div()
                .text_size(px(13.))
                .text_color(colors.text_secondary)
                .truncate()
                .child(search_placeholder(state.tab)),
        )
    }
}

fn render_tabs(c: &ThemeColors, state: &DownloadPageState, view_in_heading: bool) -> Div {
    use crate::ui::components::tabs::{TabItem, Tabs};
    use DownloadTab::*;
    let items = [
        (Game, t!("DownloadPage.tab_game")),
        (ResourcePack, "CurseForge".into()),
        (Mod, t!("DownloadPage.tab_mods")),
        (Plugin, t!("DownloadPage.tab_plugins")),
    ]
    .into_iter()
    .map(|(tab, label)| {
        TabItem::new(
            format!("catalog-{}", tab.index()),
            label,
            state.tab == tab,
            move |w, cx| select_tab(tab, w, cx),
        )
        .guide_target(match tab {
            Game => Some(crate::ui::onboarding::targets::Target::GameCatalog),
            Mod => Some(crate::ui::onboarding::targets::Target::ModCatalog),
            _ => None,
        })
    })
    .collect();
    h_stack()
        .relative()
        .w_full()
        .flex_none()
        .min_h(px(44.))
        .child(
            Tabs::new("catalog-tabs", &c.system_actions(), items)
                .section_tabs()
                .section_spacing(px(24.), px(44.))
                .interruptible_indicator(),
        )
        .when(view_in_heading && state.tab != DownloadTab::Game, |heading| {
            heading.child(div().absolute().right_0().top(px(5.)).child(view_toggle(c, state)))
        })
        .when(cfg!(test), |toolbar| { #[cfg(test)] let toolbar = toolbar.child(tests::observe_shell_bounds("tabs")); toolbar })
}

pub(crate) fn select_tab(tab: DownloadTab, window: &mut Window, cx: &mut App) {
    let placeholder = search_placeholder(tab);
    if cx.global::<DownloadPageState>().tab == tab {
        return;
    }
    super::page_jump::reset(cx);
    let draft = {
        let s = cx.global::<DownloadPageState>();
        s.search_input
            .as_ref()
            .map_or_else(|| s.search_query.clone(), |input| input.read(cx).value())
    };
    let revision = cx.update_global(|s: &mut DownloadPageState, cx| {
        s.tab_switch_revision = s.tab_switch_revision.wrapping_add(1);
        s.tab_fade_started_at = Some(crate::ui::animation::tab_fade_anchor(
            s.tab_fade_started_at, std::time::Instant::now(),
        ));
        switch_search(s, tab, draft);
        s.page_turns = [None; 4];
        if let Some(ref search_input) = s.search_input {
            let query = s.search_query.clone();
            let _ = search_input.update(cx, |st, cx| {
                st.set_placeholder(placeholder.clone(), cx);
                st.set_text(query.clone(), cx);
            });
        }
        s.tab_switch_revision
    });

    // Ignore scheduled work from any tap superseded before the next frame.
    window.on_next_frame(move |_window, cx| {
        let state = cx.global::<DownloadPageState>();
        if state.tab != tab || state.tab_switch_revision != revision {
            return;
        }
        match tab {
            DownloadTab::Game => {
                cx.update_global(|s: &mut DownloadPageState, _cx| {
                    if (!s.loading && s.versions_clock.due(std::time::Instant::now())) || s.versions_source != crate::core::minecraft::remote_versions::configured_source_key() {
                        s.force_refresh_next = true;
                    }
                });
            }
            DownloadTab::ResourcePack => {
                cx.update_global(|s: &mut DownloadPageState, _cx| {
                    if !s.curseforge_loaded && !s.curseforge_loading {
                        s.curseforge_invalidate_seq = s.curseforge_invalidate_seq.wrapping_add(1);
                    }
                });
                // Entering the tab is a revalidation trigger. If a request
                // is running, keep it; otherwise let the cache freshness decide.
                cx.update_global(|s: &mut DownloadPageState, _| {
                    if s.curseforge_results_abort_handle.is_none() && s.curseforge_pending_page_index.is_none() {
                        s.curseforge_last_query_key = SharedString::default();
                    }
                });
                // Revalidate cached metadata on each intentional return to CF.
                super::curseforge::ensure_versions_loaded(cx, true);
                super::curseforge::ensure_results_loaded(cx);
            }
            DownloadTab::Mod => {
                super::ensure_levilamina_support_loaded(cx);
                let native_source = cx.read_global(|state: &DownloadPageState, _cx| {
                    state.levilauncher_selected_loader == "native"
                });
                if native_source {
                    super::ensure_native_mods_loaded(cx);
                } else {
                    super::ensure_levilauncher_loaded(cx);
                }
            }
            DownloadTab::Plugin => super::plugins::load(cx, false),
        }
    });
}

fn switch_search(state: &mut DownloadPageState, tab: DownloadTab, draft: SharedString) {
    state.catalog_searches[state.tab.index()] = draft;
    if state.tab == DownloadTab::ResourcePack {
        state.curseforge_share_import = None;
        state.cancel_curseforge_prefetch();
        state.curseforge_search_commit_task.take();
        state.curseforge_search_commit_seq = state.curseforge_search_commit_seq.wrapping_add(1);
    }
    if state.tab == DownloadTab::Plugin { super::plugins::deactivate(state); }
    state.tab = tab;
    state.mod_catalog_filters_open = false;
    state.search_query = state.catalog_searches[tab.index()].clone();
}

fn channel_picker(c: &ThemeColors, state: &DownloadPageState) -> Dropdown {
    use DownloadChannelFilter::*;
    let filters = [All, Release, Preview, Beta];
    let labels = [t!("common.all"), t!("Catalog.channel_release"), t!("Catalog.channel_preview"), "Beta".into()];
    let selected = filters.iter().position(|filter| *filter == state.channel_filter).unwrap_or(1);
    Dropdown::new(
        "catalog-channel", c, px(96.), labels[selected].clone(),
        labels.into_iter().map(DropdownOption::from).collect(), selected, true,
        move |index, _, cx| {
            let Some(&filter) = filters.get(index) else { return; };
            cx.update_global(|state: &mut DownloadPageState, _| {
                if state.channel_filter != filter {
                    state.channel_filter = filter;
                    state.set_page_index(0);
                    state.game_rows_scroll.set_offset(point(px(0.), px(0.)));
                }
            });
        },
    ).with_height(px(CONTROL_HEIGHT)).flat_trigger()
}

fn render_toolbar_controls(
    colors: &ThemeColors,
    state: &DownloadPageState,
    i18n: &I18n,
    search: Stateful<Div>,
    view_in_heading: bool,
) -> Div {
    let tab = state.tab;
    let refresh_disabled = match tab {
        DownloadTab::Game => state.loading || state.force_refresh_next,
        DownloadTab::ResourcePack => {
            state.curseforge_invalidate_task.is_some()
                || state.curseforge_search_commit_task.is_some()
                || state.curseforge_loading
                || state.curseforge_results_loading
                || state.curseforge_results_abort_handle.is_some()
                || state.curseforge_pending_page_index.is_some()
                || state.curseforge_page_commit_task.is_some()
        }
        DownloadTab::Mod => {
            if state.levilauncher_selected_loader == "native" {
                state.native_mods_loading
            } else {
                state.levilauncher_loading
            }
        }
        DownloadTab::Plugin => state.plugin_catalog.listing.loading,
    };

    let control_colors = ThemeColors {
        border: transparent_black(),
        ..*colors
    };
    let loader_filter: AnyElement = if tab == DownloadTab::Game {
        let (label, selected_index) = match state.loader_filter {
            DownloadLoaderFilter::All => (t!("Catalog.by_loader"), 0usize),
            DownloadLoaderFilter::Vanilla => (t!("DownloadPage.filter_vanilla"), 1usize),
            DownloadLoaderFilter::LeviLamina => (t!("DownloadPage.filter_levilamina"), 2usize),
        };
        Dropdown::new(
            "download-loader-filter",
            &control_colors,
            px(122.),
            label,
            vec![
                DropdownOption::from(t!("DownloadPage.filter_all_loaders")),
                DropdownOption::from(t!("DownloadPage.filter_vanilla")),
                DropdownOption::from(t!("DownloadPage.filter_levilamina")),
            ],
            selected_index,
            state.levilamina_support_loaded || state.loader_filter == DownloadLoaderFilter::All,
            move |index, _window, cx| {
                let filter = match index {
                    1 => DownloadLoaderFilter::Vanilla,
                    2 => DownloadLoaderFilter::LeviLamina,
                    _ => DownloadLoaderFilter::All,
                };
                cx.update_global(|state: &mut DownloadPageState, _cx| {
                    if state.loader_filter == filter {
                        return;
                    }
                    state.loader_filter = filter;
                    state.set_page_index(0);
                    state.game_rows_scroll.set_offset(point(px(0.), px(0.)));
                });
            },
        )
        .fit_trigger_label()
        .with_height(px(CONTROL_HEIGHT))
        .rounded(px(10.))
        .into_any_element()
    } else {
        div().into_any_element()
    };

    let refresh = IconButton::new("download-refresh", lucide_gpui::icon!(refresh_cw))
        .icon_color(colors.text_secondary)
        .size(px(CONTROL_HEIGHT))
        .rounded_full()
        .hover_fill(colors.surface_hover)
        .spinning(refresh_disabled)
        .disabled(refresh_disabled)
        .on_click(|_ev, _window, cx: &mut App| {
            let refreshed_tab = cx.read_global(|s: &DownloadPageState, _cx| s.tab);
            if refreshed_tab == DownloadTab::Plugin {
                super::plugins::load(cx, true);
                return;
            }
            if refreshed_tab == DownloadTab::Mod {
                let native_source = cx.read_global(|state: &DownloadPageState, _cx| {
                    state.levilauncher_selected_loader == "native"
                });
                super::load_mod_catalog(native_source, true, cx);
                return;
            }
            cx.update_global(|s: &mut DownloadPageState, cx| match s.tab {
                DownloadTab::Plugin => {}
                DownloadTab::Game => {
                    s.force_refresh_next = true;
                    s.loading = false;
                    s.error = None;
                    // Retain the committed list until a new catalog succeeds.
                }
                DownloadTab::ResourcePack => {
                    crate::ui::views::download::curseforge::schedule_invalidation(s, cx);
                    s.curseforge_loaded = false;
                    s.curseforge_loading = false;
                    s.curseforge_error = None;
                    // Explicit retry bypasses freshness; keep rendered rows until success.
                    s.curseforge_pages.clear();
                    // Retry the visible page. Do not jump to page one on a failed revalidation.
                    s.curseforge_last_query_key = SharedString::from("");
                    s.curseforge_results_error = None;
                    s.curseforge_results_loading = true;
                    // The results commit owns the scroll reset.
                }
                DownloadTab::Mod => {}
            });

        })
        .into_any_element();

    let mut row = div()
        .flex_none()
        .min_w(px(0.))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(CONTROL_GAP));
    let mut actions = div()
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(CONTROL_GAP));

    match tab {
        DownloadTab::Plugin => {
            row = row
                .child(super::plugins::category_picker(colors, state))
                .child(super::plugins::publisher_picker(colors, state))
                .child(sort_control(colors, state));
            actions = actions.child(crate::ui::window::import::plugin::button(colors, "catalog-plugin-import-local"));
        }
        DownloadTab::Game => {
            row = row.child(channel_picker(colors, state)).child(loader_filter);
            actions = actions.child(
                div()
                    .relative()
                    .h(px(CONTROL_HEIGHT))
                    .child(
                        crate::ui::components::button::secondary_button(
                            colors,
                            "download-import",
                            "",
                        )
                        .child(themed_icon(
                            lucide_gpui::icon!(folder_open),
                            16.,
                            colors.text_secondary,
                        ))
                        .child(t!("DownloadPage.local_install"))
                        .h(px(CONTROL_HEIGHT))
                        .rounded(px(10.))
                        .on_click(|_, window, cx| {
                            super::version_import::pick_and_import_local_version(window, cx);
                        }),
                    ),
            );
            let available = super::game::has_catalog_cdn_sample(state);
            let cdn = crate::ui::components::button::command(colors, "download-cdn", false)
                .child(themed_icon(
                    lucide_gpui::icon!(network),
                    15.,
                    colors.text_secondary,
                ))
                .child(t!("PreviewGallery.scene_25"))
                .h(px(CONTROL_HEIGHT))
                .rounded(px(10.))
                .when(available, |button| {
                    button.on_click(|_, _, cx| super::game::open_catalog_cdn(cx))
                })
                .when(!available, |button| {
                    button.cursor_default().opacity(0.60).tab_index(-1)
                });
            actions = actions.child(cdn);
        }
        DownloadTab::ResourcePack => {
            let sort_enabled = state.curseforge_loaded || !state.curseforge_mods.is_empty();
            let version_select = version_picker(colors, state);

            let sort_options = vec![
                DropdownOption::from(t!("CurseForge.sort_featured")),
                DropdownOption::from(t!("CurseForge.sort_popularity")),
                DropdownOption::from(t!("CurseForge.sort_updated")),
                DropdownOption::from(t!("CurseForge.sort_name")),
                DropdownOption::from(t!("CurseForge.sort_downloads")),
            ];

            let (sort_label, sort_selected_index) = match state.curseforge_sort_field {
                2 => (t!("CurseForge.sort_popularity"), 1usize),
                3 => (t!("CurseForge.sort_updated"), 2usize),
                4 => (t!("CurseForge.sort_name"), 3usize),
                6 => (t!("CurseForge.sort_downloads"), 4usize),
                _ => (t!("CurseForge.sort_featured"), 0usize),
            };

            let sort_select = super::curseforge::cf_popup(
                "download-cf-sort",
                colors,
                px(RESOURCE_SORT_WIDTH),
                sort_label,
                sort_options,
                sort_selected_index,
                sort_enabled,
                true,
                move |ix, _window, cx| {
                    let sort_field = match ix {
                        1 => 2,
                        2 => 3,
                        3 => 4,
                        4 => 6,
                        _ => 1,
                    };
                    cx.update_global(|s: &mut DownloadPageState, cx| {
                        crate::ui::views::download::curseforge::apply_query_change(s, cx, |s| {
                            if s.curseforge_sort_field == sort_field {
                                return false;
                            }
                            s.curseforge_sort_field = sort_field;
                            s.curseforge_page_index = 0;
                            true
                        });
                    });
                    crate::ui::views::download::curseforge::ensure_results_loaded(cx);
                },
            );

            // One compact filter group, but separate checked menus for each field.
            // Sorting is deliberately outside it: it changes order, not membership.
            let group = || h_stack().flex_none().items_center().h(px(CONTROL_HEIGHT))
                .px(px(2.)).gap(px(2.)).rounded(px(10.)).border_1()
                .border_color(colors.border).bg(colors.surface);
            let divider = || div().flex_none().w(px(1.)).h(px(15.)).bg(colors.border);
            row = row
                .child(group()
                    .child(super::curseforge::category_dropdown(colors, i18n, state))
                    .child(divider())
                    .child(super::curseforge::subcategory_picker(colors, i18n, state))
                    .child(divider())
                    .child(version_select))
                .child(group().child(sort_select));
            actions = actions.child(super::curseforge::share_button(colors));
        }
        DownloadTab::Mod => {
            row = row.child(super::mods::source_picker(colors, state));
            if state.levilauncher_selected_loader != "native" {
                row = row
                    .child(super::mods::version_picker(colors, state))
                    .child(super::mods::advanced_filter_button(colors, state));
            }
            row = row.child(super::mods::sort_control(colors, state));
        }

    }

    let filters = row.when(has_resettable_filters(state), |group| {
        group.child(clear_button(colors))
    });
    // The reference has no always-present refresh button. Keep an explicit
    // retry in recoverable failure states, not a second default toolbar action.
    let retry_visible = match tab {
        DownloadTab::Game => false,
        DownloadTab::ResourcePack => state.curseforge_error.is_some() || state.curseforge_results_error.is_some(),
        DownloadTab::Mod => {
            if state.levilauncher_selected_loader == "native" {
                state.native_mods_error.is_some()
            } else {
                state.levilauncher_error.is_some()
            }
        }
        DownloadTab::Plugin => state.plugin_catalog.has_error(),
    };
    let auxiliary = actions
        .min_h(px(CONTROL_HEIGHT))
        .ml_auto()
        .when(tab != DownloadTab::Game && !view_in_heading, |actions| {
            actions.child(view_toggle(colors, state))
        })
        .when(retry_visible, |actions| actions.child(refresh));
    #[cfg(test)]
    let auxiliary = auxiliary.child(tests::observe_actions());
    h_stack()
        .w_full()
        .min_w(px(0.))
        .flex_wrap()
        .items_center()
        .gap(px(CONTROL_GAP))
        .child(search)
        .child(filters.max_w_full())
        .child(auxiliary)
}

/// A failed metadata request must not disable the whole resource browser.
/// Keep the shared pop-up and offer explicit recovery without changing settings.
fn version_picker(colors: &ThemeColors, state: &DownloadPageState) -> Dropdown {
    if state.curseforge_versions.is_empty() {
        let error = (!state.curseforge_versions_loading).then_some(state.curseforge_versions_error.as_ref()).flatten();
        if let Some(error) = error {
            return super::curseforge::cf_popup(
                "download-cf-version", colors, px(RESOURCE_VERSION_WIDTH),
                t!("CurseForge.version_filter_unavailable"),
                vec![
                    DropdownOption {
                        label: t!("CurseForge.version_filter_retry"),
                        detail: Some(error.clone()),
                    },
                    DropdownOption {
                        label: t!("CurseForge.version_filter_source_settings"),
                        detail: Some(t!("CurseForge.version_filter_source_hint")),
                    },
                ],
                usize::MAX, true, false,
                |index, _, cx| {
                    match index {
                        0 => super::curseforge::ensure_versions_loaded(cx, true),
                        1 => crate::ui::views::settings::open_download_preferences(cx),
                        _ => {}
                    }
                },
            );
        }
        // Also covers the frame before the asynchronous metadata task starts.
        return super::curseforge::cf_popup(
            "download-cf-version", colors, px(RESOURCE_VERSION_WIDTH),
            t!("common.loading"), Vec::new(), usize::MAX, false, false,
            |_, _, _| {},
        );
    }

    let versions = state.curseforge_versions.clone();
    let epoch = state.curseforge_view_epoch;
    let options = std::iter::once(DropdownOption::from(t!("common.all_versions")))
        .chain(versions.iter().cloned().map(DropdownOption::from))
        .collect();
    let selected = versions.iter()
        .position(|version| version == &state.curseforge_selected_game_version)
        .map_or(0, |index| index + 1);
    let label = if state.curseforge_selected_game_version.trim().is_empty() {
        t!("DownloadPage.tab_game")
    } else {
        state.curseforge_selected_game_version.clone()
    };
    super::curseforge::cf_popup(
        "download-cf-version", colors, px(RESOURCE_VERSION_WIDTH), label,
        options, selected, true, false,
        move |index, _, cx| {
            let version = if index == 0 {
                SharedString::default()
            } else if let Some(version) = versions.get(index - 1) {
                version.clone()
            } else {
                return;
            };
            cx.update_global(|state: &mut DownloadPageState, cx| {
                super::curseforge::apply_query_change(state, cx, |state| {
                    // An open menu may outlive a refresh or a source change;
                    // never apply the same positional index to a new catalog.
                    if state.curseforge_view_epoch != epoch
                        || state.curseforge_selected_game_version == version
                        || (!version.is_empty() && !state.curseforge_versions.contains(&version))
                    {
                        return false;
                    }
                    state.curseforge_selected_game_version = version;
                    state.curseforge_page_index = 0;
                    true
                });
            });
            super::curseforge::ensure_results_loaded(cx);
        },
    )
}

fn view_toggle(c: &ThemeColors, state: &DownloadPageState) -> Div {
    use crate::ui::components::{button::selectable, tooltip::Tooltip};
    let tab = state.tab;
    let selected = state.catalog_view_modes[tab.index()];
    let options = [
        (
            ResourceViewMode::List,
            "catalog-view-list",
            lucide_gpui::icon!(list),
            t!("DownloadPage.catalog_list_view"),
        ),
        (
            ResourceViewMode::Grid,
            "catalog-view-grid",
            lucide_gpui::icon!(layout_grid),
            t!("DownloadPage.catalog_grid_view"),
        ),
    ];
    h_stack()
        .flex_none()
        .h(px(CONTROL_HEIGHT))
        .items_center()
        .gap(px(2.))
        .p(px(3.))
        .rounded(px(10.))
        .bg(c.surface)
        .children(options.into_iter().map(|(mode, id, icon, label)| {
            let active = mode == selected;
            let control_colors = ThemeColors {
                surface_hover: if active { c.paper } else { c.surface_hover },
                ..*c
            };
            Tooltip::new(label).attach(
                selectable(&control_colors, id)
                    .size(px(30.))
                    .rounded(px(7.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(active, |tab| tab.bg(c.paper))
                    .child(themed_icon(
                        icon,
                        16.,
                        if active {
                            c.system_actions().accent_text
                        } else {
                            c.text_secondary
                        },
                    ))
                    .on_click(move |_, _, cx| {
                        cx.update_global(|state: &mut DownloadPageState, _| {
                            if state.tab != tab || state.catalog_view_modes[tab.index()] == mode {
                                return;
                            }
                            state.catalog_view_modes[tab.index()] = mode;
                            if tab == DownloadTab::ResourcePack {
                                state
                                    .curseforge_results_scroll
                                    .set_offset(point(px(0.), px(0.)));
                            } else if tab == DownloadTab::Mod {
                                state.levilauncher_scroll.set_offset(point(px(0.), px(0.)));
                            }
                        });
                    }),
            )
        }))
}

fn sort_control(colors: &ThemeColors, state: &DownloadPageState) -> Dropdown {
    let plugins = state.tab == DownloadTab::Plugin;
    let mut options = vec![
        DropdownOption::from(if plugins {
            t!("CurseForge.sort_downloads")
        } else {
            t!("Catalog.updated")
        }),
        DropdownOption::from(t!("Catalog.version")),
    ];
    if plugins {
        options.push(DropdownOption::from(t!("Catalog.name")));
    }
    let selected = if plugins && state.plugin_catalog.sort_by_name {
        2
    } else {
        usize::from(if plugins {
            state.plugin_catalog.sort_by_version
        } else {
            !state.sort_by_date
        })
    };
    let control_colors = ThemeColors {
        border: transparent_black(),
        ..*colors
    };
    Dropdown::new(
        "catalog-order",
        &control_colors,
        px(if plugins { 108. } else { 114. }),
        options[selected].label.clone(),
        options,
        selected,
        true,
        move |i, _, cx| {
            cx.update_global(|state: &mut DownloadPageState, _| {
                state.set_page_index(0);
                if plugins {
                    state.plugin_catalog.sort_by_version = i == 1;
                    state.plugin_catalog.sort_by_name = i == 2;
                } else {
                    state.sort_by_date = i == 0;
                    state.game_rows_scroll.set_offset(point(px(0.), px(0.)));
                }
            });
            if plugins { super::plugins::load(cx,false); }
        },
    )
    .with_height(px(CONTROL_HEIGHT))
    .rounded(px(10.))
    .align_menu_end()
}

fn has_resettable_filters(state: &DownloadPageState) -> bool {
    let searching = !state.search_query.trim().is_empty();
    searching
        || match state.tab {
            DownloadTab::Game => {
                state.channel_filter != DownloadChannelFilter::Release
                    || state.loader_filter != DownloadLoaderFilter::All
                    || !state.sort_by_date
            }
            DownloadTab::ResourcePack => {
                state.curseforge_selected_root_id.is_some()
                    || state.curseforge_selected_sub_id.is_some()
                    || !state.curseforge_selected_game_version.is_empty()
                    || state.curseforge_sort_field != 1
            }
            DownloadTab::Mod => {
                !state.levilauncher_selected_loader_version.is_empty()
                    || state.levilauncher_min_stars > 0
                    || state.levilauncher_min_downloads > 0
                    || state.levilauncher_sort
                        != crate::ui::views::download::state::ModSort::Updated
                    || !state.levilauncher_sort_descending
            }
            DownloadTab::Plugin => state.plugin_catalog.has_filters(),
        }
}

fn clear_button(c: &ThemeColors) -> Stateful<Div> {
    use crate::ui::components::{button::icon_action, tooltip::Tooltip};
    Tooltip::new(t!("Catalog.reset_filters")).attach(
        icon_action(c, "catalog-reset", lucide_gpui::icon!(rotate_ccw))
            .size(px(CONTROL_HEIGHT))
            .rounded_full()
            .bg(transparent_black())
            .border_color(transparent_black())
            .on_click(|_, _, cx| {
                let (tab, input) = cx.update_global(|s: &mut DownloadPageState, cx| {
                    s.search_query = SharedString::default();
                    s.catalog_searches[s.tab.index()] = SharedString::default();
                    match s.tab {
                        DownloadTab::Game => {
                            s.set_page_index(0);
                            s.channel_filter = DownloadChannelFilter::Release;
                            s.loader_filter = DownloadLoaderFilter::All;
                            s.sort_by_date = true;
                            s.game_rows_scroll.set_offset(point(px(0.), px(0.)));
                        }
                        DownloadTab::ResourcePack => {
                            s.curseforge_search_commit_task.take();
                            s.curseforge_search_commit_seq =
                                s.curseforge_search_commit_seq.wrapping_add(1);
                            s.curseforge_selected_root_id = None;
                            s.curseforge_selected_sub_id = None;
                            s.curseforge_selected_game_version = SharedString::default();
                            s.curseforge_sort_field = 1;
                            s.curseforge_page_index = 0;
                            super::curseforge::invalidate_results_now(s, cx);
                        }
                        DownloadTab::Mod => {
                            s.levilauncher_min_downloads = 0;
                            s.levilauncher_min_stars = 0;
                            s.levilauncher_selected_loader_version = SharedString::default();
                            s.levilauncher_sort =
                                crate::ui::views::download::state::ModSort::Updated;
                            s.levilauncher_sort_descending = true;
                            s.reset_mod_pagination();
                        }
                        DownloadTab::Plugin => {
                            s.plugin_catalog.reset_filters();
                            s.set_page_index(0);
                        }
                    }
                    (s.tab, s.search_input.clone())
                });
                if let Some(input) = input {
                    input.update(cx, |input, cx| input.set_text("", cx));
                }
                if tab == DownloadTab::Plugin { super::plugins::load(cx,false); }
                if tab == DownloadTab::ResourcePack {
                    super::curseforge::ensure_results_loaded(cx);
                }
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::components::dropdown::DropdownOverlayState;
    use crate::ui::components::page_shell::PAGE_INSET_X;

    #[::core::prelude::v1::test]
    fn reset_only_appears_when_the_current_catalog_can_be_reset() {
        let mut state = DownloadPageState::default();
        assert!(!has_resettable_filters(&state));
        state.set_page_index(3);
        assert!(!has_resettable_filters(&state));
        state.channel_filter = DownloadChannelFilter::Preview;
        assert!(has_resettable_filters(&state));
        state.channel_filter = DownloadChannelFilter::Release;
        state.sort_by_date = false;
        assert!(has_resettable_filters(&state));
        state.tab = DownloadTab::Plugin;
        assert!(!has_resettable_filters(&state));
        state.search_query = "probe".into();
        assert!(has_resettable_filters(&state));
        state.tab = DownloadTab::ResourcePack;
        assert!(has_resettable_filters(&state));
        state.search_query = SharedString::default();
        assert!(!has_resettable_filters(&state));
    }

    #[::core::prelude::v1::test]
    fn tabs_restore_only_their_own_search_drafts() {
        let mut state = DownloadPageState::default();
        switch_search(&mut state, DownloadTab::ResourcePack, "1.26.40".into());
        assert!(state.search_query.is_empty());
        switch_search(&mut state, DownloadTab::Mod, "Lucky".into());
        assert!(state.search_query.is_empty());
        switch_search(&mut state, DownloadTab::Game, "WorldEdit".into());
        assert_eq!(state.search_query.as_ref(), "1.26.40");
        switch_search(&mut state, DownloadTab::ResourcePack, "1.26.50".into());
        assert_eq!(state.search_query.as_ref(), "Lucky");
    }

    #[derive(Default)]
    struct ToolbarGeometry {
        toolbar: Option<Bounds<Pixels>>,
        tabs: Option<Bounds<Pixels>>,
        actions: Option<Bounds<Pixels>>,
    }

    impl Global for ToolbarGeometry {}

    // Test-only bounds observations: no additional production observers.
    pub(super) fn observe_actions() -> BoundsObserver {
        bounds_observer(move |bounds, _window, cx| {
            let Some(geometry) = cx.try_global::<ToolbarGeometry>() else {
                return;
            };
            if geometry.actions != Some(bounds) {
                cx.global_mut::<ToolbarGeometry>().actions = Some(bounds);
            }
        })
        .absolute()
        .inset_0()
    }

    pub(super) fn observe_shell_bounds(area: &'static str) -> BoundsObserver {
        bounds_observer(move |bounds, _, cx| {
            if cx.try_global::<ToolbarGeometry>().is_some() {
                let state = cx.global_mut::<ToolbarGeometry>();
                if area == "toolbar" { state.toolbar = Some(bounds); }
                else { state.tabs = Some(bounds); }
            }
        }).absolute().inset_0()
    }

    struct ToolbarProbe(DownloadPageState);

    impl Render for ToolbarProbe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().px(PAGE_INSET_X).child(render_toolbar(
                &crate::ui::theme::ThemeColors::new(0., None),
                &self.0,
                cx.global::<I18n>(),
                window.viewport_size().width,
                cx,
            ))
        }
    }

    struct VersionPickerProbe;
    impl Render for VersionPickerProbe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let colors = crate::ui::theme::ThemeColors::new(0., None);
            div().relative().size_full().p(px(24.))
                .child(h_stack().child(div().debug_selector(|| "cf-version-picker-probe".into())
                    .child(version_picker(&colors, cx.global::<DownloadPageState>()))))
                .child(crate::ui::components::dropdown::render_overlay(
                    window, cx.global::<DropdownOverlayState>()))
        }
    }

    #[gpui::test]
    fn curseforge_version_picker_cold_disabled_error_recoverable_and_warm_interactive(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(DropdownOverlayState::default());
            cx.set_global(DownloadPageState::default());
        });
        let (probe, visual) = cx.add_window_view(|_, _| VersionPickerProbe);
        for width in [1069., 760., 420.] {
            visual.simulate_resize(size(px(width), px(660.)));
            for (loading, error, ready, interactive) in [
                (false, false, false, false),
                (true, false, false, false),
                (false, true, false, true),
                (true, false, true, true),
                (false, false, true, true),
            ] {
                visual.update(|_, cx| {
                    cx.update_global(|state: &mut DownloadPageState, _| {
                        state.curseforge_versions_loading = loading;
                        state.curseforge_versions_error = error.then(|| "mirror v1 HTTP 404; v2 HTTP 404".into());
                        state.curseforge_versions = if ready { vec!["26.70".into(), "26.60".into()] } else { Vec::new() };
                    });
                    probe.update(cx, |_, cx| cx.notify());
                });
                let bounds = visual.debug_bounds("cf-version-picker-probe").unwrap();
                assert!(bounds.right() < px(width));
                visual.simulate_click(bounds.center(), Modifiers::default());
                visual.update(|window, cx| {
                    assert_eq!(
                        crate::ui::components::dropdown::has_interactive_overlay(window, cx.global::<DropdownOverlayState>()),
                        interactive, "width={width}, loading={loading}, error={error}, ready={ready}");
                });
                if interactive {
                    visual.simulate_click(bounds.center(), Modifiers::default());
                }
            }
        }
    }

    #[gpui::test]
    fn compact_catalog_toolbar_aligns_search_with_each_tab(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(DropdownOverlayState::default());
            cx.set_global(ToolbarGeometry::default());
        });
        let (probe, visual) = cx.add_window_view(|_, _| ToolbarProbe(DownloadPageState::default()));
        for (width, scale) in [(972., 1.), (760., 1.25), (1200., 1.5), (972., 2.)] {
            visual.simulate_resize(size(px(width), px(560.)));
            visual.simulate_scale_factor_change(scale);
            visual.update(|window, _| assert_eq!(window.scale_factor(), scale));
            let mut reference = None;
            for tab in [
                DownloadTab::Game,
                DownloadTab::Mod,
                DownloadTab::ResourcePack,
                DownloadTab::Plugin,
                DownloadTab::Game,
            ] {
                probe.update(visual, |probe, cx| {
                    probe.0.tab = tab;
                    cx.notify();
                });
                // Measure the search control itself, not a child inset by its border.
                let search = visual.debug_bounds("catalog-toolbar-search").unwrap();
                let import = visual.debug_bounds("catalog-plugin-import-local");
                assert_eq!(import.is_some(), tab == DownloadTab::Plugin);
                if let Some(button) = import { assert!(button.left() >= px(0.) && button.right() <= px(width)); }
                visual.update(|_, cx| {
                    let geometry = cx.global::<ToolbarGeometry>();
                    let toolbar = geometry.toolbar.unwrap();
                    let tabs = geometry.tabs.unwrap();
                    let actions = geometry.actions.unwrap();
                    let tolerance = px(1. / scale);
                    let close = |actual: Pixels, expected: Pixels| {
                        assert!(
                            (actual - expected).abs() <= tolerance,
                            "{tab:?} at {width}px / {scale}: {actual:?} vs {expected:?}"
                        );
                    };
                    close(tabs.size.height, px(44.));
                    close(search.origin.y, tabs.bottom() + px(8.));
                    let inset = crate::ui::components::tabs::section_content_inset(px(width));
                    let compact = width <= STACK_SEARCH_WIDTH;
                    close(
                        search.size.width,
                        if compact {
                            toolbar.size.width - inset * 2.
                        } else {
                            search_width(px(width))
                        },
                    );
                    close(search.origin.x, toolbar.origin.x + inset);
                    close(actions.right(), toolbar.right() - inset);
                    if compact {
                        close(actions.origin.y, search.bottom() + px(CONTROL_GAP));
                    } else {
                        assert!(actions.origin.y >= search.origin.y);
                        if width >= 972. {
                            close(search.origin.y, actions.origin.y);
                        }
                    }
                    let current = (tabs, search.origin.y);
                    if let Some((prior_tabs, prior_search_y)) = reference {
                        assert_eq!(tabs, prior_tabs);
                        close(current.1, prior_search_y);
                    } else {
                        reference = Some(current);
                    }
                });
            }
        }
    }
}
