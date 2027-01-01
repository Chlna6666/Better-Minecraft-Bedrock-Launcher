use crate::plugins::runtime::PluginRegistry;
use crate::ui::components::button::Button;
use crate::ui::components::modal;
use crate::ui::navigation::{AppRoute, RouteTarget};
use crate::ui::state::i18n::I18n;
use crate::ui::state::theme::ThemeState;
use crate::ui::state::update::UpdateState;
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::{SettingsPageState, SettingsTab};
use gpui::*;
use std::rc::Rc;
use std::sync::Arc;

mod about;
mod common;
pub(crate) mod bloader_preference;
pub(crate) use common::{commit_background_preview, persist_download_api_key};

pub(crate) fn open_installed_plugin(cx: &mut App, id: SharedString) {
    crate::ui::navigation::set_route(cx, crate::ui::navigation::AppRoute::Settings);
    tabs::select_page(state::SettingsTab::Plugins, cx);
    plugins::set_detail(Some(id), cx);
}

mod content;
mod customization;
mod game;
mod game_directories;
mod launcher;
pub(crate) use launcher::{apply_onboarding_language, onboarding_language_code, toggle_usage_stats};
mod layout;
mod overview;
mod page_scroll;
mod plugins;
mod preview;
#[cfg(target_os = "linux")]
mod proton_gdk;
mod rows;
pub mod state;
mod storage;
mod tabs;
pub(crate) use tabs::select_page;

pub(crate) fn open_download_preferences(cx: &mut App) {
    tabs::select_page(SettingsTab::Launcher, cx);
    launcher::open_panel(state::LauncherPanel::Downloads, cx);
    crate::ui::navigation::navigate_to(cx, crate::ui::navigation::AppRoute::Settings);
}

pub(crate) fn open_cloud_storage(cx: &mut App) {
    tabs::select_page(SettingsTab::CloudStorage, cx);
    crate::ui::navigation::navigate_to(cx, AppRoute::Settings);
}

pub(crate) fn open_log_settings(cx: &mut App) {
    tabs::select_page(SettingsTab::Launcher, cx);
    launcher::open_panel(state::LauncherPanel::Logs, cx);
    crate::ui::navigation::navigate_to(cx, AppRoute::Settings);
}

pub(crate) fn open_diagnostics_logs(cx: &mut App) {
    launcher::open_panel(state::LauncherPanel::Logs, cx);
}

pub(crate) fn open_diagnostics_network(cx: &mut App) {
    launcher::connectivity::open_panel(cx);
}

pub(crate) fn open_diagnostics_game_history(cx: &mut App) {
    game::open_crash_history(cx);
}

pub(crate) fn close_diagnostics_tools(cx: &mut App) {
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        use crate::ui::views::tools::emulation;
        emulation::close(emulation::INSTANCE_SCOPE, cx);
        emulation::close(emulation::HOST_SCOPE, cx);
    }
    #[cfg(target_os = "windows")]
    cx.update_global(|s: &mut crate::ui::state::diagnostics::DiagnosticsState, _| {
        s.tools_preflight = None;
    });
    cx.update_global(|s: &mut SettingsPageState, _| {
        s.launcher_panel = None;
        s.launcher_connectivity_open = false;
    });
}

pub(crate) fn render_diagnostics_tools_overlay(
    colors: &ThemeColors, width: Pixels, height: Pixels, cx: &App,
) -> Option<AnyElement> {
    launcher::render_launcher_overlay(
        colors, width, height, cx.global::<I18n>(), cx.global::<SettingsPageState>(),
    )
}

pub struct SettingsPageView {
    _subscriptions: Vec<Subscription>,
    content_view: Entity<SettingsContentView>,
    back_target: RouteTarget,
    last_tab: SettingsTab,
    last_credits: bool,
    last_preview_project: bool,
    last_plugin_detail: bool,
    last_preview_fixture_page: bool,
    last_content_window_size: Option<(Pixels, Pixels)>,
    active: bool,
    background_prepare_scheduled: bool,
    prepared_tab: Option<SettingsTab>,
}

