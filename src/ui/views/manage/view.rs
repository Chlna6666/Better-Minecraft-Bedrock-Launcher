use super::tab_body::PanelEntrance;
use super::*;

use crate::ui::components::tabs::section_content_inset;

pub struct ManagePageView {
    pub(super) _subscriptions: Vec<Subscription>,
    pub(super) active: bool,
    pub(super) instance_menu: Option<InstanceMenu>,
    pub(super) tab_body_view: Entity<ManageTabBodyView>,
    pub(super) asset_search_input: Option<Entity<InputState>>,
    pub(super) screenshot_search_input: Option<Entity<InputState>>,
    pub(super) server_search_input: Option<Entity<InputState>>,
    pub(super) asset_scroll_handle: ScrollHandle,
    pub(super) screenshot_scroll_handle: ScrollHandle,
    pub(super) server_scroll_handle: ScrollHandle,
    pub(super) statistics_scroll_handle: ScrollHandle,
    pub(super) statistics_controls: StatisticsControls,
    pub(super) version_scroll_handle: ScrollHandle,
    pub(super) version_list_cache: VersionListRenderCache,
    pub(super) asset_list_cache: AssetListRenderCache,
    pub(super) screenshot_list_cache: ScreenshotListRenderCache,
    pub(super) server_list_cache: ServerListRenderCache,
    pub(super) version_settings_modal: Option<version_settings::VersionSettingsModalState>,
    pub(super) loader_dialog_path: Option<SharedString>,
    pub(super) confirm_dialog: Option<ConfirmDialogState>,
    pub(super) options_editor: Option<Entity<options_editor::Editor>>,
    pub(super) world_account: Option<world_account::Prompt>,
    pub(super) transfer_dialog: Option<transfer::TransferDialog>,
    pub(super) value_prompt: Option<ValuePromptDialogState>,
    pub(super) mod_type_dialog: Option<ModTypeDialogState>,
    pub(super) pack_details: Option<assets_tab::pack_list::PackDetails>,
    pub(super) mod_updates_dialog: Option<SharedString>,
    mod_check_phase: Option<mod_updates::CheckPhase>,
    pub(super) mod_update_instances: HashSet<SharedString>,
    pub(super) drop_hover: Option<ManageDropHoverState>,
    pub(super) pending_mod_import_dialogs: VecDeque<ModTypeDialogState>,
    pub(super) pending_mod_import_items: Vec<crate::core::native_mods::NativeModImportItem>,
    pub(super) server_editor_dialog: Option<ServerEditorDialogState>,
    pub(super) screenshot_copy: Option<Task<()>>,
    pub(super) screenshot_details: Option<Entity<ScreenshotDetailsView>>,
    pub(super) appearance_source: Option<ManageAssetEntry>,
    pub(super) appearance_preview: Option<(
        SharedString,
        Entity<crate::ui::window::skin_pack::SkinPreviewWindowView>,
        modal::DismissHandle,
    )>,
    pub(super) level_dat_editor: Option<level_dat_editor::LevelDatEditorModalState>,
    pub(super) last_selected_instance_revision: ManagedInstanceRevision,
    pub(super) last_version_config_signature: Option<snapshots::Key>,
    pub(super) last_gdk_users_signature: Option<snapshots::Key>,
    pub(super) player_directory_probe: Option<snapshots::Key>,
    pub(super) last_assets_signature: Option<snapshots::Key>,
    pub(super) last_screenshots_signature: Option<snapshots::Key>,
    pub(super) last_servers_signature: Option<snapshots::Key>,
    pub(super) asset_watch: crate::ui::hooks::effect::DependencyEffect<
        snapshots::Key,
        crate::ui::hooks::asset_changes::FileChangeHook,
    >,
    pub(super) asset_images: snapshots::AssetImages,
    pub(super) thumbnails: ManagedThumbnails,
    pub(super) visible_assets_key: Option<snapshots::Key>,
    pub(super) visible_screenshots_key: Option<snapshots::Key>,
    pub(super) visible_servers_key: Option<snapshots::Key>,
    pub(super) mod_scope_revision: Option<Arc<snapshots::AssetRevision>>,
    pub(super) server_scope_revision: Option<Arc<snapshots::AssetRevision>>,
    pub(super) snapshot_interests: HashMap<snapshots::Kind, snapshots::Interest>,
    pub(super) game_root: Option<crate::core::minecraft::paths::GameDataRoot>,
    pub(super) last_global_render_signature: ManagePageRenderSignature,
    last_prepared_frame: Option<Instant>,
    asset_viewport_top: Option<(ManageTab, Pixels)>,
}

