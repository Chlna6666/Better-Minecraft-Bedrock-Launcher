use crate::ui::animation::{apple_spring, settled_animation};
use crate::ui::components::button::IconButton;
use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::icon::themed_icon;
use crate::ui::components::input::Input;
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::download::state::{
    DownloadChannelFilter, DownloadLoaderFilter, DownloadPageState, DownloadTab,
};
use gpui::AnimationExt as _;
use gpui::*;

const CONTROL_HEIGHT: f32 = 38.0;
const CONTROL_GAP: f32 = 12.0;
const SEARCH_WIDTH: f32 = 160.0;
const PRIMARY_FILTER_WIDTH: f32 = 132.0;
const SECONDARY_FILTER_WIDTH: f32 = 112.0;
const RESOURCE_VERSION_WIDTH: f32 = 148.0;
const RESOURCE_SORT_WIDTH: f32 = 112.0;
// Reserve the widest control group (Game) for every tab so the wrap
// breakpoint depends on window width, not on the selected page.
const TOOLBAR_CONTROLS_MIN_WIDTH: f32 =
    SEARCH_WIDTH + PRIMARY_FILTER_WIDTH + SECONDARY_FILTER_WIDTH
        + 2.0 * CONTROL_HEIGHT + 4.0 * CONTROL_GAP;
const TAB_INSET: f32 = 3.0;
const TAB_GAP: f32 = 4.0;
const TAB_HEIGHT: f32 = CONTROL_HEIGHT - 2.0 * (TAB_INSET + 1.0);

pub(super) fn render_toolbar(colors: &ThemeColors, state: &DownloadPageState, i18n: &I18n) -> Div {
    #[cfg(target_os = "android")]
    {
        let width = crate::android::content_width();
        let inline = width >= px(708.);
        let control_strip = div()
            .flex().items_center().gap(px(6.)).min_w(px(0.))
            .when(inline, |row| row.flex_1())
            .when(!inline, |row| row.w_full())
            .child(div().flex_1().min_w(px(104.)).h(px(CONTROL_HEIGHT))
                .child(render_toolbar_search(colors, state, i18n)))
            .child(div().id("android-download-controls").flex_none()
                .max_w(if inline { px(320.) } else { (width - px(122.)).max(px(112.)) })
                .overflow_x_scroll().scrollbar_width(px(0.))
                .child(render_toolbar_controls(colors, state, i18n)));
        return div().relative().w_full().flex_none().px(px(8.)).py(px(3.))
            .flex().items_center().gap(px(4.))
            .when(!inline, |toolbar| toolbar.flex_col().items_start())
            .child(render_tabs(colors, state, i18n))
            .when(state.tab != DownloadTab::Game, |toolbar| toolbar.child(control_strip))
            .child(crate::ui::onboarding::anchor::observe(
                crate::ui::onboarding::state::OnboardingAnchor::DownloadToolbar,
            ));
    }
    #[cfg(not(target_os = "android"))]
    let search = div()
        .relative()
        .w(px(SEARCH_WIDTH))
        .flex_none()
        .h(px(CONTROL_HEIGHT))
        .child(render_toolbar_search(colors, state, i18n));
    #[cfg(all(test, not(target_os = "android")))]
    let search = search.child(tests::observe_geometry(true));

    #[cfg(not(target_os = "android"))]
    return div()
        .relative()
        .w_full()
        .flex_none()
        .px(px(20.))
        .py(px(8.))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(CONTROL_GAP))
        .child(render_tabs(colors, state, i18n))
        .child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .gap(px(CONTROL_GAP))
                .min_w(px(TOOLBAR_CONTROLS_MIN_WIDTH))
                .child(search)
                .child(render_toolbar_controls(colors, state, i18n)),
        )
        .child(crate::ui::onboarding::anchor::observe(
            crate::ui::onboarding::state::OnboardingAnchor::DownloadToolbar,
        ));
}

