use super::*;

impl MainWindowView {
    pub(super) fn sync_page_active_flags(&mut self, route: &RouteTarget, cx: &mut Context<Self>) {
        if let Some(view) = &self.account_page_view {
            let active = matches!(route, RouteTarget::Builtin(AppRoute::Account));
            view.update(cx, |view, cx| view.set_active(active, cx));
        }
        let home_page_active = matches!(route, RouteTarget::Builtin(AppRoute::Home));
        if let Some(view) = &self.home_page_view {
            let _ = view.update(cx, |view, cx| {
                view.set_active(home_page_active, cx);
                Ok::<(), anyhow::Error>(())
            });
        }

        let download_page_active = matches!(route, RouteTarget::Builtin(AppRoute::Download));
        if let Some(view) = &self.download_page_view {
            let _ = view.update(cx, |view, cx| {
                view.set_active(download_page_active, cx);
                Ok::<(), anyhow::Error>(())
            });
        }

        let manage_page_active = matches!(route, RouteTarget::Builtin(AppRoute::Manage));
        if let Some(view) = &self.manage_page_view {
            let _ = view.update(cx, |view, cx| {
                view.set_active(manage_page_active, cx);
                Ok::<(), anyhow::Error>(())
            });
        }

        let tasks_page_active = matches!(route, RouteTarget::Builtin(AppRoute::Tasks));
        if let Some(view) = &self.tasks_page_view {
            let _ = view.update(cx, |view, cx| {
                view.set_active(tasks_page_active, cx);
                Ok::<(), anyhow::Error>(())
            });
        }

        let settings_page_active = matches!(route, RouteTarget::Builtin(AppRoute::Settings));
        if let Some(view) = &self.settings_page_view {
            let _ = view.update(cx, |view, cx| {
                view.set_active(settings_page_active, self.recent_page_target.as_ref(), cx);
                Ok::<(), anyhow::Error>(())
            });
        }
    }

    pub(super) fn ensure_builtin_page(&mut self, route: AppRoute, cx: &mut Context<Self>) {
        match route {
            AppRoute::Account => {
                let _ = get_or_create_page_view(&mut self.account_page_view, cx, |cx| {
                    cx.new(chrome::auth::AccountPage::new)
                });
            }
            AppRoute::Home => {
                if self.home_page_view.is_none() {
                    self.home_page_view = Some(cx.new(|cx| {
                        crate::ui::views::home::HomePageView::new(cx)
                    }));
                }
            }
            AppRoute::Download => {
                let _ = get_or_create_page_view(&mut self.download_page_view, cx, |cx| {
                    cx.new(crate::ui::views::download::DownloadPageView::new)
                });
            }
            AppRoute::Manage => {
                let _ = get_or_create_page_view(&mut self.manage_page_view, cx, |cx| {
                    cx.new(crate::ui::views::manage::ManagePageView::new)
                });
            }
            AppRoute::Tasks => {
                let _ = get_or_create_page_view(&mut self.tasks_page_view, cx, |cx| {
                    cx.new(crate::ui::views::tasks::TasksPageView::new)
                });
            }
            AppRoute::Settings => {
                let _ = get_or_create_page_view(&mut self.settings_page_view, cx, |cx| {
                    cx.new(crate::ui::views::settings::SettingsPageView::new)
                });
            }
        }
    }

    pub(super) fn prewarm_page(&mut self, route: AppRoute, cx: &mut Context<Self>) {
        let current_route = crate::ui::navigation::current_route_target(cx);
        let target = RouteTarget::Builtin(route);
        if current_route == target {
            self.ensure_builtin_page(route, cx);
            self.sync_page_active_flags(&current_route, cx);
            return;
        }

        if self.recent_page_target.is_some() {
            return;
        }

        self.ensure_builtin_page(route, cx);
        self.recent_page_target = Some(target.clone());
        self.evict_nonresident_pages(&current_route, Some(&target), cx);
        self.sync_page_active_flags(&current_route, cx);
    }

    fn plugin_key_matches_target(key: &(String, String), target: &RouteTarget) -> bool {
        matches!(
            target,
            RouteTarget::Plugin { plugin_id, page_id } | RouteTarget::Tool { plugin_id, page_id }
                if &key.0 == plugin_id && &key.1 == page_id
        )
    }

