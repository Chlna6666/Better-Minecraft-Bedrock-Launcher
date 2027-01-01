use crate::ui::components::modal;
use crate::ui::components::toast;
use crate::ui::state::i18n::I18n;
use crate::ui::state::theme::ThemeState;
use crate::ui::theme::ThemeColors;
use crate::ui::views::download::state::{DownloadPageState, DownloadTab};
use gpui::*;
use std::rc::Rc;
use std::sync::Arc;
use tracing::warn;

pub(crate) mod catalog;
mod common;
pub(crate) mod curseforge;
mod game;
mod loading;
mod mod_install;
pub(in crate::ui::views) mod mod_install_dialog;
mod mods;
mod native;
pub(crate) mod page_jump;
pub(crate) mod plugins;
pub mod state;
mod toolbar;
pub(crate) use toolbar::select_tab;
mod version_import;

pub(crate) use game::open_content_install;

pub(crate) fn is_entity_released_error(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.to_string().contains("entity released"))
}

actions!(download_page, [PasteShare, CloseOverlay]);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-v", PasteShare, Some("Download")),
        KeyBinding::new("escape", CloseOverlay, Some("Download")),
    ]);
}

#[derive(Clone, PartialEq, Eq)]
struct GamePanelObserveSignature {
    loading: bool,
    force_refresh_next: bool,
    error: SharedString,
    version_count: usize,
    first_package_id: SharedString,
    last_package_id: SharedString,
    search_query: SharedString,
    channel_filter: state::DownloadChannelFilter,
    loader_filter: state::DownloadLoaderFilter,
    sort_by_date: bool,
    request: u64,
    page_index: usize,
    page_size: usize,
    local_file_count: usize,
    local_path_count: usize,
    operation_count: usize,
    task_snapshot_count: usize,
    task_snapshot_sequence: u64,
    levilamina_support_loaded: bool,
    levilamina_supported_game_count: usize,
}

fn build_game_panel_observe_signature(state: &DownloadPageState) -> GamePanelObserveSignature {
    GamePanelObserveSignature {
        loading: state.loading,
        force_refresh_next: state.force_refresh_next,
        error: state
            .error
            .clone()
            .unwrap_or_else(|| SharedString::from("")),
        version_count: state.versions.len(),
        first_package_id: state
            .versions
            .first()
            .map(|version| version.package_id.clone())
            .unwrap_or_else(|| SharedString::from("")),
        last_package_id: state
            .versions
            .last()
            .map(|version| version.package_id.clone())
            .unwrap_or_else(|| SharedString::from("")),
        search_query: state.search_query.clone(),
        channel_filter: state.channel_filter,
        loader_filter: state.loader_filter,
        sort_by_date: state.sort_by_date,
        request: state.versions_revision,
        page_index: state.page_index,
        page_size: state.page_size,
        local_file_count: state.local_files.len(),
        local_path_count: state.local_path_by_package.len(),
        operation_count: state.operations_by_package.len(),
        task_snapshot_count: state.task_snapshots.len(),
        task_snapshot_sequence: state
            .task_snapshots
            .values()
            .map(|snapshot| snapshot.sequence)
            .max()
            .unwrap_or_default(),
        levilamina_support_loaded: state.levilamina_support_loaded,
        levilamina_supported_game_count: state.levilamina_support.versions.len(),
    }
}

type ModPanelObserveSignature = (
    bool,
    bool,
    bool,
    usize,
    SharedString,
    SharedString,
    SharedString,
    (usize, usize),
    bool,
    SharedString,
    (
        Option<String>,
        (
            u64,
            state::ModSort,
            bool,
            u64,
            u32,
            state::ModDetailState,
            bool,
            bool,
            state::ResourceViewMode,
        ),
        Option<(u64, u8, Option<SharedString>)>,
        (SharedString, bool, bool, usize, SharedString),
        (
            bool,
            bool,
            bool,
            usize,
            Option<(String, bool)>,
            bool,
            SharedString,
            SharedString,
            bool,
            SharedString,
        ),
    ),
);