impl SettingsPageView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state = cx.global::<SettingsPageState>();
        let last_tab = state.tab;
        let last_credits = last_tab == SettingsTab::About && state.credits;
        let last_plugin_detail = last_tab == SettingsTab::Plugins && state.selected_plugin_id.is_some();
        let last_preview_fixture_page = state.preview_page.is_some();
        let content_view = cx.new(SettingsContentView::new);
        let subscriptions = vec![
            cx.observe(&content_view, |this, content, cx| {
                let active_project = content.read(cx).gallery.project_is_open();
                if this.last_preview_project != active_project {
                    this.last_preview_project = active_project;
                    if this.active && this.last_tab == SettingsTab::Preview {
                        cx.notify();
                    }
                }
            }),
            cx.observe_global::<SettingsPageState>(|this, cx| {
                let state = cx.global::<SettingsPageState>();
                let tab = state.tab;
                let credits = tab == SettingsTab::About && state.credits;
                let preview_fixture_page = state.preview_page.is_some();
                let plugin_detail = tab == SettingsTab::Plugins && state.selected_plugin_id.is_some();
                if this.last_tab != tab || this.last_credits != credits
                    || this.last_preview_fixture_page != preview_fixture_page
                    || this.last_plugin_detail != plugin_detail
                {
                    this.last_tab = tab;
                    this.last_credits = credits;
                    this.last_plugin_detail = plugin_detail;
                    this.last_preview_fixture_page = preview_fixture_page;
                    if this.active {
                        tracing::trace!(?tab, "settings shell notify source=tab");
                        cx.notify();
                    }
                }
            }),
            cx.observe_global::<ThemeState>(|this, cx| {
                if this.active {
                    cx.notify();
                }
            }),
            cx.observe_global::<I18n>(|this, cx| {
                if this.active {
                    cx.notify();
                }
            }),
        ];
        Self {
            _subscriptions: subscriptions,
            content_view,
            back_target: RouteTarget::Builtin(AppRoute::Home),
            last_tab,
            last_credits,
            last_preview_project: false,
            last_plugin_detail,
            last_preview_fixture_page,
            last_content_window_size: None,
            active: false,
            background_prepare_scheduled: false,
            prepared_tab: None,
        }
    }

    pub(crate) fn set_active(&mut self, active: bool, previous: Option<&RouteTarget>, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if !active {
            cx.update_global(|state: &mut SettingsPageState, _| {
                state.launcher_panel = None;
                state.plugin_uninstall_confirmation = None;
                state.plugin_list_actions_open = false;
                state.storage_cleanup_confirmation = None;
            });
        }
        self.content_view
            .update(cx, |content, cx| content.set_active(active, cx));
        if active {
            // Capture the entry route once; opening a subpage or evicting the
            // previous page on minimize must not change the overview's Back target.
            self.back_target = previous.cloned().unwrap_or(RouteTarget::Builtin(AppRoute::Home));
            if self.last_tab == SettingsTab::Storage {
                self.prepared_tab = None;
            }
            cx.notify();
        }
    }
}

// Only retain fields read by the corresponding tab's content tree. Other
// tabs remain conservative until their nested dependencies have been audited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsContentProjection {
    Game {
        launcher_display_mode: state::LauncherDisplayMode,
        fix_uwp_minimize: bool,
        keep_downloaded_packages: bool,
        modify_appx_manifest: bool,
        directory_revision: u64,
        scroll_id: usize,
    },
    Compatibility {
        fix_uwp_minimize: bool,
        modify_appx_manifest: bool,
        scroll_id: usize,
    },
    About {
        credits: bool,
        scroll_id: usize,
    },
    Conservative(SettingsTab),
}