    pub(super) fn ensure_page_view(&mut self, target: &RouteTarget, cx: &mut Context<Self>) {
        match target {
            RouteTarget::Tools | RouteTarget::Diagnostics => {}
            RouteTarget::Builtin(route) => {
                self.ensure_builtin_page(*route, cx);
            }
            RouteTarget::Plugin { plugin_id, page_id } | RouteTarget::Tool { plugin_id, page_id } => {
                let key = (plugin_id.clone(), page_id.clone());
                if self.plugin_page_key.as_ref() == Some(&key) {
                    return;
                }

                if self.recent_plugin_page_key.as_ref() == Some(&key) {
                    std::mem::swap(
                        &mut self.plugin_page_view,
                        &mut self.recent_plugin_page_view,
                    );
                    std::mem::swap(&mut self.plugin_page_key, &mut self.recent_plugin_page_key);
                    return;
                }

                let previous_plugin = self
                    .plugin_page_key
                    .take()
                    .zip(self.plugin_page_view.take());
                if let Some((previous_key, previous_view)) = previous_plugin {
                    if self.recent_page_target.as_ref().is_some_and(|target| {
                        Self::plugin_key_matches_target(&previous_key, target)
                    }) {
                        self.recent_plugin_page_key = Some(previous_key);
                        self.recent_plugin_page_view = Some(previous_view);
                    }
                }

                self.plugin_page_view = Some(cx.new(|cx| {
                    crate::ui::views::plugin::PluginPageView::new(
                        plugin_id.clone(),
                        page_id.clone(),
                        cx,
                    )
                }));
                self.plugin_page_key = Some(key);
            }
        }
    }