impl ManagePageView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.default_global::<mod_updates::UpdateChecks>();
        cx.update_global(|state: &mut ManagePageState, _cx| {
            state.reset_transient_requests();
        });
        let state = cx.global::<ManagePageState>();
        let initial_render_signature = ManagePageRenderSignature::from_state(state);
        let parent = cx.entity().downgrade();
        let tab_body_view = cx.new(|cx| ManageTabBodyView::new(parent, cx));
        let subscriptions = vec![
            cx.observe_global::<mod_updates::UpdateChecks>(|this, cx| {
                let state = cx.global::<ManagePageState>();
                if !this.active || state.tab != ManageTab::Mod {
                    return;
                }
                let phase = state.selected().and_then(|version| {
                    cx.global::<mod_updates::UpdateChecks>()
                        .phase(&version.path)
                });
                if this.mod_updates_dialog.is_some() || this.mod_check_phase != phase {
                    this.mod_check_phase = phase;
                    cx.notify();
                }
            }),
            cx.observe_global::<ManagePageState>(|this, cx| {
                if !this.active {
                    return;
                }
                let state = cx.global::<ManagePageState>();
                let close_details = state.tab != ManageTab::Screenshot || state.asset_selection_mode;
                let signature = ManagePageRenderSignature::from_state(state);
                if close_details {
                    this.close_screenshot_details(cx);
                }
                if this.last_global_render_signature != signature {
                    this.last_global_render_signature = signature;
                    cx.notify();
                }
            }),
            cx.observe_global::<crate::ui::state::bedrock_auth::BedrockAuthState>(|this, cx| {
                if this.world_account.is_some() {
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
            cx.observe_global::<AssetChangeState>(|this, cx| {
                let paths = cx.global::<AssetChangeState>().paths.clone();
                this.reload_matching(
                    |key| {
                        // A resource-file event is not an account-list update.
                        // The bridge explicitly evicts Users only when directory
                        // ownership or a capability has actually changed.
                        if key.kind() == snapshots::Kind::Users && snapshots::cached(key).is_some()
                        {
                            return false;
                        }
                        paths.as_ref().map_or_else(
                            || key.kind().tracks_asset_paths(),
                            |paths| paths.iter().any(|path| key.matches_change(path)),
                        )
                    },
                    cx,
                );
            }),
        ];

        Self {
            _subscriptions: subscriptions,
            active: false,
            instance_menu: None,
            tab_body_view,
            asset_search_input: None,
            screenshot_search_input: None,
            server_search_input: None,
            asset_scroll_handle: ScrollHandle::new(),
            screenshot_scroll_handle: ScrollHandle::new(),
            server_scroll_handle: ScrollHandle::new(),
            statistics_scroll_handle: ScrollHandle::new(),
            statistics_controls: StatisticsControls::default(),
            version_scroll_handle: ScrollHandle::new(),
            version_list_cache: VersionListRenderCache::default(),
            asset_list_cache: AssetListRenderCache::default(),
            screenshot_list_cache: ScreenshotListRenderCache::default(),
            server_list_cache: ServerListRenderCache::default(),
            version_settings_modal: None,
            loader_dialog_path: None,
            confirm_dialog: None,
            world_account: None,
            transfer_dialog: None,
            options_editor: None,
            value_prompt: None,
            mod_type_dialog: None,
            pack_details: None,
            mod_updates_dialog: None,
            mod_check_phase: None,
            mod_update_instances: HashSet::new(),
            drop_hover: None,
            pending_mod_import_dialogs: VecDeque::new(),
            pending_mod_import_items: Vec::new(),
            server_editor_dialog: None,
            screenshot_copy: None,
            screenshot_details: None,
            appearance_source: None,
            appearance_preview: None,
            level_dat_editor: None,
            last_selected_instance_revision: ManagedInstanceRevision::default(),
            game_root: None,
            asset_watch: Default::default(),
            asset_images: snapshots::AssetImages::default(),
            thumbnails: ManagedThumbnails::default(),
            visible_assets_key: None,
            visible_screenshots_key: None,
            visible_servers_key: None,
            mod_scope_revision: None,
            server_scope_revision: None,
            snapshot_interests: HashMap::new(),
            last_version_config_signature: None,
            last_gdk_users_signature: None,
            player_directory_probe: None,
            last_assets_signature: None,
            last_screenshots_signature: None,
            last_servers_signature: None,
            last_global_render_signature: initial_render_signature,
            last_prepared_frame: None,
            asset_viewport_top: None,
        }
    }

    pub(crate) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if !active {
            self.screenshot_details = None;
            self.world_account = None;
            self.appearance_preview = None;
            self.appearance_source = None;
        }
        if !active {
            self.instance_menu = None;
            self.loader_dialog_path = None;
            self.pack_details = None;
            self.hide_mod_updates();
            self.snapshot_interests.clear();
            self.asset_watch.clear();
            cx.update_global(|state: &mut ManagePageState, _| {
                state.tab_anim_from = state.tab;
                state.tab_anim_started_at = None;
                state.pack_subtype_anim_from = state.pack_subtype;
                state.pack_subtype_anim_started_at = None;
            });
        }
        self.tab_body_view
            .update(cx, |view, cx| view.set_active(active, cx));
        if active {
            // Re-enter through the exact scoped ready cache. Pending work may
            // have warmed it after the previous activation was cancelled.
            self.last_assets_signature = None;
            self.last_screenshots_signature = None;
            self.last_servers_signature = None;
            // Inactive residents do not maintain expensive signatures. The first
            // activation render already reads the latest ManagePageState.
            self.last_global_render_signature =
                ManagePageRenderSignature::from_state(cx.global::<ManagePageState>());
            // Inactive residents absorb state/signature updates without waking the window. One
            // notification on reactivation is enough to render the latest state.
            cx.notify();
        }
    }

    pub(super) fn reset_asset_list_view(&mut self) {
        self.asset_list_cache.clear();
        self.asset_scroll_handle.set_offset(point(px(0.), px(0.)));
    }

    pub(super) fn reset_screenshot_list_view(&mut self) {
        self.screenshot_list_cache.clear();
        self.screenshot_scroll_handle
            .set_offset(point(px(0.), px(0.)));
    }

    pub(super) fn reset_server_list_view(&mut self) {
        self.server_list_cache.clear();
        self.server_scroll_handle.set_offset(point(px(0.), px(0.)));
    }
}