fn build_mod_panel_observe_signature(state: &DownloadPageState) -> ModPanelObserveSignature {
    (
        state.levilauncher_loaded,
        state.levilauncher_loading,
        state.levilauncher_error.is_some(),
        state.levilauncher_all_mods.len(),
        state.search_query.clone(),
        state.levilauncher_selected_loader.clone(),
        state.levilauncher_selected_loader_version.clone(),
        (state.levilauncher_page_index, state.levilauncher_page_size),
        state.levilauncher_modal_open,
        state.levilauncher_selected_version.clone(),
        (
            state
                .levilauncher_selected_mod
                .as_ref()
                .map(|m| m.package_id.clone()),
            (
                state.levilauncher_catalog_revision,
                state.levilauncher_sort,
                state.levilauncher_sort_descending,
                state.levilauncher_min_downloads,
                state.levilauncher_min_stars,
                state.levilauncher_detail_state,
                state.levilauncher_targets_started,
                state.mod_catalog_filters_open,
                state.catalog_view_modes[DownloadTab::Mod.index()],
            ),
            mods::project_open(state).then(|| (
                state.levilauncher_readme_request,
                state.levilauncher_readme.phase(),
                state.levilauncher_readme_file.clone(),
            )),
            (
                state
                    .levilauncher_install_target_path
                    .clone()
                    .unwrap_or_else(|| SharedString::from("")),
                state.levilauncher_install_busy,
                state.levilauncher_install_targets_loading,
                state.levilauncher_install_targets.len(),
                state
                    .levilauncher_install_error
                    .clone()
                    .unwrap_or_else(|| SharedString::from("")),
            ),
            (
                state.native_mods_loaded,
                state.native_mods_loading,
                state.native_mods_error.is_some(),
                state.native_mods.len(),
                state.native_mod_project.as_ref().map(|project| (project.entry.id.clone(), project.files_open)),
                state.native_mod_modal_open,
                state.native_mod_selected_file.clone(),
                state
                    .native_mod_target_path
                    .clone()
                    .unwrap_or_else(|| SharedString::from("")),
                state.native_mod_install_busy,
                state
                    .native_mod_install_error
                    .clone()
                    .unwrap_or_else(|| SharedString::from("")),
            ),
        ),
    )
}

pub(crate) fn start_task_event_bridge(cx: &mut App) {
    cx.spawn_stream(
        crate::tasks::task_manager::task_event_stream(),
        |delivery, cx| match delivery {
            crate::tasks::task_manager::TaskEventDelivery::Event(event) => {
                let relevant = cx.read_global(|state: &DownloadPageState, _cx| {
                    is_download_event_relevant(state, &event)
                });
                if !relevant {
                    return;
                }
                let failure = cx.update_global(|state: &mut DownloadPageState, _cx| {
                    apply_task_event_to_download_state(state, event)
                });
                if let Some((file_name, error)) = failure {
                    let file_name_string = file_name.to_string();
                    let error_string = error.to_string();
                    toast::error(
                        cx,
                        t!(
                            "DownloadPage.operation_failed",
                            file = &file_name_string,
                            error = &error_string
                        ),
                    );
                }
            }
            crate::tasks::task_manager::TaskEventDelivery::Batch(events) => {
                let any_relevant = cx.read_global(|state: &DownloadPageState, _cx| {
                    events
                        .iter()
                        .any(|event| is_download_event_relevant(state, event))
                });
                if !any_relevant {
                    return;
                }
                let failures = cx.update_global(|state: &mut DownloadPageState, _cx| {
                    events
                        .into_iter()
                        .filter_map(|event| apply_task_event_to_download_state(state, event))
                        .collect::<Vec<_>>()
                });
                for (file_name, error) in failures {
                    let file_name_string = file_name.to_string();
                    let error_string = error.to_string();
                    toast::error(
                        cx,
                        t!(
                            "DownloadPage.operation_failed",
                            file = &file_name_string,
                            error = &error_string
                        ),
                    );
                }
            }
            crate::tasks::task_manager::TaskEventDelivery::ResyncRequired => {
                let (task_ids, has_stale_snapshots) =
                    cx.read_global(|state: &DownloadPageState, _cx| {
                        let task_ids = state
                            .operations_by_package
                            .values()
                            .map(|operation| operation.task_id.clone())
                            .collect::<Vec<_>>();
                        (task_ids, !state.task_snapshots.is_empty())
                    });
                if task_ids.is_empty() && !has_stale_snapshots {
                    return;
                }
                let snapshots = task_ids
                    .into_iter()
                    .filter_map(|task_id| {
                        crate::tasks::task_manager::snapshot_arc(task_id.as_ref())
                            .filter(|snapshot| {
                                snapshot.visibility
                                    != crate::tasks::task_manager::TaskVisibility::Hidden
                            })
                            .map(|snapshot| (Arc::from(task_id.as_ref()), snapshot))
                    })
                    .collect::<Vec<_>>();
                cx.update_global(|state: &mut DownloadPageState, _cx| {
                    state.task_snapshots.clear();
                    state.task_snapshots.extend(snapshots);
                });
            }
        },
    )
    .detach();
}

fn download_state_tracks_task(state: &DownloadPageState, task_id: &str) -> bool {
    state
        .operations_by_package
        .values()
        .any(|operation| operation.task_id.as_ref() == task_id)
}

fn is_download_event_relevant(
    state: &DownloadPageState,
    event: &crate::tasks::task_manager::TaskEvent,
) -> bool {
    match event {
        crate::tasks::task_manager::TaskEvent::Updated(snapshot) => {
            download_state_tracks_task(state, snapshot.id.as_ref())
        }
        crate::tasks::task_manager::TaskEvent::Removed(task_id) => {
            state.task_snapshots.contains_key(task_id.as_ref())
        }
    }
}