    pub(super) fn install_reactors(&mut self, cx: &mut Context<Self>) {
        #[cfg(any(windows, target_os = "linux"))]
        self._reactor_subscriptions.push(
            cx.observe_global::<crate::ui::onboarding::state::OnboardingTourState>(|_, cx| cx.notify()),
        );
        #[cfg(windows)]
        {
            self._reactor_subscriptions.push(
                cx.observe_global::<crate::ui::onboarding::uwp_safety::UwpSafetyGuideState>(|_, cx| cx.notify()),
            );
        }
        let mut import_view = cx
            .global::<crate::ui::state::import::ImportOverlayState>()
            .entity_in(self.window_id);
        self._reactor_subscriptions.push(
            cx.observe_global::<crate::ui::state::import::ImportOverlayState>(move |this, cx| {
                let next = cx.global::<crate::ui::state::import::ImportOverlayState>()
                    .entity_in(this.window_id);
                if import_view != next {
                    import_view = next;
                    cx.notify();
                }
            }),
        );
        self._reactor_subscriptions.push(
            cx.observe_global::<crate::ui::state::bedrock_auth::BedrockAuthState>(|this, cx| {
                if this.account_page_view.as_ref().is_some_and(|page| page.read(cx).is_active()) {
                    cx.notify();
                }
            }),
        );

        self._route_subscriptions
            .push(cx.observe_global::<gpui_router::RouterState>(|this, cx| {
                let route = crate::ui::navigation::current_route_target(cx);
                let route_changed = this.last_route_for_side_effects.as_ref() != Some(&route);
                // RouterState also publishes same-route history changes. Keep the page-data
                // reconciliation, but only rebuild the root when the visible route changes.
                this.handle_route_change(route, cx);
                if route_changed {
                    cx.notify();
                }
            }));

        self._reactor_subscriptions
            .push(cx.observe_global::<UpdateState>(|this, cx| {
                let now = Instant::now();
                let changed = this.sync_update_state(now, cx)
                    | this.ensure_update_download_listener(cx)
                    | this.sync_current_animation_policy(now, cx);
                let update_state = cx.global::<UpdateState>();
                let update_modal_needs_render =
                    update_state.modal_pending_open || update_state.should_render_modal(now);
                if changed || update_modal_needs_render {
                    cx.notify();
                }
            }));
        self._reactor_subscriptions
            .push(cx.observe_global::<DebugState>(|this, cx| {
                if this.sync_current_animation_policy(Instant::now(), cx) {
                    cx.notify();
                }
            }));
        self._reactor_subscriptions
            .push(cx.observe_global::<ThemeState>(|_this, cx| {
                cx.notify();
            }));
        self._reactor_subscriptions
            .push(cx.observe_global::<LauncherState>(|this, cx| {
                let now = Instant::now();
                let state = cx.global::<LauncherState>();
                let previous = this.launcher_snapshot.clone();
                let current = crate::ui::hooks::launcher::snapshot(cx);
                let changed = crate::ui::hooks::launcher::snapshot_changed(&previous, &current);
                if changed {
                    this.launcher_snapshot = Arc::new(current);
                }
                if (changed
                    && (previous.show_modal
                        || previous.modal_visible
                        || state.show_modal
                        || state.modal_visible))
                    || state.is_modal_animating(now)
                {
                    cx.notify();
                }
            }));
        #[cfg(target_os = "windows")]
        self._reactor_subscriptions.push(
            cx.observe_global::<crate::ui::state::launch_prereq::LaunchPrereqState>(|_, cx| {
                // Also repaint the transition out of a blocker after cancel or repair.
                cx.notify();
            }),
        );
        #[cfg(target_os = "linux")]
        self._reactor_subscriptions.push(
            cx.observe_global::<crate::ui::state::linux_runtime::LinuxRuntimeState>(|_this, cx| {
                cx.notify();
            }),
        );
        self._reactor_subscriptions.push(
            cx.observe_global::<crate::ui::state::diagnostics::DiagnosticsState>(|this, cx| {
                let state = cx.global::<crate::ui::state::diagnostics::DiagnosticsState>();
                let signature = (
                    state
                        .pending_report
                        .as_ref()
                        .map(|report| report.id.clone()),
                    state.active_operation_report_id().map(str::to_owned),
                    state.submitting_sentry,
                    state.auto_report_attempted,
                );
                let changed = this.last_diagnostics_render_signature != signature;
                if changed {
                    this.last_diagnostics_render_signature = signature;
                    this.diagnostics_visible = state.has_visible_report();
                }
                if changed || matches!(crate::ui::navigation::current_route_target(cx), RouteTarget::Diagnostics | RouteTarget::Tools) {
                    cx.notify();
                }
            }),
        );
        let toast_window_id = gpui::WindowId::from(self.window_id);
        let mut toast_revision = crate::ui::components::toast::window_content_revision(
            toast_window_id,
            cx.global::<crate::ui::components::toast::ToastState>(),
        );
        self._reactor_subscriptions.push(
            cx.observe_global::<crate::ui::components::toast::ToastState>(move |_this, cx| {
                let next_revision = crate::ui::components::toast::window_content_revision(
                    toast_window_id,
                    cx.global::<crate::ui::components::toast::ToastState>(),
                );
                if toast_revision != next_revision {
                    toast_revision = next_revision;
                    cx.notify();
                }
            }),
        );
        self._reactor_subscriptions.push(
            cx.observe_global::<crate::plugins::runtime::PluginRegistry>(|_this, cx| {
                use crate::ui::navigation::{self, RouteTarget};
                let raw = RouteTarget::from_pathname(&gpui_router::use_location(cx).pathname);
                let route = navigation::resolve_tool_route(raw.clone(), cx);
                if raw != route && matches!(raw, RouteTarget::Tool { .. } | RouteTarget::Tools) {
                    navigation::navigate_target(cx, route);
                }
                cx.notify();
            }),
        );
        self._reactor_subscriptions.push(
            cx.observe_global::<crate::ui::views::settings::state::SettingsPageState>(
                move |this, cx| {
                    let visible = page_overlay::settings_visible(
                        cx.global::<crate::ui::views::settings::state::SettingsPageState>(),
                    );
                    let changed = this.settings_overlay_active != visible;
                    this.settings_overlay_active = visible;
                    let route = crate::ui::navigation::current_route_target(cx);
                    if route == RouteTarget::Diagnostics
                        || (route == RouteTarget::Tools && cx.global::<crate::ui::state::diagnostics::DiagnosticsState>().tools_console_logs_here)
                        || (changed && crate::ui::navigation::current_route(cx) == AppRoute::Settings)
                    {
                        cx.notify();
                    }
                },
            ),
        );
        self._reactor_subscriptions
            .push(cx.observe_global::<AgreementState>(|this, cx| {
                let next = this.read_agreement_render_state(cx);
                let was_visible = this.agreement_render_state.visible;
                let changed = was_visible != next.visible
                    || this.agreement_render_state.accept_unlocked != next.accept_unlocked
                    || !Arc::ptr_eq(&this.agreement_render_state.document, &next.document);
                if changed {
                    let visible = next.visible;
                    this.agreement_render_state = Arc::new(next);
                    if was_visible || visible {
                        cx.notify();
                    }
                }
            }));
        #[cfg(windows)]
        self._reactor_subscriptions.push(cx.observe_global::<
            crate::ui::overlays::storage_migration::StorageMigrationState,
        >(|_, cx| cx.notify()));
        self._reactor_subscriptions
            .push(cx.observe_global::<I18n>(|this, cx| {
                let locale_code = cx.global::<I18n>().locale().code().to_string();
                let agreement_visible = cx.update_global(|agreement: &mut AgreementState, _cx| {
                    let _ = agreement.document(&locale_code);
                    agreement.is_visible()
                });
                if agreement_visible {
                    this.agreement_render_state = Arc::new(this.read_agreement_render_state(cx));
                    cx.notify();
                }
            }));
    }