impl SettingsContentProjection {
    fn from_state(state: &SettingsPageState) -> Self {
        match state.tab {
            SettingsTab::Game => Self::Game {
                launcher_display_mode: state.launcher_display_mode,
                fix_uwp_minimize: state.fix_uwp_minimize,
                keep_downloaded_packages: state.keep_downloaded_packages,
                modify_appx_manifest: state.modify_appx_manifest,
                directory_revision: state.directory_revision,
                scroll_id: state.page_scroll.id(state.scroll_scope()),
            },
            SettingsTab::Compatibility => Self::Compatibility {
                fix_uwp_minimize: state.fix_uwp_minimize,
                modify_appx_manifest: state.modify_appx_manifest,
                scroll_id: state.page_scroll.id(state.scroll_scope()),
            },
            // The About main content depends on UpdateState, ThemeState and I18n.
            // Sponsors/dependencies/agreement dialogs have a separate overlay View.
            SettingsTab::About => Self::About {
                credits: state.credits,
                scroll_id: state.page_scroll.id(state.scroll_scope()),
            },
            tab => Self::Conservative(tab),
        }
    }

    fn should_notify(self, next: Self) -> bool {
        self != next || matches!(next, Self::Conservative(_))
    }
}

struct SettingsContentView {
    _subscriptions: Vec<Subscription>,
    gallery: preview::Gallery,
    last_preview_entry: Option<usize>,
    cloud_storage: Option<Entity<crate::ui::window::cloud_saves::StorageSettings>>,
    last_update_checking: bool,
    last_projection: SettingsContentProjection,
    active: bool,
}

impl SettingsContentView {
    fn new(cx: &mut Context<Self>) -> Self {
        let last_update_checking = cx.global::<UpdateState>().checking;
        let last_projection =
            SettingsContentProjection::from_state(cx.global::<SettingsPageState>());
        let subscriptions = vec![
            cx.observe_global::<SettingsPageState>(|this, cx| {
                if !this.active {
                    return;
                }
                let state = cx.global::<SettingsPageState>();
                this.sync_preview_entry(state);
                let next = SettingsContentProjection::from_state(state);
                let changed = this.last_projection.should_notify(next);
                this.last_projection = next;
                if changed {
                    tracing::trace!(?next, "settings content notify source=tab-projection");
                    cx.notify();
                }
            }),
            cx.observe_global::<ThemeState>(|this, cx| {
                if this.active {
                    cx.notify();
                }
            }),
            cx.observe_global::<I18n>(|this, cx| {
                if this.active {
                    cx.notify();
                }
            }),
            cx.observe_global::<crate::ui::state::bedrock_auth::BedrockAuthState>(|this, cx| {
                if this.active && cx.global::<SettingsPageState>().tab == SettingsTab::Overview {
                    cx.notify();
                }
            }),
            cx.observe_global::<UpdateState>(|this, cx| {
                let route = crate::ui::navigation::current_route(cx);
                let settings_state = cx.global::<SettingsPageState>();
                let update_state = cx.global::<UpdateState>();
                let checking_changed = this.last_update_checking != update_state.checking;
                this.last_update_checking = update_state.checking;
                if this.active
                    && route == crate::ui::navigation::AppRoute::Settings
                    && settings_state.tab == SettingsTab::About
                    && checking_changed
                {
                    cx.notify();
                }
            }),
            cx.observe_global::<crate::ui::state::local_versions::LocalVersionsState>(
                |this, cx| {
                    if this.active && cx.global::<SettingsPageState>().tab == SettingsTab::Storage {
                        storage::scan(cx);
                    }
                },
            ),
            cx.observe_global::<PluginRegistry>(|this, cx| {
                let route = crate::ui::navigation::current_route(cx);
                let tab = cx.global::<SettingsPageState>().tab;
                if this.active
                    && route == crate::ui::navigation::AppRoute::Settings
                    && tab == SettingsTab::Plugins
                {
                    cx.notify();
                }
            }),
        ];
        Self {
            _subscriptions: subscriptions,
            gallery: preview::Gallery::new(cx),
            last_preview_entry: None,
            cloud_storage: None,
            last_update_checking,
            last_projection,
            active: false,
        }
    }