fn apply_task_event_to_download_state(
    state: &mut DownloadPageState,
    event: crate::tasks::task_manager::TaskEvent,
) -> Option<(SharedString, SharedString)> {
    match event {
        crate::tasks::task_manager::TaskEvent::Updated(snapshot) => {
            let operation_entry = state
                .operations_by_package
                .iter()
                .find(|(_, operation)| operation.task_id.as_ref() == snapshot.id.as_ref())
                .map(|(package_id, operation)| (package_id.clone(), operation.file_name.clone()));
            let Some((package_id, file_name)) = operation_entry else {
                return None;
            };

            if snapshot.is_terminal() {
                state.task_snapshots.remove(snapshot.id.as_ref());
                state.operations_by_package.remove(&package_id);
                if snapshot.status.as_ref() == "completed" {
                    if let Some(local_path) = snapshot.message.as_ref() {
                        state
                            .local_path_by_package
                            .insert(package_id, SharedString::from(local_path.to_string()));
                    }
                    state.local_files.insert(file_name);
                    return None;
                }
                // A user-requested cancellation is not a failure: clean up the
                // operation and stay silent instead of toasting "operation
                // failed". Real failures still surface their message.
                if snapshot.status.as_ref() == "cancelled" {
                    return None;
                }

                let message = snapshot
                    .message
                    .as_ref()
                    .map(|message| SharedString::from(message.to_string()))
                    .unwrap_or_else(|| SharedString::from(snapshot.status.to_string()));
                return Some((file_name, message));
            }

            if snapshot.visibility == crate::tasks::task_manager::TaskVisibility::Hidden {
                state.task_snapshots.remove(snapshot.id.as_ref());
                return None;
            }
            let is_newer = state
                .task_snapshots
                .get(snapshot.id.as_ref())
                .is_none_or(|current| current.sequence <= snapshot.sequence);
            if is_newer {
                state.task_snapshots.insert(snapshot.id.clone(), snapshot);
            }
            None
        }
        crate::tasks::task_manager::TaskEvent::Removed(task_id) => {
            state.task_snapshots.remove(task_id.as_ref());
            None
        }
    }
}

pub struct DownloadPageView {
    _subscriptions: Vec<Subscription>,
    curseforge_resource_panel: Entity<curseforge::ResourcePanelView>,
    game_panel_view: Option<Entity<game::DownloadGamePanelView>>,
    mod_panel_cache: mods::ModPanelRenderCache,
    plugin_panel_cache: plugins::RenderCache,
    mod_image_cache: Entity<BoundedImageCache>,
    secondary_prefetch_scheduled: bool,
    last_observed_tab: DownloadTab,
    game_toolbar: (
        bool,
        state::DownloadChannelFilter,
        state::DownloadLoaderFilter,
        bool,
    ),
    active: bool,
    last_observed_curseforge_toolbar_signature: CurseForgeToolbarSignature,
    last_observed_mod_panel_signature: ModPanelObserveSignature,
}

#[derive(PartialEq, Eq)]
struct CurseForgeToolbarSignature {
    loaded: bool,
    loading: bool,
    versions_revision: u64,
    versions_loading: bool,
    versions_error: bool,
    categories_revision: u64,
    category: Option<i32>,
    subcategory: Option<i32>,
    game_version: SharedString,
    sort: i32,
    view: state::ResourceViewMode,
    searching: bool,
    invalidating: bool,
    search_pending: bool,
    results_loading: bool,
    page_commit: bool,
    page_pending: bool,
}

impl CurseForgeToolbarSignature {
    fn read(s: &DownloadPageState) -> Self {
        Self {
            loaded: s.curseforge_loaded,
            loading: s.curseforge_loading,
            versions_revision: s.curseforge_versions_revision,
            versions_loading: s.curseforge_versions_loading,
            versions_error: s.curseforge_versions_error.is_some(),
            categories_revision: s.curseforge_categories_revision,
            category: s.curseforge_selected_root_id,
            subcategory: s.curseforge_selected_sub_id,
            game_version: s.curseforge_selected_game_version.clone(),
            sort: s.curseforge_sort_field,
            view: s.catalog_view_modes[DownloadTab::ResourcePack.index()],
            searching: !s.search_query.trim().is_empty(),
            invalidating: s.curseforge_invalidate_task.is_some(),
            search_pending: s.curseforge_search_commit_task.is_some(),
            results_loading: s.curseforge_results_loading || s.curseforge_results_abort_handle.is_some(),
            page_commit: s.curseforge_page_commit_task.is_some(),
            page_pending: s.curseforge_pending_page_index.is_some(),
        }
    }
}

fn game_toolbar(
    s: &DownloadPageState,
) -> (
    bool,
    state::DownloadChannelFilter,
    state::DownloadLoaderFilter,
    bool,
) {
    (
        s.loading || s.force_refresh_next,
        s.channel_filter,
        s.loader_filter,
        s.sort_by_date,
    )
}