fn render_toolbar_search(
    colors: &ThemeColors,
    state: &DownloadPageState,
    _i18n: &I18n,
) -> AnyElement {
    let placeholder = match state.tab {
        DownloadTab::Game => t!("DownloadPage.search_game"),
        DownloadTab::ResourcePack => t!("DownloadPage.search_resource"),
        DownloadTab::Mod => t!("DownloadPage.search_mods"),
        DownloadTab::Plugin => t!("DownloadPage.search_plugins"),
    };

    let shell_background = Hsla {
        a: 0.84,
        ..colors.settings_field_bg
    };
    let shell_border = Hsla {
        a: 0.24,
        ..colors.border
    };

    if let Some(input_state) = state.search_input.as_ref() {
        div()
            .id("download-search-input-wrapper")
            .w_full()
            .h(px(CONTROL_HEIGHT))
            .flex()
            .items_center()
            .child(
                Input::new(input_state)
                    .shadowed(!cfg!(target_os = "android"))
                    .cleanable(true)
                    .prefix(themed_icon(
                        lucide_gpui::icon!(search),
                        16.0,
                        colors.text_secondary,
                    ))
                    .flex_1()
                    .min_w(px(0.))
                    .h(px(CONTROL_HEIGHT))
                    .with_size(crate::ui::components::input::InputSize::Medium),
            )
            .into_any_element()
    } else {
        div()
            .id("download-search-placeholder-wrapper")
            .w_full()
            .h(px(CONTROL_HEIGHT))
            .px(px(8.))
            .rounded(px(crate::ui::theme::tokens::radius::MD))
            .bg(shell_background)
            .border_1()
            .border_color(shell_border)
            .flex()
            .items_center()
            .gap(px(8.))
            .child(themed_icon(
                lucide_gpui::icon!(search),
                16.0,
                colors.text_secondary,
            ))
            .child(
                div()
                    .text_size(px(14.))
                    .text_color(colors.text_muted)
                    .child(placeholder),
            )
            .into_any_element()
    }
}