impl Render for ManagePageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.has_active_drag() {
            self.drop_hover = None;
        }
        self.prepare_render(window, cx);
        if self.active
            && cx
                .global::<ManagePageState>()
                .pending_instance_action
                .is_some()
        {
            let request = cx.update_global(|state: &mut ManagePageState, _| {
                state.pending_instance_action.take()
            });
            if let Some((path, command)) = request {
                cx.defer_in(window, move |this, window, cx| {
                    use super::state::InstanceAction;
                    if !this.active
                        || cx
                            .global::<ManagePageState>()
                            .selected()
                            .is_none_or(|entry| entry.path != path)
                    {
                        return;
                    }
                    match command {
                        InstanceAction::Settings => this.set_tab(ManageTab::VersionSettings, cx),
                        InstanceAction::Rename => this.open_rename_version_dialog(window, cx),
                        InstanceAction::OpenFolder => this.open_selected_version_folder(cx),
                        InstanceAction::Shortcut => this.create_selected_version_shortcut(cx),
                        InstanceAction::Remove => this.request_delete_version(cx),
                    }
                    cx.notify();
                });
            }
        }

        let now = window.animation_time();
        let theme = cx.global::<ThemeState>();
        let colors = theme.colors(now);
        let state = cx.global::<ManagePageState>().clone();
        let editor = is_level_dat_editor_route(cx);
        // An editor is a separate page; library tabs share a fixed header rail.
        let entrance = crate::ui::animation::section_entrance(
            window,
            "manage-editor-slide",
            usize::from(editor),
            crate::ui::animation::SectionMotion {
                travel: 6.,
                from_opacity: 0.62,
                duration: std::time::Duration::from_millis(230),
            },
        );
        let width = window.viewport_size().width;
        let frame = if editor {
            // A document workspace, unlike the library, has no reading-width cap.
            // Reuse the library gutter before its centering offset comes into play.
            use crate::ui::components::page_shell::{
                PAGE_INSET_BOTTOM, PAGE_INSET_TOP, PAGE_INSET_X, PAGE_MAX_WIDTH,
            };
            let gutter = PAGE_INSET_X + section_content_inset(width.min(PAGE_MAX_WIDTH));
            let available = (width - gutter * 2.).max(px(0.));
            let page = self.level_dat_editor.as_ref().map_or_else(
                || {
                    panel_shell(&colors)
                        .size_full()
                        .p(px(20.))
                        .child(empty_state(
                            &colors,
                            "images/manage/empty.svg",
                            t!("ManagePage.editor_unavailable"),
                            t!("ManagePage.editor_unavailable_hint"),
                        ))
                        .into_any_element()
                },
                |editor| {
                    level_dat_editor::render_page(
                        editor,
                        &colors,
                        cx.global::<I18n>(),
                        cx.entity().downgrade(),
                        available,
                        cx,
                    )
                },
            );
            div()
                .absolute()
                .top(PAGE_INSET_TOP)
                .bottom(PAGE_INSET_BOTTOM)
                .left(gutter)
                .right(gutter)
                .min_w(px(0.))
                .min_h(px(0.))
                .child(entrance(page))
        } else {
            let page = self.render_page(&colors, &state, section_content_inset(width), cx);
            page_shell(
                entrance(div().size_full().child(page).into_any_element()),
                &colors,
            )
            .when(state.tab == ManageTab::VersionSettings, |frame| {
                // This page already owns a fixed bottom action row.
                frame.bottom(version_settings::PAGE_BOTTOM_INSET)
            })
        };
        div().size_full().relative().child(frame)
    }
}