    fn sync_preview_entry(&mut self, state: &SettingsPageState) {
        if state.tab == SettingsTab::Preview {
            let entry = state.page_scroll.id(page_scroll::Scope::Detail);
            if self.last_preview_entry != Some(entry) {
                self.gallery.reset_entry();
                self.last_preview_entry = Some(entry);
            }
        }
    }

    fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active != active {
            self.active = active;
            if active {
                let state = cx.global::<SettingsPageState>();
                self.sync_preview_entry(state);
                self.last_projection = SettingsContentProjection::from_state(state);
                cx.notify();
            }
        }
    }
}

impl Render for SettingsPageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.active && !self.background_prepare_scheduled {
            self.background_prepare_scheduled = true;
            window.on_next_frame(|_window, cx| {
                // Prepare plugin metadata after Settings has presented once.
                crate::plugins::runtime::ensure_manifest_index(cx);
            });
        }

        let active_tab = cx.global::<SettingsPageState>().tab;
        tracing::trace!(
            target: "bmcbl::ui::render_trace",
            component = "settings-shell",
            ?active_tab,
            "settings view render"
        );
        if self.active && self.prepared_tab != Some(active_tab) {
            self.prepared_tab = Some(active_tab);
            window.on_next_frame(move |_window, cx| match active_tab {
                SettingsTab::Launcher => tabs::refresh_gpu_adapters(cx),
                SettingsTab::Storage => storage::visit(cx),
                SettingsTab::Plugins => {}
                #[cfg(target_os = "linux")]
                SettingsTab::ProtonGdk => {
                    proton_gdk::ensure_runner_snapshot(cx);
                }
                SettingsTab::Overview | SettingsTab::Preview | SettingsTab::Game | SettingsTab::Compatibility | SettingsTab::Customization | SettingsTab::About | SettingsTab::CloudStorage => {}
            });
        }

        let theme = cx.global::<ThemeState>();
        let colors = theme.colors(window.animation_time());
        let window_size = window.bounds().size;
        let content_size = (window_size.width, window_size.height);
        if self.last_content_window_size != Some(content_size) {
            self.last_content_window_size = Some(content_size);
            self.content_view.update(cx, |_, cx| cx.notify());
        }
        if active_tab == SettingsTab::Preview
            && (self.last_preview_project || self.last_preview_fixture_page)
        {
            return crate::ui::components::page_shell::page_frame(self.content_view.clone());
        }
        let state = cx.global::<SettingsPageState>();
        let title = if active_tab == SettingsTab::Plugins && state.selected_plugin_id.is_some() {
            t!("PluginSettings.detail_title")
        } else {
            tabs::title(active_tab, state.credits)
        };
        layout::page(&colors, self.back_target.clone(), title, self.content_view.clone(), window.viewport_size().width)
    }
}