fn render_tabs(colors: &ThemeColors, state: &DownloadPageState, i18n: &I18n) -> Div {
    let active = state.tab;
    let from = state.tab_anim_from;
    let transition_seq = state.tab_anim_seq;

    let item_width = |tab| match tab {
        DownloadTab::Plugin if i18n.locale().code() == "ja-JP" => 93.0,
        _ => 79.0,
    };
    let offset_before = |tab: DownloadTab| {
        [
            DownloadTab::Game,
            DownloadTab::ResourcePack,
            DownloadTab::Mod,
            DownloadTab::Plugin,
        ]
        .into_iter()
        .take(tab.index())
        .map(|tab| item_width(tab) + TAB_GAP)
        .sum::<f32>()
    };
    let from_x = offset_before(from);
    let to_x = offset_before(active);

    let tab = |id: &'static str,
               icon_path: &'static str,
               label: SharedString,
               tab: DownloadTab,
               active: DownloadTab| {
        let is_active = tab == active;
        let placeholder = match tab {
            DownloadTab::Game => t!("DownloadPage.search_game"),
            DownloadTab::ResourcePack => t!("DownloadPage.search_resource"),
            DownloadTab::Mod => t!("DownloadPage.search_mods"),
            DownloadTab::Plugin => t!("DownloadPage.search_plugins"),
        };
        let fg = if is_active {
            colors.text_primary
        } else {
            Hsla {
                a: 0.65,
                ..colors.text_primary
            }
        };

        div()
            .id(id)
            .w(px(item_width(tab)))
            .h(px(TAB_HEIGHT))
            .rounded(px(crate::ui::theme::tokens::radius::SM))
            .cursor_pointer()
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .child(svg().path(icon_path).size(px(16.)).text_color(fg))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(if is_active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(fg)
                    .child(label),
            )
            .hover(move |s| {
                if is_active {
                    s
                } else {
                    s.bg(Hsla {
                        a: 0.08,
                        ..colors.text_primary
                    })
                }
            })
            .active(|s| s.scale(0.96))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.update_global(|s: &mut DownloadPageState, cx| {
                    if s.tab != tab {
                        s.tab_anim_from = s.tab;
                        s.tab_anim_seq = s.tab_anim_seq.wrapping_add(1);
                    }
                    s.tab = tab;

                    if let Some(ref search_input) = s.search_input {
                        let _ = search_input.update(cx, |st, cx| {
                            st.set_placeholder(placeholder.clone(), cx);
                        });
                    }

                    match tab {
                        DownloadTab::Game => {
                            s.game_rows_scroll.set_offset(point(px(0.), px(0.)));
                        }
                        DownloadTab::ResourcePack => {
                            s.curseforge_results_scroll
                                .set_offset(point(px(0.), px(0.)));
                            s.curseforge_sidebar_scroll
                                .set_offset(point(px(0.), px(0.)));
                        }
                        DownloadTab::Mod => {}
                        DownloadTab::Plugin => s.page_index = 0,
                    }
                });

                // Never start I/O or invalidate a large catalog inside the pointer dispatch that
                // starts the transition. Let the first visual frame land, then kick the work.
                window.on_next_frame(move |_window, cx| match tab {
                    DownloadTab::Game if !cfg!(target_os = "android") => {
                        cx.update_global(|s: &mut DownloadPageState, _cx| {
                            if !s.loaded && !s.loading {
                                s.force_refresh_next = true;
                            }
                        });
                    }
                    DownloadTab::Game => {
                        #[cfg(target_os = "android")]
                        crate::ui::views::manage::android_packages::refresh(cx);
                    }
                    DownloadTab::ResourcePack => {
                        cx.update_global(|s: &mut DownloadPageState, _cx| {
                            if !s.curseforge_loaded && !s.curseforge_loading {
                                s.curseforge_invalidate_seq =
                                    s.curseforge_invalidate_seq.wrapping_add(1);
                            }
                        });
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
                });
            })
    };

    // The indicator is laid out at its destination. Nova owns the temporary translation,
    // so switching tabs no longer turns DownloadPageView into a per-frame layout/render target.
    let indicator = div()
        .absolute()
        .left(px(to_x + TAB_INSET))
        .top(px(TAB_INSET))
        .w(px(item_width(active)))
        .h(px(TAB_HEIGHT))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .border_1()
        .border_color(Hsla {
            a: 0.20,
            ..colors.accent
        })
        .bg(Hsla {
            a: 0.14,
            ..colors.accent
        });
    let offset =
        if transition_seq != 0 && from != active && !crate::core::ui_prefs::reduced_motion() {
            from_x - to_x
        } else {
            0.0
        };
    let indicator = if offset == 0.0 {
        indicator
            .with_visual_animation(
                "download-tab-indicator",
                settled_animation().with_translation(Point::default(), Point::default()),
            )
            .expect("indicator uses a visual translation")
    } else {
        let spring = apple_spring(0.30, 0.82);
        indicator.with_animation_group(
            "download-tab-indicator",
            AnimationGroup::horizontal_edges(px(offset), px(0.0), spring, spring),
        )
    };

    div()
        .relative()
        .flex_none()
        .h(px(CONTROL_HEIGHT))
        .flex()
        .items_center()
        .bg(Hsla {
            a: if colors.bg.l < 0.5 { 0.65 } else { 0.85 },
            ..colors.settings_card_bg
        })
        .p(px(TAB_INSET))
        .gap(px(TAB_GAP))
        .rounded(px(crate::ui::theme::tokens::radius::MD))
        .border_1()
        .border_color(Hsla {
            a: 0.08,
            ..colors.border
        })
        .child(indicator)
        .child(tab(
            "download-tab-game",
            lucide_gpui::icon!(box),
            t!("DownloadPage.tab_game"),
            DownloadTab::Game,
            active,
        ))
        .child(tab(
            "download-tab-resource",
            lucide_gpui::icon!(package),
            t!("DownloadPage.tab_resource"),
            DownloadTab::ResourcePack,
            active,
        ))
        .child(tab(
            "download-tab-mod",
            lucide_gpui::icon!(layers),
            t!("DownloadPage.tab_mods"),
            DownloadTab::Mod,
            active,
        ))
        .child(tab(
            "download-tab-plugin",
            lucide_gpui::icon!(plug),
            t!("DownloadPage.tab_plugins"),
            DownloadTab::Plugin,
            active,
        ))
        .child(crate::ui::onboarding::anchor::observe(
            crate::ui::onboarding::state::OnboardingAnchor::DownloadTabs,
        ))
}

