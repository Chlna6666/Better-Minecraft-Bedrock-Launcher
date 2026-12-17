use super::*;

impl MainWindowView {
    fn sync_route_navigation(&mut self, route: &RouteTarget, cx: &mut Context<Self>) {
        let index = route.visual_index(cx);
        cx.update_global(|nav: &mut AppChromeState, _cx| {
            nav.navigate(index);
        });
    }

    fn on_route_changed_cleanup(
        &mut self,
        previous_route: Option<&RouteTarget>,
        route: &RouteTarget,
        cx: &mut Context<Self>,
    ) {
        if previous_route == Some(&RouteTarget::Builtin(AppRoute::Download))
            && !matches!(route, RouteTarget::Builtin(AppRoute::Download))
        {
            cx.update_global(
                |state: &mut crate::ui::views::download::state::DownloadPageState, _cx| {
                    state.curseforge_mod_page_open = false;
                    state.curseforge_mod_page_loading = false;
                    state.curseforge_mod_page_error = None;
                    state.curseforge_mod_page_mod_id = None;
                    state.curseforge_mod_page_mod = None;
                    state.set_mod_page_description(SharedString::from(""));
                    state.curseforge_install_open = false;
                },
            );
        }

        if previous_route == Some(&RouteTarget::Diagnostics) && *route != RouteTarget::Diagnostics {
            crate::ui::views::settings::close_diagnostics_tools(cx);
        }

        if matches!(previous_route, Some(RouteTarget::Diagnostics | RouteTarget::Tools)) {
            crate::ui::views::tools::close_console(cx);
            if cx.global::<crate::ui::state::diagnostics::DiagnosticsState>().tools_console_logs_here {
                cx.update_global(|state: &mut crate::ui::state::diagnostics::DiagnosticsState, _| {
                    state.tools_console_logs_here = false;
                });
                crate::ui::views::settings::close_diagnostics_tools(cx);
            }
        }
        let window_id = self.window_id;
        cx.update_global(
            |state: &mut crate::ui::components::dropdown::DropdownOverlayState, _cx| {
                state.clear_for_window(window_id);
            },
        );
        let recent_target = self.recent_page_target.clone();
        self.evict_nonresident_pages(route, recent_target.as_ref(), cx);
    }

    fn on_route_changed_registry(&mut self, route: &RouteTarget, cx: &mut Context<Self>) {
        self.ensure_page_view(route, cx);
        self.sync_page_active_flags(route, cx);
    }

    fn on_route_changed_bootstrap(&mut self, route: &RouteTarget, cx: &mut Context<Self>) {
        if *route == RouteTarget::Diagnostics {
            self.ensure_settings_loaded(cx);
        }
        let RouteTarget::Builtin(route) = route else {
            return;
        };

        if *route == AppRoute::Settings {
            self.ensure_settings_loaded(cx);
        }

        self.ensure_route_page_data_loaded(*route, cx);
    }

    pub(super) fn handle_route_change(&mut self, route: RouteTarget, cx: &mut Context<Self>) {
        let previous_route = self.last_route_for_side_effects.take();

        if previous_route.as_ref() != Some(&route) {
            // A -> B keeps A hot; A -> B -> C evicts A and keeps B. The policy lives entirely in
            // MainWindowView so ordinary page code remains unaware of cache residency.
            self.recent_page_target = previous_route.clone();
            self.route_transition_started_at = Some(Instant::now());
            self.sync_route_navigation(&route, cx);
            self.on_route_changed_cleanup(previous_route.as_ref(), &route, cx);
            self.on_route_changed_registry(&route, cx);
            self.on_route_changed_bootstrap(&route, cx);
            let now = Instant::now();
            let debug_enabled = cx.global::<DebugState>().enabled;
            let update_render_state = self.read_update_render_state(now, debug_enabled, cx);
            if self.sync_animation_policy(&update_render_state, cx) {
                cx.notify();
            }
        } else {
            if let RouteTarget::Builtin(route) = route {
                self.ensure_route_page_data_loaded(route, cx);
            }
        }

        self.last_route_for_side_effects = Some(route);
    }
}