    pub(super) fn install_window_observers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._window_subscriptions
            .push(cx.observe_window_bounds(window, |this, window, cx| {
                this.maybe_request_memory_maintenance_on_minimize(window, cx);
                if cx.global::<DebugState>().enabled {
                    crate::ui::window::debug::state::record_main_window_geometry(window);
                }
            }));
        self._window_subscriptions
            .push(cx.observe_window_activation(window, |this, window, cx| {
                this.maybe_request_memory_maintenance_on_minimize(window, cx);
                if this.sync_current_animation_policy(Instant::now(), cx) {
                    cx.notify();
                }
            }));
        self.maybe_request_memory_maintenance_on_minimize(window, cx);
        if cx.global::<DebugState>().enabled {
            crate::ui::window::debug::state::record_main_window_geometry(window);
        }
    }

    pub(super) fn release_download_page(&mut self, cx: &mut Context<Self>) {
        let has_page_resources = self.download_page_view.is_some()
            || self.download_controls_initialized
            || !self.download_controls_subscriptions.is_empty()
            || self.download_prefs_last_save.is_some();
        let has_route_state = cx.read_global(
            |state: &crate::ui::views::download::state::DownloadPageState, _cx| {
                state.has_releasable_route_state()
            },
        );
        if !has_page_resources && !has_route_state {
            return;
        }

        clear_optional_page_view(&mut self.download_page_view);
        self.download_controls_initialized = false;
        self.download_controls_subscriptions.clear();
        self.download_overlay_active = page_overlay::download_visible(
            cx.global::<crate::ui::views::download::state::DownloadPageState>(),
        );
        self.download_prefs_last_save = None;
        if !has_route_state {
            return;
        }

        cx.update_global(
            |state: &mut crate::ui::views::download::state::DownloadPageState, cx| {
                let mods_before = state.curseforge_mods.len();
                let categories_before = state.curseforge_categories.len();
                let versions_before = state.curseforge_versions.len();
                let game_versions_before = state.versions.len();
                state.release_curseforge_tab_state(cx);
                state.release_native_mod_state();
                state.search_input = None;
                state.page_jump = None;
                state.search_query = SharedString::from("");
                state.set_page_index(0);
                state.tab = crate::ui::views::download::state::DownloadTab::Game;
                state.tab_fade_started_at = None;
                trace!(
                    "release download page game_versions={} mods={} categories={} versions={}",
                    game_versions_before, mods_before, categories_before, versions_before
                );
            },
        );
    }

    pub(super) fn release_manage_page(&mut self, cx: &mut Context<Self>) {
        let has_page_resources = self.manage_page_view.is_some()
            || self.manage_controls_initialized
            || !self.manage_controls_subscriptions.is_empty();
        let has_route_state = cx.read_global(
            |state: &crate::ui::views::manage::state::ManagePageState, _cx| {
                state.has_releasable_route_state()
            },
        );
        if !has_page_resources && !has_route_state {
            return;
        }

        clear_optional_page_view(&mut self.manage_page_view);
        self.manage_controls_initialized = false;
        self.manage_controls_subscriptions.clear();
        if !has_route_state {
            return;
        }

        cx.update_global(
            |state: &mut crate::ui::views::manage::state::ManagePageState, _cx| {
                state.search_input = None;
                state.release_route_state();
            },
        );
    }

    pub(super) fn release_settings_page(&mut self, cx: &mut Context<Self>) {
        let has_page_resources = self.settings_page_view.is_some()
            || self.settings_controls_initialized
            || !self.settings_controls_subscriptions.is_empty()
            || self.settings_load_started;
        let has_route_state = cx.read_global(
            |state: &crate::ui::views::settings::state::SettingsPageState, _cx| {
                state.has_releasable_route_state()
            },
        );
        if !has_page_resources && !has_route_state {
            return;
        }

        clear_optional_page_view(&mut self.settings_page_view);
        self.settings_controls_initialized = false;
        self.settings_controls_subscriptions.clear();
        self.settings_load_started = false;
        if !has_route_state {
            return;
        }

        cx.update_global(
            |state: &mut crate::ui::views::settings::state::SettingsPageState, cx| {
                crate::ui::views::settings::commit_background_preview(state, cx);
                state.release_route_state();
            },
        );
    }

    pub(super) fn release_home_page(&mut self) {
        clear_optional_page_view(&mut self.home_page_view);
    }

    pub(super) fn release_tasks_page(&mut self) {
        clear_optional_page_view(&mut self.tasks_page_view);
    }

    pub(super) fn release_plugin_page(&mut self) {
        clear_optional_page_view(&mut self.plugin_page_view);
        self.plugin_page_key = None;
    }

    fn release_recent_plugin_page(&mut self) {
        clear_optional_page_view(&mut self.recent_plugin_page_view);
        self.recent_plugin_page_key = None;
    }

    pub(super) fn evict_nonresident_pages(
        &mut self,
        active_target: &RouteTarget,
        recent_target: Option<&RouteTarget>,
        cx: &mut Context<Self>,
    ) {
        let is_resident = |candidate: &RouteTarget| {
            candidate == active_target || recent_target.is_some_and(|recent| recent == candidate)
        };
        let keep_builtin = |route: AppRoute| is_resident(&RouteTarget::Builtin(route));

        if !keep_builtin(AppRoute::Home) {
            self.release_home_page();
        }
        if !keep_builtin(AppRoute::Download) {
            self.release_download_page(cx);
        }
        if !keep_builtin(AppRoute::Manage) {
            self.release_manage_page(cx);
        }
        if !keep_builtin(AppRoute::Tasks) {
            self.release_tasks_page();
        }
        if !keep_builtin(AppRoute::Settings) {
            self.release_settings_page(cx);
        }

        let plugin_is_resident = |key: &(String, String)| {
            Self::plugin_key_matches_target(key, active_target)
                || recent_target.is_some_and(|recent| Self::plugin_key_matches_target(key, recent))
        };
        if self
            .plugin_page_key
            .as_ref()
            .is_some_and(|key| !plugin_is_resident(key))
        {
            self.release_plugin_page();
        }
        if self
            .recent_plugin_page_key
            .as_ref()
            .is_some_and(|key| !plugin_is_resident(key))
        {
            self.release_recent_plugin_page();
        }
    }

    fn cache_agreement_document(cx: &mut Context<Self>) {
        let locale_code = cx.global::<I18n>().locale().code().to_string();
        cx.update_global(|agreement: &mut AgreementState, _cx| {
            let _document = agreement.document(&locale_code);
        });
    }

    fn schedule_startup_deferred_work(
        &mut self,
        startup_check_updates: bool,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |handle, cx| {
            Timer::after(STARTUP_ROUTE_BOOTSTRAP_DELAY).await;

            match handle.update(cx, |this, cx| {
                this.startup_deferred_ready = true;
                info!(
                    "startup_trace: deferred_bootstrap t={:.3}ms phase=main_window",
                    startup_trace_elapsed_ms()
                );
                this.ensure_startup_route_bootstrapped(cx);
                Self::cache_agreement_document(cx);

                let now = Instant::now();
                let changed = this.sync_update_state(now, cx)
                    | this.ensure_update_download_listener(cx)
                    | this.sync_current_animation_policy(now, cx);
                if changed {
                    tracing::debug!("startup deferred work changed render state");
                }
                cx.notify();
            }) {
                Ok(()) => {}
                Err(error) => {
                    warn!("startup deferred work failed: {error:?}");
                    return Ok::<(), anyhow::Error>(());
                }
            }

            // About images load at their real target size when the user opens the page.
            Timer::after(STARTUP_TASKS_PREWARM_DELAY).await;
            if let Err(error) = handle.update(cx, |this, cx| {
                this.prewarm_page(AppRoute::Tasks, cx);
                tracing::debug!("startup interaction warmup scheduled: tasks_view=true");
            }) {
                warn!("startup tasks warmup failed: {error:?}");
            }

            if startup_check_updates {
                Timer::after(STARTUP_UPDATE_CHECK_DELAY).await;
                if let Err(error) = handle.update(cx, |_this, cx| {
                    MainWindowView::spawn_startup_update_check(true, cx);
                }) {
                    warn!("startup update check scheduling failed: {error:?}");
                }
            }

            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(crate) fn new(
        startup_check_updates: bool,
        switching: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = cx.global::<crate::ui::views::settings::state::SettingsPageState>();
        let background_option = settings.background_option.clone();
        let local_image_path = settings.local_image_path.clone();
        let network_image_url = settings.network_image_url.clone();

        let background_view = cx.new(|cx| {
            background::AppBackgroundView::new(
                background_option,
                local_image_path,
                network_image_url,
                cx,
            )
        });

        let launcher_snapshot = Arc::new(crate::ui::hooks::launcher::snapshot(cx));
        let diagnostics_state = cx.global::<crate::ui::state::diagnostics::DiagnosticsState>();
        let diagnostics_visible = diagnostics_state.has_visible_report();
        let diagnostics_signature = (
            diagnostics_state
                .pending_report
                .as_ref()
                .map(|report| report.id.clone()),
            diagnostics_state
                .active_operation_report_id()
                .map(str::to_owned),
            diagnostics_state.submitting_sentry,
            diagnostics_state.auto_report_attempted,
        );
        let agreement_render_state = Arc::new({
            let agreement = cx.global::<AgreementState>();
            AgreementRenderState {
                visible: agreement.is_visible(),
                document: agreement.cached_document(),
                scroll_handle: agreement.agreement_scroll_handle.clone(),
                accept_unlocked: agreement.accept_unlocked,
            }
        });
        let settings_overlay_active = page_overlay::settings_visible(
            cx.global::<crate::ui::views::settings::state::SettingsPageState>(),
        );
        let download_overlay_active = page_overlay::download_visible(
            cx.global::<crate::ui::views::download::state::DownloadPageState>(),
        );
        let mut this = Self {
            window_id: window.window_handle().window_id().as_u64(),
            background_view,
            dropdown_overlay_view: cx.new(|cx| {
                dropdown_overlay::DropdownOverlayView::new(
                    window.window_handle().window_id().as_u64(),
                    cx,
                )
            }),
            settings_overlay_view: cx
                .new(|cx| page_overlay::PageOverlayView::new(AppRoute::Settings, cx)),
            download_overlay_view: cx
                .new(|cx| page_overlay::PageOverlayView::new(AppRoute::Download, cx)),
            chrome_view: None,
            account_page_view: None,
            home_page_view: None,
            download_page_view: None,
            manage_page_view: None,
            settings_page_view: None,
            tasks_page_view: None,
            plugin_page_view: None,
            plugin_page_key: None,
            recent_plugin_page_view: None,
            recent_plugin_page_key: None,
            download_controls_initialized: false,
            download_controls_subscriptions: Vec::new(),
            download_overlay_active,
            settings_overlay_active,
            download_prefs_last_save: None,
            download_prefs_load_started: false,
            download_prefs_loaded: false,
            download_prefs_cache: None,
            download_curseforge_invalidate_seq_seen: 0,
            download_curseforge_invalidate_pending_seen: false,
            manage_controls_initialized: false,
            manage_controls_subscriptions: Vec::new(),
            settings_controls_initialized: false,
            settings_controls_subscriptions: Vec::new(),
            _route_subscriptions: Vec::new(),
            _reactor_subscriptions: Vec::new(),
            _window_subscriptions: Vec::new(),
            update_download_listener_running: false,
            launcher_snapshot,
            update_markdown_view: None,
            settings_load_started: false,
            background_animation_suppressed: false,
            last_route_for_side_effects: None,
            recent_page_target: None,
            route_transition_started_at: None,
            route_entrance: RouteEntrance::default(),
            startup_entrance: startup_entrance::Entrance::default(),
            startup_frame: startup_entrance::Frame::default(),
            runtime_font_logged: false,
            startup_route_bootstrapped: false,
            // Cold starts can defer the first page; a live switch cannot reveal an empty route.
            startup_deferred_ready: switching,
            was_window_minimized: false,
            last_diagnostics_render_signature: diagnostics_signature,
            diagnostics_visible,
            agreement_render_state,
            last_auth_blocked: None,
            startup_dialogs: startup_dialogs::Lane::default(),
            #[cfg(any(windows, target_os = "linux"))]
            bloader_update_offers: Vec::new(),
            #[cfg(any(windows, target_os = "linux"))]
            _bloader_update_listener: None,
            last_handled_game_launch: None,
            game_diagnostics_listener_installed: false,
        };

        if switching {
            this.startup_entrance.settle();
        }
        #[cfg(any(windows, target_os = "linux"))]
        {
            use crate::core::minecraft::launcher::bloader;
            // Subscribe before taking the initial snapshot so an offer posted
            // in between cannot be lost. Retain the task for this window's life.
            let mut receiver = bloader::subscribe_updates();
            this.bloader_update_offers = bloader::pending_updates();
            this._bloader_update_listener = Some(cx.spawn(async move |handle, cx| {
                loop {
                    match receiver.recv().await {
                        Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                    let offers = bloader::pending_updates();
                    if handle.update(cx, |this, cx| {
                        if this.bloader_update_offers != offers {
                            this.bloader_update_offers = offers;
                            cx.notify();
                        }
                    }).is_err() {
                        break;
                    }
                }
            }));
        }
        this.install_reactors(cx);
        this._reactor_subscriptions.push(cx.observe_global::<AppChromeState>(|this, cx| {
            if this.startup_entrance.sequence != cx.global::<AppChromeState>().startup_replay_sequence {
                cx.notify();
            }
        }));
        this.install_window_observers(window, cx);
        let _ = this.ensure_download_prefs_loaded(cx);
        if let Err(error) = crate::tasks::runtime::spawn_io(async {
            if let Err(error) = crate::tasks::runtime::blocking::run_io(
                crate::core::ui_prefs::load_map_viewer_window_prefs,
            )
            .await
            {
                tracing::warn!(%error, "map viewer window prefs preload failed");
            }
        }) {
            tracing::warn!(%error, "failed to schedule map viewer window prefs preload");
        }

        if cx.global::<AgreementState>().is_visible() {
            Self::cache_agreement_document(cx);
        }
        this.schedule_startup_deferred_work(startup_check_updates, cx);
        #[cfg(target_os = "linux")]
        crate::ui::hooks::use_linux_runtime::start_startup_check(cx);

        this
    }

    pub(super) fn notify_download_page(&self, cx: &mut App) {
        if let Some(view) = &self.download_page_view {
            notify_view(view, cx);
        }
    }

    pub(super) fn notify_manage_page(&self, cx: &mut App) {
        if let Some(view) = &self.manage_page_view {
            notify_view(view, cx);
        }
    }

    pub(super) fn notify_settings_page(&self, cx: &mut App) {
        if let Some(view) = &self.settings_page_view {
            notify_view(view, cx);
        }
    }

    pub(super) fn notify_home_page(&self, cx: &mut App) {
        if let Some(view) = &self.home_page_view {
            notify_view(view, cx);
        }
    }

    pub(super) fn notify_tasks_page(&self, cx: &mut App) {
        if let Some(view) = &self.tasks_page_view {
            notify_view(view, cx);
        }
    }

    pub(super) fn notify_all_page_views(&self, cx: &mut App) {
        self.notify_home_page(cx);
        self.notify_download_page(cx);
        self.notify_manage_page(cx);
        self.notify_settings_page(cx);
        self.notify_tasks_page(cx);
        if let Some(view) = &self.plugin_page_view {
            notify_view(view, cx);
        }
    }
}