fn render_toolbar_controls(colors: &ThemeColors, state: &DownloadPageState, _i18n: &I18n) -> Div {
    let tab = state.tab;
    let refresh_disabled = match tab {
        DownloadTab::Game => state.loading || state.force_refresh_next,
        DownloadTab::ResourcePack => {
            state.curseforge_invalidate_task.is_some()
                || state.curseforge_search_commit_task.is_some()
                || state.curseforge_loading
                || state.curseforge_results_loading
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
        DownloadTab::Plugin => state.plugin_catalog.loading,
    };

    let _icon_btn = |id: &'static str, icon_path: &'static str, disabled: bool| {
        IconButton::new(id, icon_path)
            .icon_size(16.0)
            .icon_color(colors.text_secondary)
            .w(px(CONTROL_HEIGHT))
            .h(px(CONTROL_HEIGHT))
            .rounded(px(crate::ui::theme::tokens::radius::MD))
            .bg(Hsla {
                a: 0.06,
                ..colors.text_secondary
            })
            .disabled(disabled)
            .into_any_element()
    };

    let channel_filter: AnyElement = if tab == DownloadTab::Game {
        let (label, selected_index) = match state.channel_filter {
            DownloadChannelFilter::All => (t!("common.all"), 0usize),
            DownloadChannelFilter::Release => (t!("common.release"), 1usize),
            DownloadChannelFilter::Beta => (t!("common.beta"), 2usize),
            DownloadChannelFilter::Preview => (t!("common.preview"), 3usize),
        };
        let options = vec![
            DropdownOption::from(t!("common.all")),
            DropdownOption::from(t!("common.release")),
            DropdownOption::from(t!("common.beta")),
            DropdownOption::from(t!("common.preview")),
        ];
        Dropdown::new(
            "download-channel-filter",
            colors,
            px(SECONDARY_FILTER_WIDTH),
            label,
            options,
            selected_index,
            true,
            move |ix, _window, cx| {
                let filter = match ix {
                    1 => DownloadChannelFilter::Release,
                    2 => DownloadChannelFilter::Beta,
                    3 => DownloadChannelFilter::Preview,
                    _ => DownloadChannelFilter::All,
                };
                cx.update_global(|s: &mut DownloadPageState, _cx| {
                    if s.channel_filter == filter {
                        return;
                    }
                    s.channel_filter = filter;
                    s.page_index = 0;
                    s.game_rows_scroll.set_offset(point(px(0.), px(0.)));
                });
            },
        )
        .with_height(px(CONTROL_HEIGHT))
        .rounded(px(crate::ui::theme::tokens::radius::MD))
        .into_any_element()
    } else {
        div().into_any_element()
    };

    let loader_filter: AnyElement = if tab == DownloadTab::Game {
        let (label, selected_index) = match state.loader_filter {
            DownloadLoaderFilter::All => (t!("common.all"), 0usize),
            DownloadLoaderFilter::Vanilla => (t!("DownloadPage.filter_vanilla"), 1usize),
            DownloadLoaderFilter::LeviLamina => (t!("DownloadPage.filter_levilamina"), 2usize),
        };
        Dropdown::new(
            "download-loader-filter",
            colors,
            px(PRIMARY_FILTER_WIDTH),
            label,
            vec![
                DropdownOption::from(t!("common.all")),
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
                    state.page_index = 0;
                    state.game_rows_scroll.set_offset(point(px(0.), px(0.)));
                });
            },
        )
        .with_height(px(CONTROL_HEIGHT))
        .rounded(px(crate::ui::theme::tokens::radius::MD))
        .into_any_element()
    } else {
        div().into_any_element()
    };

    let refresh = IconButton::new("download-refresh", lucide_gpui::icon!(refresh_cw))
        .icon_color(colors.text_secondary)
        .w(px(CONTROL_HEIGHT))
        .h(px(CONTROL_HEIGHT))
        .rounded(px(crate::ui::theme::tokens::radius::MD))
        .spinning(refresh_disabled)
        .disabled(refresh_disabled)
        .on_click(|_ev, window, cx: &mut App| {
            let refreshed_tab = cx.read_global(|s: &DownloadPageState, _cx| s.tab);
            if refreshed_tab == DownloadTab::Plugin {
                super::plugins::load(cx, true);
                return;
            }
            if refreshed_tab == DownloadTab::Mod {
                crate::core::levilamina::support::clear_cache();
                let native_source = cx.read_global(|state: &DownloadPageState, _cx| {
                    state.levilauncher_selected_loader == "native"
                });
                if native_source {
                    crate::core::native_mods::clear_cache();
                } else {
                    crate::core::levilamina::clear_cache();
                }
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
                    crate::ui::views::download::curseforge::schedule_invalidation(
                        s, cx,
                    );
                    s.curseforge_loaded = false;
                    s.curseforge_loading = false;
                    s.curseforge_error = None;
                    // Metadata is replaced only on a successful refresh.
                    s.curseforge_page_index = 0;
                    s.curseforge_last_query_key = SharedString::from("");
                    s.curseforge_results_error = None;
                    s.curseforge_results_loading = true;
                    // The results commit owns the scroll reset.
                }
                DownloadTab::Mod => {
                    if s.levilauncher_selected_loader == "native" {
                        s.native_mods_loaded = false;
                        s.native_mods_loading = false;
                        s.native_mods_error = None;
                        s.native_mods.clear();
                    } else {
                        s.levilauncher_loaded = false;
                        s.levilauncher_loading = false;
                        s.levilauncher_error = None;
                        s.levilauncher_all_mods.clear();
                    }
                    s.levilauncher_page_index = 0;
                    s.levilauncher_scroll.set_offset(point(px(0.), px(0.)));
                }
            });
            if refreshed_tab == DownloadTab::Mod {
                window.on_next_frame(|_window, cx| {
                    super::ensure_levilamina_support_loaded(cx);
                    let native_source = cx.read_global(|state: &DownloadPageState, _cx| {
                        state.levilauncher_selected_loader == "native"
                    });
                    if native_source {
                        super::ensure_native_mods_loaded(cx);
                    } else {
                        super::ensure_levilauncher_loaded(cx);
                    }
                });
            }
        })
        .into_any_element();

    let mut row = div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .items_center()
        .gap(px(CONTROL_GAP));
    let mut actions = div()
        .relative()
        .ml_auto()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(CONTROL_GAP));

    match tab {
        DownloadTab::Plugin => {}
        DownloadTab::Game => {
            row = row.child(loader_filter).child(channel_filter);
            actions = actions.child(
                    div()
                        .relative()
                        .w(px(CONTROL_HEIGHT))
                        .h(px(CONTROL_HEIGHT))
                        .child(
                            IconButton::new("download-import", lucide_gpui::icon!(upload))
                                .icon_size(16.0)
                                .icon_color(colors.text_secondary)
                                .w(px(CONTROL_HEIGHT))
                                .h(px(CONTROL_HEIGHT))
                                .rounded(px(crate::ui::theme::tokens::radius::MD))
                                .on_click(|_, window, cx| {
                                    super::version_import::pick_and_import_local_version(
                                        window, cx,
                                    );
                                }),
                        )
                        .child(crate::ui::onboarding::anchor::observe(
                            crate::ui::onboarding::state::OnboardingAnchor::DownloadImport,
                        )),
                );
        }
        DownloadTab::ResourcePack => {
            let enabled = state.curseforge_loaded || !state.curseforge_versions.is_empty();

            let mut version_options: Vec<DropdownOption> =
                Vec::with_capacity(1 + state.curseforge_versions.len());
            version_options.push(DropdownOption::from(t!("common.all_versions")));
            for v in &state.curseforge_versions {
                version_options.push(DropdownOption::from(v.clone()));
            }

            let version_label = if !enabled {
                t!("common.loading")
            } else if state.curseforge_selected_game_version.trim().is_empty() {
                t!("common.all_versions")
            } else {
                state.curseforge_selected_game_version.clone()
            };

            let selected_version_index = if state.curseforge_selected_game_version.trim().is_empty()
            {
                0usize
            } else {
                state
                    .curseforge_versions
                    .iter()
                    .position(|v| v.as_ref() == state.curseforge_selected_game_version.as_ref())
                    .map(|ix| ix + 1)
                    .unwrap_or(0)
            };

            let version_select = Dropdown::new(
                "download-cf-version",
                colors,
                px(RESOURCE_VERSION_WIDTH),
                version_label,
                version_options,
                selected_version_index,
                enabled,
                move |ix, _window, cx| {
                    let version = if ix == 0 {
                        SharedString::from("")
                    } else {
                        cx.read_global(|s: &DownloadPageState, _cx| {
                            s.curseforge_versions
                                .get(ix.saturating_sub(1))
                                .cloned()
                                .unwrap_or_else(|| SharedString::from(""))
                        })
                    };
                    cx.update_global(|s: &mut DownloadPageState, cx| {
                        crate::ui::views::download::curseforge::apply_query_change(
                            s,
                            cx,
                            |s| {
                                if s.curseforge_selected_game_version.as_ref() == version.as_ref() {
                                    return false;
                                }
                                s.curseforge_selected_game_version = version;
                                s.curseforge_page_index = 0;
                                true
                            },
                        );
                    });
                    crate::ui::views::download::curseforge::ensure_results_loaded(cx);
                },
            )
            .with_height(px(CONTROL_HEIGHT))
            .rounded(px(crate::ui::theme::tokens::radius::MD))
            .into_any_element();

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

            let sort_select = Dropdown::new(
                "download-cf-sort",
                colors,
                px(RESOURCE_SORT_WIDTH),
                if enabled {
                    sort_label
                } else {
                    t!("common.loading")
                },
                sort_options,
                sort_selected_index,
                enabled,
                move |ix, _window, cx| {
                    let sort_field = match ix {
                        1 => 2,
                        2 => 3,
                        3 => 4,
                        4 => 6,
                        _ => 1,
                    };
                    cx.update_global(|s: &mut DownloadPageState, cx| {
                        crate::ui::views::download::curseforge::apply_query_change(
                            s,
                            cx,
                            |s| {
                                if s.curseforge_sort_field == sort_field {
                                    return false;
                                }
                                s.curseforge_sort_field = sort_field;
                                s.curseforge_page_index = 0;
                                true
                            },
                        );
                    });
                    crate::ui::views::download::curseforge::ensure_results_loaded(cx);
                },
            )
            .with_height(px(CONTROL_HEIGHT))
            .rounded(px(crate::ui::theme::tokens::radius::MD))
            .into_any_element();

            row = row.child(version_select).child(sort_select);
        }
        DownloadTab::Mod => {
            let native_source = state.levilauncher_selected_loader == "native";
            let catalog_loaded = if native_source {
                state.native_mods_loaded
            } else {
                state.levilauncher_loaded
            };
            let source_enabled = state.levilauncher_loaders.len() > 1;
            let all_label = t!("common.all");

            // 1. 来源选择下拉框 (Source Dropdown: "全部", "LeviLamina", "原生")
            let mut loader_type_options = Vec::with_capacity(state.levilauncher_loaders.len());
            for loader_name in &state.levilauncher_loaders {
                loader_type_options.push(DropdownOption::from(if loader_name == "native" {
                    t!("DownloadPage.filter_native")
                } else {
                    loader_name.clone()
                }));
            }

            let loader_type_label = if native_source {
                t!("DownloadPage.filter_native")
            } else if state.levilauncher_selected_loader.trim().is_empty() {
                t!("common.all")
            } else {
                state.levilauncher_selected_loader.clone()
            };

            let selected_loader_type_index = state
                .levilauncher_loaders
                .iter()
                .position(|l| l.as_ref() == state.levilauncher_selected_loader.as_ref())
                .unwrap_or(0);

            let loader_type_select = Dropdown::new(
                "download-mod-source",
                colors,
                px(PRIMARY_FILTER_WIDTH),
                loader_type_label,
                loader_type_options,
                selected_loader_type_index,
                source_enabled,
                move |ix, window, cx| {
                    let chosen_loader = cx.read_global(|s: &DownloadPageState, _cx| {
                        s.levilauncher_loaders
                            .get(ix)
                            .cloned()
                            .unwrap_or_else(|| all_label.clone())
                    });
                    let changed = cx.update_global(|s: &mut DownloadPageState, _cx| {
                        if s.levilauncher_selected_loader == chosen_loader {
                            return false;
                        }
                        s.levilauncher_selected_loader = chosen_loader.clone();
                        s.levilauncher_page_index = 0;
                        s.levilauncher_scroll.set_offset(point(px(0.), px(0.)));
                        true
                    });
                    if changed {
                        window.on_next_frame(move |_window, cx| {
                            super::ensure_levilamina_support_loaded(cx);
                            if chosen_loader == "native" {
                                super::ensure_native_mods_loaded(cx);
                            } else {
                                super::ensure_levilauncher_loaded(cx);
                            }
                        });
                    }
                },
            )
            .with_height(px(CONTROL_HEIGHT))
            .rounded(px(crate::ui::theme::tokens::radius::MD))
            .into_any_element();

            // 2. 加载器版本选择下拉框 (Loader Version Dropdown)
            let mut ver_options = Vec::with_capacity(1 + state.levilauncher_loader_versions.len());
            ver_options.push(DropdownOption::from(t!("common.all_versions")));
            for v in &state.levilauncher_loader_versions {
                ver_options.push(DropdownOption::from(v.clone()));
            }

            let ver_label = if native_source {
                t!("common.all_versions")
            } else if !catalog_loaded && state.levilauncher_loading {
                t!("common.loading")
            } else if state.levilauncher_selected_loader_version.trim().is_empty() {
                t!("common.all_versions")
            } else {
                state.levilauncher_selected_loader_version.clone()
            };
            let all_versions_label = t!("common.all_versions");

            let selected_ver_index = if state.levilauncher_selected_loader_version.trim().is_empty()
                || state.levilauncher_selected_loader_version == "全部版本"
            {
                0usize
            } else {
                state
                    .levilauncher_loader_versions
                    .iter()
                    .position(|v| v.as_ref() == state.levilauncher_selected_loader_version.as_ref())
                    .map(|ix| ix + 1)
                    .unwrap_or(0)
            };

            let ver_select = Dropdown::new(
                "download-levilauncher-version",
                colors,
                px(SECONDARY_FILTER_WIDTH),
                ver_label,
                ver_options,
                selected_ver_index,
                catalog_loaded && !native_source,
                move |ix, _window, cx| {
                    let version = if ix == 0 {
                        all_versions_label.clone()
                    } else {
                        cx.read_global(|s: &DownloadPageState, _cx| {
                            s.levilauncher_loader_versions
                                .get(ix.saturating_sub(1))
                                .cloned()
                                .unwrap_or_else(|| all_versions_label.clone())
                        })
                    };
                    cx.update_global(|s: &mut DownloadPageState, _cx| {
                        if s.levilauncher_selected_loader_version == version {
                            return;
                        }
                        s.levilauncher_selected_loader_version = version;
                        s.levilauncher_page_index = 0;
                        s.levilauncher_scroll.set_offset(point(px(0.), px(0.)));
                    });
                },
            )
            .with_height(px(CONTROL_HEIGHT))
            .rounded(px(crate::ui::theme::tokens::radius::MD))
            .into_any_element();

            row = row.child(loader_type_select).child(ver_select);
        }
    }

    let actions = actions.child(refresh);
    #[cfg(test)]
    let actions = actions.child(tests::observe_geometry(false));
    row.child(actions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::components::dropdown::DropdownOverlayState;
    use crate::ui::components::page_shell::PAGE_INSET_X;
    use crate::ui::onboarding::state::{OnboardingAnchor, OnboardingScene, OnboardingTourState};
    use crate::ui::theme::LightColors;

    #[derive(Default)]
    struct ToolbarGeometry {
        search: Option<Bounds<Pixels>>,
        actions: Option<Bounds<Pixels>>,
    }

    impl Global for ToolbarGeometry {}

    // Test-only bounds observations: no additional production observers.
    pub(super) fn observe_geometry(search: bool) -> BoundsObserver {
        bounds_observer(move |bounds, _window, cx| {
            let Some(geometry) = cx.try_global::<ToolbarGeometry>() else {
                return;
            };
            let previous = if search { geometry.search } else { geometry.actions };
            if previous != Some(bounds) {
                let geometry = cx.global_mut::<ToolbarGeometry>();
                if search {
                    geometry.search = Some(bounds);
                } else {
                    geometry.actions = Some(bounds);
                }
            }
        })
        .absolute()
        .inset_0()
    }

    struct ToolbarProbe(DownloadPageState);

    impl Render for ToolbarProbe {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().px(PAGE_INSET_X).child(render_toolbar(
                &LightColors::theme(),
                &self.0,
                cx.global::<I18n>(),
            ))
        }
    }

    #[gpui::test]
    fn tab_switch_preserves_toolbar_search_and_refresh_geometry(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(DropdownOverlayState::default());
            cx.set_global(ToolbarGeometry::default());
            let mut tour = OnboardingTourState::default();
            tour.visible = true;
            tour.scene = OnboardingScene::DownloadNavigation;
            cx.set_global(tour);
        });
        let (probe, visual) = cx.add_window_view(|_, _| ToolbarProbe(DownloadPageState::default()));
        for (width, height) in [(972., 62.), (760., 112.), (1200., 62.)] {
            visual.simulate_resize(size(px(width), px(560.)));
            let mut reference = None;
            for tab in [DownloadTab::Game, DownloadTab::Mod, DownloadTab::ResourcePack, DownloadTab::Plugin, DownloadTab::Game] {
                probe.update(visual, |probe, cx| {
                    probe.0.tab = tab;
                    cx.notify();
                });
                visual.update(|_, cx| {
                    let tour = cx.global::<OnboardingTourState>();
                    let toolbar = tour.anchor(OnboardingAnchor::DownloadToolbar).unwrap();
                    let tabs = tour.anchor(OnboardingAnchor::DownloadTabs).unwrap();
                    let geometry = cx.global::<ToolbarGeometry>();
                    let search = geometry.search.unwrap();
                    let actions = geometry.actions.unwrap();
                    assert_eq!(toolbar.size.height, px(height), "{tab:?} at {width}px");
                    assert_eq!(tabs.size.height, px(CONTROL_HEIGHT - 2.));
                    assert_eq!(search.size.width, px(SEARCH_WIDTH));
                    // Refresh is the last fixed-width child of actions. The
                    // action group's left edge may move when Import is present.
                    let refresh_right = actions.origin.x + actions.size.width;
                    let current = (toolbar, tabs, search, refresh_right, actions.origin.y);
                    if let Some(expected) = reference {
                        assert_eq!(current, expected, "{tab:?} at {width}px");
                    } else {
                        reference = Some(current);
                    }
                });
            }
        }
    }
}