impl DownloadPageView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (
            last_observed_tab,
            last_observed_curseforge_toolbar_signature,
            last_observed_mod_panel_signature,
        ) = cx.read_global(|state: &DownloadPageState, _cx| {
            (
                state.tab,
                CurseForgeToolbarSignature::read(state),
                build_mod_panel_observe_signature(state),
            )
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.observe_global::<DownloadPageState>(|this, cx| {
            if !this.active {
                return;
            }
            let tab = cx.global::<DownloadPageState>().tab;
            let tab_changed = this.last_observed_tab != tab;
            this.last_observed_tab = tab;
            if tab_changed {
                let _ = this.curseforge_resource_panel.update(cx, |panel, cx| {
                    panel.set_active(tab == DownloadTab::ResourcePack, cx);
                });
                if let Some(game_panel) = &this.game_panel_view {
                    let _ = game_panel.update(cx, |panel, cx| {
                        panel.set_active(tab == DownloadTab::Game, cx);
                    });
                }
            }

            // Game owns a separate retained View. Do not clone Mod/CurseForge
            // signatures on every task-progress update for an unrelated tab.
            match tab {
                DownloadTab::Plugin => cx.notify(),
                DownloadTab::Game => {
                    let busy = game_toolbar(cx.global::<DownloadPageState>());
                    if tab_changed || this.game_toolbar != busy {
                        this.game_toolbar = busy;
                        cx.notify();
                    }
                }
                DownloadTab::Mod => {
                    let signature = cx.read_global(|state: &DownloadPageState, _cx| {
                        build_mod_panel_observe_signature(state)
                    });
                    let changed = this.last_observed_mod_panel_signature != signature;
                    this.last_observed_mod_panel_signature = signature;
                    if this.active && (tab_changed || changed) {
                        cx.notify();
                    }
                }
                DownloadTab::ResourcePack => {
                    let signature = cx.read_global(|state: &DownloadPageState, _cx| {
                        CurseForgeToolbarSignature::read(state)
                    });
                    let changed = this.last_observed_curseforge_toolbar_signature != signature;
                    this.last_observed_curseforge_toolbar_signature = signature;
                    if this.active && (tab_changed || changed) {
                        cx.notify();
                    }
                }
            }
        }));
        subscriptions.push(cx.observe_global::<ThemeState>(|this, cx| {
            if this.active {
                cx.notify();
            }
        }));
        subscriptions.push(cx.observe_global::<I18n>(|this, cx| {
            if this.active {
                cx.notify();
            }
        }));

        let game_panel_view = if last_observed_tab == DownloadTab::Game {
            Some(cx.new(game::DownloadGamePanelView::new))
        } else {
            None
        };

        let mod_image_cache = BoundedImageCache::new(
            BoundedImageCacheConfig {
                max_items: 96,
                max_bytes: 48 * 1024 * 1024,
            },
            cx,
        );
        cx.update_global(|state: &mut DownloadPageState, _| {
            state.mod_image_cache = Some(mod_image_cache.downgrade());
        });

        Self {
            _subscriptions: subscriptions,
            curseforge_resource_panel: cx.new(curseforge::ResourcePanelView::new),
            game_panel_view,
            mod_panel_cache: mods::ModPanelRenderCache::default(),
            plugin_panel_cache: Default::default(),
            mod_image_cache,
            secondary_prefetch_scheduled: false,
            last_observed_tab,
            game_toolbar: game_toolbar(cx.global::<DownloadPageState>()),
            active: false,
            last_observed_curseforge_toolbar_signature,
            last_observed_mod_panel_signature,
        }
    }

    fn ensure_game_panel_view(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<game::DownloadGamePanelView> {
        if let Some(view) = &self.game_panel_view {
            return view.clone();
        }

        let view = cx.new(game::DownloadGamePanelView::new);
        let active = self.active && cx.global::<DownloadPageState>().tab == DownloadTab::Game;
        let _ = view.update(cx, |view, cx| {
            view.set_active(active, cx);
            Ok::<(), anyhow::Error>(())
        });
        self.game_panel_view = Some(view.clone());
        view
    }

    pub(crate) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }

        self.active = active;
        if !active {
            cx.update_global(|state: &mut DownloadPageState, _| {
                state.tab_fade_started_at = None;
                plugins::deactivate(state);
                state.plugin_catalog.dismiss_details();
                state.curseforge_share_import = None;
            });
        }
        let current_tab = cx.global::<DownloadPageState>().tab;
        let curseforge_active = active && current_tab == DownloadTab::ResourcePack;
        let game_active = active && current_tab == DownloadTab::Game;
        let curseforge_resource_panel = self.curseforge_resource_panel.clone();
        let _ = curseforge_resource_panel.update(cx, |view, cx| {
            view.set_active(curseforge_active, cx);
            Ok::<(), anyhow::Error>(())
        });
        if let Some(game_panel_view) = &self.game_panel_view {
            let _ = game_panel_view.update(cx, |view, cx| {
                view.set_active(game_active, cx);
                Ok::<(), anyhow::Error>(())
            });
        }
        if active {
            // Refresh only the selected tab's signature after inactive global
            // updates. The activation notification paints the current state.
            cx.read_global(|state: &DownloadPageState, _cx| {
                self.last_observed_tab = state.tab;
                self.game_toolbar = game_toolbar(state);
                match state.tab {
                    DownloadTab::Game | DownloadTab::Plugin => {}
                    DownloadTab::Mod => {
                        self.last_observed_mod_panel_signature =
                            build_mod_panel_observe_signature(state);
                    }
                    DownloadTab::ResourcePack => {
                        self.last_observed_curseforge_toolbar_signature = CurseForgeToolbarSignature::read(state);
                    }
                }
            });
            cx.notify();
        }
    }
}