impl ManagePageView {
    pub(super) fn prepare_render(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let frame_time = window.animation_time();
        // The parent and the retained tab body can both render in one platform frame.
        // Both call prepare_render; perform the input/data preflight only once per frame.
        if self.last_prepared_frame == Some(frame_time) {
            return;
        }
        self.last_prepared_frame = Some(frame_time);
        self.ensure_asset_search_input(window, cx);
        self.ensure_screenshot_search_input(window, cx);
        self.ensure_server_search_input(window, cx);
        self.sync_data_requests(cx);
    }

    fn render_page(
        &mut self,
        colors: &ThemeColors,
        state: &ManagePageState,
        inset: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let library = state.tab == ManageTab::Overview;
        let header = match (library, state.selected()) {
            (false, Some(version)) => div().child(version_header(colors, version, cx)),
            _ => div().h(px(74.)).pt(px(19.)).child(div().h(px(43.)).child(
                crate::ui::components::page_shell::RouteHeading(t!("TopNav.library")),
            )),
        };
        // The instance identity replaces the large overview heading. Keep the tab
        // rail at the same retained path so selection survives the shell swap.
        let page = v_stack()
            .size_full()
            .min_h(px(0.))
            .relative()
            .child(header.flex_none().px(inset))
            .child(
                div()
                    .flex_none()
                    .min_w(px(0.))
                    .px(inset)
                    .child(render_tab_bar(colors, state, cx)),
            )
            .child(
                v_stack()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_hidden()
                    .when(!library, |body| body.pt(px(12.)))
                    .when(
                        !library && state.tab != ManageTab::VersionSettings,
                        |body| body.pb(px(14.)),
                    )
                    .child(self.tab_body_view.clone()),
            );
        if let Some(target) = self.drop_hover.as_ref().map(|preview| preview.target) {
            page.when_some(
                self.render_drop_hover_overlay(target, colors, cx),
                |this, overlay| this.child(overlay),
            )
        } else {
            page
        }
    }