impl Render for SettingsContentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = window.animation_time();
        let theme = cx.global::<ThemeState>();
        let colors = theme.colors(now);
        let window_size = window.bounds().size;
        let active_tab = cx.global::<SettingsPageState>().tab;
        tracing::trace!(
            target: "bmcbl::ui::render_trace",
            component = "settings-content",
            ?active_tab,
            "settings view render"
        );
        let credits = active_tab == SettingsTab::About && cx.global::<SettingsPageState>().credits;
        let preview_fixture_page = active_tab == SettingsTab::Preview
            && cx.global::<SettingsPageState>().preview_page.is_some();
        let entrance = crate::ui::animation::section_entrance(
            window, "settings-section-slide", 3 * active_tab as usize + usize::from(credits)
                + usize::from(preview_fixture_page)
                + 2 * usize::from(active_tab == SettingsTab::Preview && self.gallery.project_is_open()),
            crate::ui::animation::SectionMotion {
                travel: 5., from_opacity: 0.62, duration: std::time::Duration::from_millis(215),
            },
        );
        let transition = |panel: AnyElement| {
            entrance(div().size_full().flex().flex_col().min_h(px(0.)).child(panel).into_any_element())
        };
        if active_tab == SettingsTab::CloudStorage {
            let pane = self.cloud_storage.get_or_insert_with(|| {
                cx.new(crate::ui::window::cloud_saves::StorageSettings::new)
            });
            return transition(pane.clone().into_any_element());
        }
        if active_tab == SettingsTab::Preview {
            return transition(self.render_preview(&colors, window_size.width, cx).into_any_element());
        }
        let render_engine = if active_tab == SettingsTab::About {
            about::render_engine_label(window)
        } else {
            SharedString::default()
        };
        let plugin_statuses = if active_tab == SettingsTab::Plugins {
            plugins::ensure_plugin_resources(window, cx)
        } else {
            Vec::new()
        };
        let system_font_names = if active_tab == SettingsTab::Customization {
            cx.text_system().font_names()
        } else {
            Arc::from(Vec::<String>::new())
        };
        let plugin_model = plugins::PluginSettingsModel::snapshot(
            cx,
            cx.global::<SettingsPageState>(),
            plugin_statuses,
            colors.bg.l < 0.5,
        );
        let panel = content::render_settings_content(
            &colors,
            window_size.width,
            render_engine,
            cx.global::<I18n>(),
            cx.global::<SettingsPageState>(),
            cx.try_global::<crate::ui::state::bedrock_auth::BedrockAuthState>().map(|state| &state.snapshot),
            &plugin_model,
            cx.global::<UpdateState>(),
            system_font_names.as_ref(),
            {
                let theme = cx.global::<ThemeState>();
                if theme.follow_system {
                    crate::config::settings::THEME_MODE_SYSTEM
                } else if theme.target_dark {
                    crate::config::settings::THEME_MODE_DARK
                } else {
                    crate::config::settings::THEME_MODE_LIGHT
                }
            },
        )
        .into_any_element();
        transition(panel)
    }
}

pub fn render_settings_overlay(
    colors: &ThemeColors,
    window_width: Pixels,
    window_height: Pixels,
    theme_factor: f32,
    accent_override: Option<Hsla>,
    i18n: &I18n,
    state: &SettingsPageState,
    agreement_document: Arc<crate::ui::components::markdown::Document>,
) -> Option<AnyElement> {
    if state.tab == SettingsTab::Preview && let Some(dialog) = state.preview_dialog {
        return Some(preview::overlay(
            colors, dialog, agreement_document, (window_width, window_height), state,
        ));
    }
    if state.tab == SettingsTab::Plugins && state.plugin_list_actions_open {
        return Some(plugins::render_plugin_list_actions(colors));
    }
    if state.tab == SettingsTab::Plugins && let Some(confirmation) = state.plugin_uninstall_confirmation.as_ref() {
        return Some(plugins::render_uninstall_confirmation(colors, i18n, confirmation));
    }
    if state.font_restart_confirm_open {
        return Some(render_font_restart_modal(colors, i18n));
    }

    if state.tab == SettingsTab::Customization && state.background_dialog_open {
        return Some(customization::render_background_dialog(colors, state));
    }

    if state.tab == SettingsTab::Customization && state.theme_color_picker_popup_open {
        return Some(customization::render_theme_color_popup(
            colors,
            state,
            window_height,
        ));
    }

    if matches!(state.tab, SettingsTab::Game | SettingsTab::Storage)
        && let Some(editor) = &state.directory_editor
    {
        return Some(game_directories::render_editor(colors, i18n, editor));
    }

    if state.tab == SettingsTab::Storage && state.storage_directories_open {
        return Some(game_directories::render_storage_library(colors));
    }
    if state.tab == SettingsTab::Storage && let Some(bytes) = state.storage_cleanup_confirmation {
        return Some(storage::confirm_cleanup(colors, i18n, bytes));
    }

    if state.tab == crate::ui::views::settings::state::SettingsTab::Launcher {
        if let Some(modal) =
            launcher::render_launcher_overlay(colors, window_width, window_height, i18n, state)
        {
            return Some(modal);
        }
    }

    if state.tab == crate::ui::views::settings::state::SettingsTab::About
        && state.about_sponsors_open
    {
        return Some(about::render_sponsors_modal(colors, i18n, state).into_any_element());
    }

    if state.tab == crate::ui::views::settings::state::SettingsTab::About
        && state.about_dependencies_open
    {
        return Some(
            about::render_dependencies_modal(colors, i18n, state, window_width, window_height)
                .into_any_element(),
        );
    }

    if state.tab == crate::ui::views::settings::state::SettingsTab::About
        && state.about_agreement_open
    {
        let title = t!("UserAgreement.title");
        return Some(
            crate::ui::overlays::user_agreement::render(
                agreement_document,
                window_width,
                window_height,
                theme_factor,
                accent_override,
                title,
                SharedString::from(""),
                state.about_agreement_scroll_handle.clone(),
                true,
                crate::ui::overlays::user_agreement::UserAgreementModalOptions::read_only(
                    std::rc::Rc::new(|cx: &mut App| {
                        cx.update_global(|state: &mut SettingsPageState, _cx| {
                            state.about_agreement_open = false;
                        });
                    }),
                ),
            )
            .into_any_element(),
        );
    }

    None
}