impl Render for DownloadPageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = window.animation_time();
        let theme = cx.global::<ThemeState>();
        let colors = theme.colors(now);
        let active_tab = cx.read_global(|state: &DownloadPageState, _cx| state.tab);

        if self.active && !self.secondary_prefetch_scheduled {
            self.secondary_prefetch_scheduled = true;
            window.on_next_frame(|_window, cx| {
                // Preload the common Mod data while the user is still looking at the current tab.
                // Hidden-state observers absorb the resulting global updates without repainting the
                // Download page unless Mod is actually active.
                ensure_levilamina_support_loaded(cx);
                let native_source = cx.read_global(|state: &DownloadPageState, _cx| {
                    state.levilauncher_selected_loader == "native"
                });
                if native_source {
                    ensure_native_mods_loaded(cx);
                } else {
                    ensure_levilauncher_loaded(cx);
                }
            });
        }
        let game_panel_view = if active_tab == DownloadTab::Game {
            Some(self.ensure_game_panel_view(cx))
        } else {
            self.game_panel_view.clone()
        };

        let page_jump = cx.global::<DownloadPageState>().page_jump.clone();
        div()
            .size_full()
            .key_context("Download")
            .on_action(|_: &PasteShare, _window, cx| {
                if cx.global::<DownloadPageState>().tab == DownloadTab::ResourcePack
                    && cx.global::<DownloadPageState>().curseforge_share_import.is_none() {
                    curseforge::handle_clipboard_share_paste(cx);
                }
            })
            .on_action(|_: &CloseOverlay, window, cx| {
                if page_jump::dismiss(window, cx) {
                    return;
                }
                if cx.global::<DownloadPageState>().mod_catalog_filters_open {
                    cx.update_global(|s: &mut DownloadPageState, _| s.mod_catalog_filters_open = false);
                    return;
                }
                if plugins::close_install_review(cx) || plugins::close_details(cx) {
                    return;
                }
                if cx.global::<DownloadPageState>().native_mod_modal_open {
                    native::dismiss_modal(cx);
                    return;
                }
                if native::close_project(cx) {
                    return;
                }
                let (mod_modal_open, game_dialog_open) =
                    cx.read_global(|s: &DownloadPageState, _cx| {
                        (s.levilauncher_modal_open, s.game_dialog.is_some() || s.game_catalog_cdn_sample.is_some())
                    });
                if mod_modal_open {
                    mod_install::cancel_install_or_close(cx);
                } else if game_dialog_open {
                    dismiss_game_dialog(cx);
                } else if cx.global::<DownloadPageState>().tab == DownloadTab::ResourcePack {
                    curseforge::handle_close_overlay(cx);
                }
            })
            .child(render_download_page(
                window,
                cx,
                colors,
                &self.curseforge_resource_panel,
                game_panel_view.as_ref(),
                &mut self.mod_panel_cache,
                &mut self.plugin_panel_cache,
                &self.mod_image_cache,
            ))
            .children(page_jump)
    }
}

pub(super) fn render_download_page(
    window: &mut Window,
    cx: &mut Context<DownloadPageView>,
    colors: ThemeColors,
    curseforge_resource_panel: &Entity<curseforge::ResourcePanelView>,
    game_panel_view: Option<&Entity<game::DownloadGamePanelView>>,
    mod_panel_cache: &mut mods::ModPanelRenderCache,
    plugin_panel_cache: &mut plugins::RenderCache,
    mod_image_cache: &Entity<BoundedImageCache>,
) -> impl IntoElement {
    let state = cx.global::<DownloadPageState>();
    let active_tab = state.tab;

    let show_catalog_header = match active_tab {
        DownloadTab::ResourcePack => !state.curseforge_mod_page_open,
        DownloadTab::Mod => !mods::project_open(state) && !native::project_open(state),
        DownloadTab::Plugin => !state.plugin_details_open(),
        DownloadTab::Game => true,
    };
    let header = show_catalog_header.then(|| toolbar::render_toolbar(
        &colors, cx.global::<DownloadPageState>(), cx.global::<I18n>(), window.viewport_size().width, cx,
    ));

    let body: AnyElement = match active_tab {
        DownloadTab::Game => game_panel_view
            .cloned()
            .map(IntoElement::into_any_element)
            .unwrap_or_else(|| div().size_full().into_any_element()),
        DownloadTab::ResourcePack => curseforge_resource_panel.clone().into_any_element(),
        DownloadTab::Plugin => plugins::render_panel(&colors, window, cx, mod_image_cache, plugin_panel_cache),
        DownloadTab::Mod => mods::render_mod_panel(cx, window, &colors, mod_panel_cache, mod_image_cache),
    };

    let surface = match active_tab {
        // Split panels own their stationary shelves and animate only the list.
        DownloadTab::ResourcePack | DownloadTab::Mod => body,
        _ => div().size_full().min_w(px(0.)).min_h(px(0.)).flex().flex_col()
            .child(catalog::enter_content(cx.global::<DownloadPageState>(), window, body))
            .into_any_element(),
    };
    let catalog_inset = if show_catalog_header || active_tab == DownloadTab::Plugin {
        crate::ui::components::tabs::section_content_inset(window.viewport_size().width)
    } else {
        px(16.)
    };
    let unified_panel = v_stack()
        .size_full()
        .gap(px(6.))
        .children(header)
        .child(div().flex_1().min_h(px(0.)).min_w(px(0.)).mx(catalog_inset).child(surface));
    let page = common::page_shell(unified_panel, &colors);
    div().size_full().child(page)
}