    pub(super) fn render_main(
        &mut self,
        colors: &ThemeColors,
        state: &ManagePageState,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if state.loading && state.versions.is_empty() {
            return crate::ui::components::page_shell::split_content_panel(colors)
                .child(
                    div()
                        .p(px(14.))
                        .size_full()
                        .child(render_manage_loading_rows(
                            colors,
                            viewport_height,
                            true,
                            cx,
                        )),
                )
                .into_any_element();
        }
        let drop_tab = state.tab;
        crate::ui::components::page_shell::split_content_panel(colors)
            .on_drag_move::<ExternalPaths>(cx.listener(
                move |this, event: &DragMoveEvent<ExternalPaths>, _window, cx| {
                    let paths = event.drag(cx).paths().to_vec();
                    this.update_drop_hover(ManageDropTarget::Assets(drop_tab), &paths, cx);
                },
            ))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.import_dropped_assets(paths.paths(), window, cx);
                cx.stop_propagation();
            }))
            .child(empty_state(
                colors,
                "images/manage/empty.svg",
                t!("ManagePage.select_version"),
                t!("ManagePage.select_version_hint"),
            ))
            .into_any_element()
    }

    pub(super) fn render_tab_body(
        &mut self,
        window: &mut Window,
        colors: &ThemeColors,
        state: &ManagePageState,
        entrance: Option<PanelEntrance>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let inset = section_content_inset(window.viewport_size().width);
        if state.tab == ManageTab::Overview {
            return super::library::render(self, colors, state, inset, window, entrance, cx)
                .into_any_element();
        }
        let paint = |body: AnyElement| match entrance {
            Some(track) => track.paint(body),
            None => body,
        };
        let frame = |body: AnyElement| {
            // Keep the clip and padding stationary regardless of the content track.
            div()
                .relative()
                .w_full()
                .min_w(px(0.))
                .min_h(px(0.))
                .flex_1()
                .overflow_hidden()
                .child(
                    div()
                        .w_full()
                        .h_full()
                        .min_w(px(0.))
                        .min_h(px(0.))
                        .px(inset)
                        .flex()
                        .flex_col()
                        .child(body),
                )
                .into_any_element()
        };
        // Statistics reads the catalog snapshot directly. It has its own pending,
        // failed and ready states, and needs neither the asset toolbar nor its probe.
        if state.tab == ManageTab::Statistics {
            let body = render_statistics_tab(
                colors,
                state,
                &self.statistics_scroll_handle,
                &self.statistics_controls,
                window,
                cx,
            );
            return frame(paint(body));
        }
        let Some(version) = state.selected() else {
            return paint(self.render_main(colors, state, window.viewport_size().height, cx));
        };
        let i18n = cx.global::<I18n>().clone();

        if state.tab == ManageTab::VersionSettings {
            if self
                .version_settings_modal
                .as_ref()
                .is_some_and(|draft| draft.version.path != version.path)
            {
                self.loader_dialog_path = None;
                self.version_settings_modal = None;
            }
            self.ensure_version_settings_draft(cx);
            let body = if let Some(draft) = self.version_settings_modal.as_ref() {
                version_settings::render_page(draft, colors, window, cx)
            } else if let Some(error) = &state.version_config_error {
                empty_state(
                    colors,
                    "images/manage/empty.svg",
                    t!("common.error"),
                    error.clone(),
                )
                .into_any_element()
            } else {
                version_settings::render_loading(version, colors, window.viewport_size())
            };
            return frame(paint(body));
        }

        // Background asset changes should not jump the current viewport.
        // Explicit search/sort/account/tab switches own scroll resets.
        if is_asset_tab(state.tab) {
            self.asset_list_cache.refresh(state);
        }
        if state.tab == ManageTab::Screenshot {
            self.screenshot_list_cache.refresh(state);
        }
        if state.tab == ManageTab::Server {
            self.server_list_cache.refresh(state);
        }
        let filtered_assets = self.asset_list_cache.filtered_indices();
        let filtered_screenshots = self.screenshot_list_cache.filtered_indices();
        let filtered_servers = self.server_list_cache.filtered_indices();
        let input = match state.tab {
            ManageTab::Overview | ManageTab::Statistics | ManageTab::VersionSettings => None,
            ManageTab::Screenshot => self.screenshot_search_input.as_ref(),
            ManageTab::Server => self.server_search_input.as_ref(),
            _ => self.asset_search_input.as_ref(),
        };
        let scoped = should_render_gdk_dropdown(state, version);
        let appearance_bulk = (state.tab == ManageTab::SkinPack
            || (state.tab == ManageTab::Cape && version_settings::supports_capes(version)))
        .then(|| {
            window.use_keyed_state(
                (
                    ElementId::from(("manage-appearance-choice", state.tab.index())),
                    version.path.clone(),
                ),
                cx,
                |_, _| false,
            )
        });
        let appearance_selecting = appearance_bulk.as_ref().is_some_and(|bulk| *bulk.read(cx));
        let can_restore_skin = state.tab == ManageTab::SkinPack
            && version.is_gdk()
            && state.version_config.vanilla_skin_pack_redirect.is_some()
            && !appearance_selecting;
        let actions = if let Some(bulk) = appearance_bulk.as_ref() {
            render_appearance_toolbar(colors, state, bulk, !filtered_assets.is_empty(), cx)
        } else if state.tab == ManageTab::Cape {
            h_stack()
        } else {
            render_active_toolbar_actions(colors, state, cx)
        };
        // Match the library rail: search anchors the left edge; category and
        // account controls never force the trailing commands off a narrow window.
        let toolbar = h_stack()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .child(
                h_stack()
                    .flex_1()
                    .min_w(px(if scoped { 344. } else { 168. }))
                    .gap(px(10.))
                    .items_center()
                    .flex_wrap()
                    .when_some(input, |search, input| {
                        search.child(
                            div()
                                .w(px(if scoped && window.viewport_size().width <= px(760.) {
                                    170.
                                } else {
                                    230.
                                }))
                                .min_w(px(112.))
                                .child(render_toolbar_search_input(input, colors, cx)),
                        )
                    })
                    .when(state.tab == ManageTab::Mod, |row| {
                        row.child(mod_updates::toolbar_button(
                            colors,
                            &version.path,
                            self.mod_update_instances.contains(&version.path),
                            cx,
                        ))
                    })
                    .when(can_restore_skin, |row| {
                        row.child(render_skin_default_restore(colors, cx))
                    })
                    .when(state.tab == ManageTab::ResourcePack, |row| {
                        row.child(render_pack_subtype_switch(colors, state, cx))
                    })
                    .when(scoped, |row| {
                        row.child(render_gdk_dropdown(colors, state, cx))
                    }),
            )
            .child(actions.ml_auto());

        let content = if self.game_root.is_none()
            && !matches!(
                state.tab,
                ManageTab::Mod
                    | ManageTab::Overview
                    | ManageTab::Statistics
                    | ManageTab::VersionSettings
            )
            && let Some(error) = &state.version_config_error
        {
            empty_state(
                colors,
                "images/manage/empty.svg",
                t!("common.error"),
                error.clone(),
            )
            .into_any_element()
        } else if (self.game_root.is_none()
            && !matches!(
                state.tab,
                ManageTab::Mod
                    | ManageTab::Overview
                    | ManageTab::Statistics
                    | ManageTab::VersionSettings
            )
            && state.version_config_loading)
            || (version.is_gdk() && is_gdk_user_scoped_tab(state.tab) && state.gdk_users_loading)
        {
            render_tab_loading(colors, state.tab, window.viewport_size(), cx)
        } else {
            match state.tab {
                ManageTab::Overview | ManageTab::Statistics | ManageTab::VersionSettings => {
                    unreachable!("handled before rendering the asset toolbar")
                }
                ManageTab::Mod | ManageTab::ResourcePack | ManageTab::Map => render_asset_list(
                    colors,
                    version,
                    state,
                    filtered_assets,
                    &self.asset_scroll_handle,
                    window,
                    cx,
                ),
                ManageTab::Cape if !version_settings::supports_capes(version) => {
                    let _i18n = cx.global::<I18n>().clone();
                    empty_state(
                        colors,
                        "images/manage/empty.svg",
                        t!("ManagePage.capes_unsupported"),
                        t!("ManagePage.capes_unsupported_hint"),
                    )
                    .into_any_element()
                }
                ManageTab::Cape | ManageTab::SkinPack => render_skin_pack_management(
                    colors,
                    version,
                    state,
                    filtered_assets,
                    &self.asset_scroll_handle,
                    appearance_selecting,
                    window,
                    cx,
                ),
                ManageTab::Screenshot => render_screenshot_list(
                    colors,
                    &i18n,
                    version,
                    state,
                    filtered_screenshots,
                    &self.screenshot_scroll_handle,
                    window,
                    cx,
                ),
                ManageTab::Server => render_server_list(
                    colors,
                    version,
                    state,
                    filtered_servers,
                    &self.server_scroll_handle,
                    window,
                    cx,
                ),
            }
        };

        // Give the virtual list a definite viewport, even when the toolbar
        // wraps. The probe reads its real top in window coordinates, not the
        // list's intrinsic height (which can extend below the painted clip).
        let tab = state.tab;
        let viewport = window.viewport_size();
        let top = self
            .asset_viewport_top
            .filter(|(measured_tab, _)| *measured_tab == tab)
            .map(|(_, top)| top)
            .unwrap_or(
                px(230.) + crate::ui::components::page_shell::compact_chrome_extra(viewport.width),
            );
        let height = (viewport.height
            - top
            - crate::ui::components::page_shell::PAGE_INSET_BOTTOM
            - px(14.))
        .max(px(0.));
        let owner = cx.entity().downgrade();
        let viewport_probe = move || {
            bounds_observer(move |bounds, _, cx| {
                let sample = Some((tab, bounds.top()));
                let Some(parent) = owner.upgrade() else {
                    return;
                };
                if parent.read(cx).asset_viewport_top == sample {
                    return;
                }
                cx.defer(move |cx| {
                    if cx.global::<ManagePageState>().tab != tab {
                        return;
                    }
                    parent.update(cx, |this, cx| {
                        if this.asset_viewport_top != sample {
                            this.asset_viewport_top = sample;
                            this.tab_body_view.update(cx, |_, cx| cx.notify());
                        }
                    });
                });
            })
            .absolute()
            .inset_0()
        };
        let content = v_stack()
            .w_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .flex_none()
            .h(height)
            .overflow_hidden()
            .child(content);

        frame(
            v_stack()
                .flex_1()
                .min_h(px(0.))
                .overflow_hidden()
                .gap(px(8.))
                .when(
                    !matches!(state.tab, ManageTab::Overview | ManageTab::Statistics),
                    |container| {
                        container.child(div().relative().child(toolbar).when(
                            (self.game_root.is_none()
                                && !matches!(
                                    state.tab,
                                    ManageTab::Mod
                                        | ManageTab::Overview
                                        | ManageTab::Statistics
                                        | ManageTab::VersionSettings
                                ))
                                || (version.is_gdk()
                                    && is_gdk_user_scoped_tab(state.tab)
                                    && state.gdk_users_loading),
                            |this| this.child(div().absolute().inset_0().occlude()),
                        ))
                    },
                )
                .when(
                    state.tab == ManageTab::Mod && !state.selected_asset_keys.is_empty(),
                    |container| container.child(render_mod_batch_actions(colors, state, cx)),
                )
                .child(
                    v_stack()
                        .flex_1()
                        .min_h(px(0.))
                        .min_w(px(0.))
                        .id("manage-content")
                        .relative()
                        .overflow_hidden()
                        .child(viewport_probe())
                        .child(paint(content.into_any_element())),
                )
                .into_any_element(),
        )
    }
}