fn render_font_restart_modal(colors: &ThemeColors, _i18n: &I18n) -> AnyElement {
    let dismiss = Rc::new(|cx: &mut App| {
        cx.update_global(|state: &mut SettingsPageState, _cx| {
            state.close_font_restart_confirm();
        });
    });

    let cancel_dismiss = dismiss.clone();
    modal::dismissible_layer(
        div()
            .w(px(460.))
            .max_w(px(460.))
            .rounded(px(crate::ui::theme::tokens::radius::MD))
            .border_1()
            .border_color(Hsla {
                a: 0.18,
                ..colors.border
            })
            .shadow(vec![BoxShadow {
                color: Hsla {
                    a: 0.24,
                    ..rgb(0x000000).into()
                },
                blur_radius: px(34.),
                spread_radius: px(-8.),
                offset: point(px(0.), px(18.)),
            }])
            .flex()
            .flex_col()
            .m(px(16.))
            .min_w(px(0.))
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .p(px(24.))
                    .flex()
                    .items_start()
                    .gap(px(14.))
                    .child(
                        div()
                            .w(px(42.))
                            .h(px(42.))
                            .rounded(px(crate::ui::theme::tokens::radius::MD))
                            .bg(Hsla {
                                a: 0.14,
                                ..colors.accent
                            })
                            .border_1()
                            .border_color(Hsla {
                                a: 0.22,
                                ..colors.accent
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .line_height(px(16.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(colors.accent)
                                    .child("Aa"),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(colors.text_primary)
                                    .child(t!("CustomizationSettings.font_restart_title")),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .line_height(px(20.))
                                    .text_color(colors.text_secondary)
                                    .child(t!("CustomizationSettings.font_restart_desc")),
                            ),
                    ),
            )
            .child(
                div()
                    .px(px(24.))
                    .pb(px(24.))
                    .flex()
                    .justify_end()
                    .gap(px(10.))
                    .child(
                        Button::new("settings-font-restart-cancel")
                            .h(px(38.))
                            .px(px(16.))
                            .rounded(px(crate::ui::theme::tokens::radius::SM))
                            .border_1()
                            .border_color(Hsla {
                                a: 0.20,
                                ..colors.border
                            })
                            .bg(Hsla {
                                a: 0.08,
                                ..colors.text_secondary
                            })
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text_secondary)
                            .label(t!("CustomizationSettings.font_restart_later"))
                            .on_click(move |_event, _window, cx| {
                                cancel_dismiss(cx);
                            }),
                    )
                    .child(
                        Button::new("settings-font-restart-confirm")
                            .h(px(38.))
                            .px(px(16.))
                            .rounded(px(crate::ui::theme::tokens::radius::SM))
                            .border_0()
                            .bg(colors.accent)
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.btn_primary_text)
                            .label(t!("CustomizationSettings.font_restart_now"))
                            .on_click(|_event, _window, cx| {
                                cx.update_global(|state: &mut SettingsPageState, _cx| {
                                    state.close_font_restart_confirm();
                                });
                                cx.restart();
                            }),
                    ),
            ),
        colors.backdrop,
        dismiss,
        modal::DismissOptions::default(),
    )
    .into_any_element()
}