pub fn dismiss_game_dialog(cx: &mut App) {
    game::close_game_dialog(cx);
}

pub fn render_download_overlay(
    colors: &ThemeColors,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    if let Some(review) = plugins::render_install_review(colors, window.viewport_size(), cx) {
        return Some(review);
    }
    if let Some(content) = game::render_catalog_cdn(colors, cx.global::<DownloadPageState>()) {
        return Some(modal::dismissible_layer(
            content, colors.backdrop, Rc::new(dismiss_game_dialog), modal::DismissOptions::default(),
        ));
    }
    let (has_game_dialog, levilauncher_modal_open, native_mod_modal_open) =
        cx.read_global(|state: &DownloadPageState, _cx| {
            (
                state.game_dialog.is_some(),
                state.levilauncher_modal_open && state.levilauncher_targets_started,
                state.native_mod_modal_open,
            )
        });

    if has_game_dialog {
        let state = cx.global::<DownloadPageState>();
        let dialog = state.game_dialog.as_ref()?;
        let content = if let Some(version) = &state.game_detail {
            game::details(colors, version, dialog.clone(), cx.global::<I18n>())
        } else {
            game::render_game_dialog(
                colors,
                cx.global::<I18n>(),
                dialog.clone(),
                state.game_dialog_folder_input.as_ref(),
                &state.game_dialog_scroll,
                window,
                state.game_dialog_install_parent.clone(),
                &state.game_dialog_data_location,
                state.game_dialog_cdn_loading,
                state.game_dialog_cdn_error.clone(),
                state.game_dialog_cdn_results.clone(),
                state.game_dialog_selected_cdn_base.clone(),
                state.game_dialog_cdn_expanded,
                dialog.levilamina_versions(&state.levilamina_support),
                state.game_dialog_loader_mode,
                state.install_levilamina(),
                state.game_dialog_selected_levilamina_version.clone(),
                state.game_dialog_keep_package,
            )
        };
        return Some(modal::dismissible_layer(
            content,
            colors.backdrop,
            Rc::new(dismiss_game_dialog),
            modal::DismissOptions::default(),
        ));
    }

    if levilauncher_modal_open
        && let Some(mod_entry) = cx
            .global::<DownloadPageState>()
            .levilauncher_selected_mod
            .as_ref()
    {
        let dismiss_fn = Rc::new(|cx: &mut App| {
            mod_install::cancel_install_or_close(cx);
        });

        let handle = modal::DismissHandle::new();
        return Some(modal::dismissible_layer(
            mods::render_detail_modal_content(colors, cx, mod_entry, window.viewport_size(), handle.clone()),
            colors.backdrop,
            dismiss_fn,
            modal::DismissOptions::default().with_handle(handle),
        ));
    }

    let native_mod_selected = native_mod_modal_open
        .then(|| cx.read_global(|state: &DownloadPageState, _cx| state.native_mod_selected.clone()))
        .flatten();
    if native_mod_modal_open && let Some(mod_entry) = native_mod_selected {
        let dismiss_fn = Rc::new(|cx: &mut App| {
            native::dismiss_modal(cx);
        });
        let handle = modal::DismissHandle::new();
        return Some(modal::dismissible_layer(
            native::render_detail_modal_content(colors, cx, &mod_entry, window.viewport_size(), handle.clone()),
            colors.backdrop, dismiss_fn, modal::DismissOptions::default().with_handle(handle),
        ));
    }

    if let Some(share) = curseforge::production_share_import(colors, cx) {
        return Some(share);
    }
    curseforge::render_install_overlay(colors, window, cx)
}

fn merge_support_loader_versions(state: &mut DownloadPageState) {
    for version in state.levilamina_support.all_loader_versions() {
        let version = SharedString::from(version);
        if !state.levilauncher_loader_versions.contains(&version) {
            state.levilauncher_loader_versions.push(version);
        }
    }
    state.levilauncher_loader_versions.sort_by(|left, right| {
        crate::core::levilamina::compare_version_desc(left.as_ref(), right.as_ref())
    });
}

fn publish_levi_catalog(s: &mut DownloadPageState, data: crate::core::levilamina::LeviLaminaIndexResult) {
    let old_versions = std::mem::take(&mut s.levilauncher_loader_versions);
    s.levilauncher_loader_versions = data.loader_versions.into_iter().map(SharedString::from).collect();
    merge_support_loader_versions(s);
    if catalog::cache::reconcile(&mut s.levilauncher_all_mods, data.client_mods, |row| row.package_id.clone())
        || s.levilauncher_loader_versions != old_versions
    {
        s.levilauncher_catalog_revision = s.levilauncher_catalog_revision.wrapping_add(1);
    }
    s.levilauncher_loaded = true;
}

pub fn ensure_levilauncher_loaded(cx: &mut App) {
    load_mod_catalog(false, false, cx);
}

pub fn ensure_native_mods_loaded(cx: &mut App) {
    load_mod_catalog(true, false, cx);
}

pub(super) fn load_mod_catalog(native: bool, refresh: bool, cx: &mut App) {
    let now = std::time::Instant::now();
    let (loading, due, loaded) = cx.read_global(|s: &DownloadPageState, _| {
        if native {
            (s.native_mods_loading, s.native_clock.due(now), s.native_mods_loaded)
        } else {
            (s.levilauncher_loading, s.levi_clock.due(now), s.levilauncher_loaded)
        }
    });
    if loading || (!refresh && !due) { return; }
    let generation = cx.update_global(|s: &mut DownloadPageState, _| {
        if native {
            s.native_mods_loading = true;
            s.native_mods_error = None;
            s.native_clock.begin(now)
        } else {
            s.levilauncher_loading = true;
            s.levilauncher_error = None;
            s.levi_clock.begin(now)
        }
    });
    if native {
        let cached = (!loaded && !refresh).then(|| gpui_tokio::Tokio::spawn_result(cx, async {
            Ok(crate::core::native_mods::cached_catalog().await)
        }));
        let load = gpui_tokio::Tokio::spawn_result(cx, async {
            crate::core::native_mods::refresh_catalog().await.map_err(anyhow::Error::msg)
        });
        cx.spawn(async move |cx| {
            // Both tasks are started already. Publish disk data first (if
            // present), then the authoritative network result or failure.
            if let Some(cached) = cached
                && let Ok(Some(entries)) = cached.await
            {
                let _ = cx.update_global(|s: &mut DownloadPageState, _| {
                    if s.native_clock.accepts(generation) && !s.native_mods_loaded {
                        publish_native_catalog(s, entries);
                    }
                });
            }
            let result = load.await;
            let _ = cx.update_global(|s: &mut DownloadPageState, _| {
                if !s.native_clock.accepts(generation) { return; }
                s.native_clock.complete(generation, std::time::Instant::now());
                s.native_mods_loading = false;
                match result {
                    Ok(entries) => publish_native_catalog(s, entries),
                    Err(error) => s.native_mods_error = Some(error.to_string().into()),
                }
            });
        }).detach();
    } else {
        let cached = (!loaded && !refresh).then(|| gpui_tokio::Tokio::spawn_result(cx, async {
            Ok(crate::core::levilamina::cached_catalog().await)
        }));
        let load = gpui_tokio::Tokio::spawn_result(cx, async {
            crate::core::levilamina::refresh_catalog().await.map_err(anyhow::Error::msg)
        });
        cx.spawn(async move |cx| {
            if let Some(cached) = cached
                && let Ok(Some(index)) = cached.await
            {
                let _ = cx.update_global(|s: &mut DownloadPageState, _| {
                    if s.levi_clock.accepts(generation) && !s.levilauncher_loaded {
                        publish_levi_catalog(s, index);
                    }
                });
            }
            let result = load.await;
            let _ = cx.update_global(|s: &mut DownloadPageState, _| {
                if !s.levi_clock.accepts(generation) { return; }
                s.levi_clock.complete(generation, std::time::Instant::now());
                s.levilauncher_loading = false;
                match result {
                    Ok(data) => publish_levi_catalog(s, data),
                    Err(error) => s.levilauncher_error = Some(error.to_string().into()),
                }
            });
        }).detach();
    }
}

fn publish_native_catalog(s: &mut DownloadPageState, entries: Vec<crate::core::native_mods::NativeModEntry>) {
    if catalog::cache::reconcile(&mut s.native_mods, entries, |row| row.id.clone()) {
        s.levilauncher_catalog_revision = s.levilauncher_catalog_revision.wrapping_add(1);
    }
    s.native_mods_loaded = true;
}