#[cfg(test)]
mod content_projection_tests {
    use super::{SettingsContentProjection, SettingsPageState, SettingsTab};

    #[test]
    fn game_tab_ignores_unrelated_settings() {
        let mut settings = SettingsPageState::default();
        settings.tab = SettingsTab::Game;
        let previous = SettingsContentProjection::from_state(&settings);
        settings.gpui_trace = !settings.gpui_trace;
        assert!(!previous.should_notify(SettingsContentProjection::from_state(&settings)));
        settings.fix_uwp_minimize = !settings.fix_uwp_minimize;
        assert!(previous.should_notify(SettingsContentProjection::from_state(&settings)));
    }

    #[test]
    fn compatibility_projection_tracks_only_its_controls_and_entry_identity() {
        let mut settings = SettingsPageState::default();
        settings.tab = SettingsTab::Compatibility;
        let before = SettingsContentProjection::from_state(&settings);
        settings.directory_revision += 1;
        settings.keep_downloaded_packages = !settings.keep_downloaded_packages;
        assert!(!before.should_notify(SettingsContentProjection::from_state(&settings)));
        settings.fix_uwp_minimize = !settings.fix_uwp_minimize;
        let changed = SettingsContentProjection::from_state(&settings);
        assert!(before.should_notify(changed));
        settings.page_scroll.reset(super::page_scroll::Scope::Detail);
        assert!(changed.should_notify(SettingsContentProjection::from_state(&settings)));
    }

    #[test]
    fn tab_transition_and_about_overlay_updates() {
        let mut settings = SettingsPageState::default();
        settings.tab = SettingsTab::Game;
        let before = SettingsContentProjection::from_state(&settings);
        settings.tab = SettingsTab::About;
        let about = SettingsContentProjection::from_state(&settings);
        assert!(before.should_notify(about));
        settings.about_sponsors_open = true;
        assert!(!about.should_notify(SettingsContentProjection::from_state(&settings)));
        settings.tab = SettingsTab::Launcher;
        let launcher = SettingsContentProjection::from_state(&settings);
        assert!(about.should_notify(launcher));
        assert!(launcher.should_notify(launcher));
    }
}


pub(crate) fn open_managed_download_folder(
    folder: std::path::PathBuf,
    create: bool,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        let dir = folder.clone();
        let ready = crate::tasks::runtime::blocking::run_io(move || {
            if create {
                std::fs::create_dir_all(&dir)
            } else if dir.is_dir() {
                Ok(())
            } else {
                Err(std::io::Error::from(std::io::ErrorKind::NotFound))
            }
        })
        .await;
        let result = match ready {
            Ok(Ok(())) => crate::utils::open_path::open(folder.to_string_lossy().into_owned()).await,
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(t!("CurseForge.download_folder_missing").to_string())
            }
            Ok(Err(error)) => Err(error.to_string()),
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = result {
            let _ = cx.update(|cx| {
                crate::ui::components::toast::error(cx, SharedString::from(error));
            });
        }
    })
    .detach();
}