pub fn ensure_levilamina_support_loaded(cx: &mut App) {
    let (loaded, loading) = cx.read_global(|state: &DownloadPageState, _cx| {
        (
            state.levilamina_support_loaded,
            state.levilamina_support_loading,
        )
    });
    if loaded || loading {
        return;
    }

    cx.update_global(|state: &mut DownloadPageState, _cx| {
        state.levilamina_support_loading = true;
        state.levilamina_support_error = None;
    });
    let load_task = gpui_tokio::Tokio::spawn_result(cx, async {
        crate::core::levilamina::support::database()
            .await
            .map_err(anyhow::Error::msg)
    });
    cx.spawn(async move |cx| {
        let result = load_task.await;
        if let Err(error) = cx.update_global(|state: &mut DownloadPageState, _cx| {
            state.levilamina_support_loading = false;
            match result {
                Ok(database) => {
                    state.levilamina_support_loaded = true;
                    state.levilamina_support = database;
                    if state.levilauncher_loaded {
                        state.levilauncher_catalog_revision =
                            state.levilauncher_catalog_revision.wrapping_add(1);
                        merge_support_loader_versions(state);
                    }
                }
                Err(error) => {
                    state.levilamina_support_loaded = false;
                    state.levilamina_support_error = Some(SharedString::from(error.to_string()));
                }
            }
        }) {
            warn!(%error, "LeviLamina 支持数据库加载完成后 UI 已释放");
        }
    })
    .detach();
}

#[cfg(test)]
mod catalog_swr_tests {
    use super::*;
    use crate::core::{levilamina::{LeviLaminaIndexResult, LeviLaminaModEntry}, native_mods::NativeModEntry};
    use crate::ui::views::download::state::DownloadRemoteVersion;
    use std::collections::BTreeMap;

    fn levi(id: &str, title: &str) -> LeviLaminaModEntry {
        LeviLaminaModEntry { package_id: id.into(), name: title.into(), ..Default::default() }
    }
    fn native(id: &str, title: &str) -> NativeModEntry {
        NativeModEntry { id: id.into(), name: title.into(), description: String::new(),
            repository: String::new(), author: String::new(), tags: vec![], files: BTreeMap::new() }
    }
    fn version(id: &str, title: &str) -> DownloadRemoteVersion {
        DownloadRemoteVersion { architecture: Default::default(), date: None, package_version: None, version: title.to_owned().into(),
            package_id: id.to_owned().into(), version_type: 0, build_type: "release".into(),
            archival_status: None, meta_present: true, md5: None, is_gdk: true }
    }
    #[::core::prelude::v1::test]
    fn public_index_changes_do_not_reset_active_query_or_untouched_source() {
        let mut state = DownloadPageState::default();
        state.search_query = "cached query".into();
        state.levilauncher_page_index = 3;
        state.page_index = 2;
        let levi_rows = vec![levi("a", "A"), levi("b", "B"), levi("c", "C")];
        let data = |client_mods| LeviLaminaIndexResult { loader_versions: vec![], client_mods };
        publish_levi_catalog(&mut state, data(levi_rows.clone()));
        let revision = state.levilauncher_catalog_revision;
        let pointer = state.levilauncher_all_mods[1].name.as_ptr();
        publish_levi_catalog(&mut state, data(levi_rows));
        assert_eq!(state.levilauncher_catalog_revision, revision);
        publish_levi_catalog(&mut state, data(vec![levi("b","B"), levi("c","Changed"), levi("d","D")]));
        assert_eq!(state.levilauncher_all_mods[0].name.as_ptr(), pointer);
        assert_ne!(state.levilauncher_catalog_revision, revision);

        let native_rows = vec![native("a","A"), native("b","B"), native("c","C")];
        publish_native_catalog(&mut state, native_rows.clone());
        let revision = state.levilauncher_catalog_revision;
        let pointer = state.native_mods[1].name.as_ptr();
        publish_native_catalog(&mut state, native_rows);
        assert_eq!(state.levilauncher_catalog_revision, revision);
        publish_native_catalog(&mut state, vec![native("b","B"), native("c","Changed"), native("d","D")]);
        assert_eq!(state.native_mods[0].name.as_ptr(), pointer);
        assert_eq!(state.levilauncher_all_mods[0].package_id, "b");

        let versions = vec![version("a","A"), version("b","B"), version("c","C")];
        state.publish_versions(versions.clone());
        let revision = state.versions_revision;
        state.publish_versions(versions);
        assert_eq!(state.versions_revision, revision);
        state.publish_versions(vec![version("b","B"), version("c","Changed"), version("d","D")]);
        assert_ne!(state.versions_revision, revision);
        assert_eq!(state.versions[0].package_id.as_ref(), "b");
        state.publish_versions(vec![version("shared","26.60"), version("shared","26.70")]);
        assert_eq!(state.versions.len(), 2);
        assert_eq!(state.search_query.as_ref(), "cached query");
        assert_eq!(state.levilauncher_page_index, 3);
        assert_eq!(state.page_index, 2);
    }
}
