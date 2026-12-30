use super::*;

impl Window {
    /// Read information about the GPU backing this window.
    /// Currently returns None on Mac and Windows.
    pub fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.platform_window.gpu_specs()
    }

    /// Check if the platform window is maximized
    /// On some platforms (namely Windows) this is different than the bounds being the size of the display
    pub fn is_maximized(&self) -> bool {
        self.platform_window.is_maximized()
    }

    /// Returns whether the platform window is currently minimized.
    pub fn is_minimized(&self) -> bool {
        self.platform_window.is_minimized()
    }

    /// Focus the current window and bring it to the foreground at the platform level.
    pub fn activate_window(&self) {
        self.platform_window.activate();
    }

    /// Minimize the current window at the platform level.
    pub fn minimize_window(&self) {
        self.platform_window.minimize();
    }

    /// Maximize the current window at the platform level.
    pub fn maximize_window(&self) {
        self.platform_window.maximize();
    }

    /// Restore the current window from maximized or minimized state at the platform level.
    pub fn restore_window(&self) {
        self.platform_window.restore();
    }

    /// Show the current window at the platform level.
    pub fn show_window(&self) {
        self.platform_window.show();
    }

    /// Hide the current window at the platform level.
    pub fn hide_window(&self) {
        self.platform_window.hide_window();
    }

    /// Toggle full screen status on the current window at the platform level.
    pub fn toggle_fullscreen(&self) {
        self.platform_window.toggle_fullscreen();
    }

    /// Returns whether or not the window is currently fullscreen
    pub fn is_fullscreen(&self) -> bool {
        self.platform_window.is_fullscreen()
    }

    /// Toggle zoom on the window.
    pub fn zoom_window(&self) {
        self.platform_window.zoom();
    }

    /// Returns the bounds of the current window in the global coordinate space, which could span across multiple displays.
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.record_viewport_dependency();
        self.platform_window.bounds()
    }

    /// Set the content size of the window.
    pub fn resize(&mut self, size: Size<Pixels>) {
        self.platform_window.resize(size);
    }

    /// Requests that the window move to `origin` in the same global coordinate
    /// space returned by [`Window::bounds`].
    ///
    /// Returns `true` when the platform accepted the request. Some platforms,
    /// including Wayland and headless environments, do not support positioning
    /// top-level windows and return `false`.
    pub fn set_window_origin(&mut self, origin: Point<Pixels>) -> bool {
        self.platform_window.set_window_origin(origin)
    }

    /// Return the `WindowBounds` to indicate that how a window should be opened
    /// after it has been closed
    pub fn window_bounds(&self) -> WindowBounds {
        self.record_viewport_dependency();
        self.platform_window.window_bounds()
    }

    /// Return the `WindowBounds` excluding insets (Wayland and X11)
    pub fn inner_window_bounds(&self) -> WindowBounds {
        self.record_viewport_dependency();
        self.platform_window.inner_window_bounds()
    }

    /// request a certain window decoration (Wayland)
    pub fn request_decorations(&self, decorations: WindowDecorations) {
        self.platform_window.request_decorations(decorations);
    }

    /// Start a window resize operation (Wayland)
    pub fn start_window_resize(&self, edge: ResizeEdge) {
        self.platform_window.start_window_resize(edge);
    }

    /// Opens the native title bar context menu, useful when implementing client side decorations (Wayland and X11)
    pub fn show_window_menu(&self, position: Point<Pixels>) {
        self.platform_window.show_window_menu(position)
    }

    /// Tells the compositor to take control of window movement (Wayland and X11)
    ///
    /// Events may not be received during a move operation.
    pub fn start_window_move(&self) {
        self.platform_window.start_window_move()
    }

    /// When using client side decorations, set this to the width of the invisible decorations (Wayland and X11)
    pub fn set_client_inset(&mut self, inset: Pixels) {
        self.client_inset = Some(inset);
        self.platform_window.set_client_inset(inset);
    }

    /// Returns the client_inset value by [`Self::set_client_inset`].
    pub fn client_inset(&self) -> Option<Pixels> {
        self.client_inset
    }

    /// Returns whether the title bar window controls need to be rendered by the application (Wayland and X11)
    pub fn window_decorations(&self) -> Decorations {
        self.platform_window.window_decorations()
    }

    /// Returns which window controls are currently visible (Wayland)
    pub fn window_controls(&self) -> WindowControls {
        self.platform_window.window_controls()
    }

    /// Updates the window's title at the platform level.
    pub fn set_title(&mut self, title: &str) {
        self.platform_window.set_title(title);
    }

    /// Sets the application identifier.
    pub fn set_app_id(&mut self, app_id: &str) {
        self.platform_window.set_app_id(app_id);
    }

    /// Requests a native window material without capturing the desktop.
    ///
    /// Unsupported materials fall back to native blur, then plain transparency. The system may
    /// override the visible material; use [`Self::effective_background_appearance`] to query the
    /// mode accepted by the backend. This does not change the window's application content.
    pub fn set_background_appearance(&self, background_appearance: WindowBackgroundAppearance) {
        self.platform_window
            .set_background_appearance(background_appearance);
    }

    /// Returns the requested window material, including requests that required a fallback.
    pub fn background_appearance(&self) -> WindowBackgroundAppearance {
        self.platform_window.background_appearance()
    }

    /// Returns native materials currently advertised by this window's backend.
    pub fn background_capabilities(&self) -> WindowBackgroundCapabilities {
        self.platform_window.background_capabilities()
    }

    /// Returns the native material accepted by the backend, after capability/error fallback.
    ///
    /// This reports platform state, not a pixel measurement. The compositor retains control of
    /// material appearance and can suppress it according to system policy.
    pub fn effective_background_appearance(&self) -> WindowBackgroundAppearance {
        self.platform_window.effective_background_appearance()
    }

    /// Mark the window as dirty at the platform level.
    pub fn set_window_edited(&mut self, is_edited: bool) {
        self.platform_window.set_edited(is_edited);
    }

    /// Determine the display on which the window is visible.
    pub fn display(&self, cx: &App) -> Option<Rc<dyn PlatformDisplay>> {
        cx.platform
            .displays()
            .into_iter()
            .find(|display| Some(display.id()) == self.display_id)
    }

    /// Show the platform character palette.
    pub fn show_character_palette(&self) {
        self.platform_window.show_character_palette();
    }

    /// Updates the IME panel position suggestions for languages like japanese, chinese.
    pub fn invalidate_character_coordinates(&self) {
        self.on_next_frame(|window, cx| {
            if let Some(mut input_handler) = window.platform_window.take_input_handler() {
                if let Some(bounds) = input_handler.selected_bounds(window, cx) {
                    window.platform_window.update_ime_position(bounds);
                }
                window.platform_window.set_input_handler(input_handler);
            }
        });
    }

    /// Publish the logical selection of the committed text handler. Native
    /// candidates must follow the insertion point, not a compositor animation
    /// of the painted caret. Do this only after a successful UI commit.
    pub(super) fn publish_ime_geometry(&mut self, cx: &mut App) {
        if !self.platform_window.tracks_ime_geometry() {
            return;
        }
        if !self.active.get()
            || self.focus.is_none()
            || self.rendered_frame.focus != self.focus
        {
            self.platform_window.clear_ime_position();
            return;
        }
        let bounds = self.platform_window.take_input_handler().and_then(|mut handler| {
            let bounds = handler.selected_bounds(self, cx);
            self.platform_window.set_input_handler(handler);
            bounds
        });
        if let Some(bounds) = bounds {
            self.platform_window.update_ime_position(bounds);
        } else {
            self.platform_window.clear_ime_position();
        }
    }

    /// Performs the platform titlebar double-click action.
    ///
    /// On macOS this follows the user's system titlebar preference. Other platforms toggle
    /// maximized/restored state.
    pub fn titlebar_double_click(&self) {
        self.platform_window.titlebar_double_click();
    }

    /// Returns the window's title at the platform level.
    /// This is macOS specific.
    pub fn title(&self) -> String {
        self.platform_window.title()
    }

    /// Returns a list of all tabbed windows and their titles.
    /// This is macOS specific.
    pub fn tabbed_windows(&self) -> Option<Vec<WindowTab>> {
        self.platform_window.tabbed_windows()
    }

    /// Returns the tab bar visibility.
    /// This is macOS specific.
    pub fn tab_bar_visible(&self) -> bool {
        self.platform_window.tab_bar_visible()
    }

    /// Merges all open windows into a single tabbed window.
    /// This is macOS specific.
    pub fn merge_all_windows(&self) {
        self.platform_window.merge_all_windows()
    }

    /// Moves the tab to a new containing window.
    /// This is macOS specific.
    pub fn move_tab_to_new_window(&self) {
        self.platform_window.move_tab_to_new_window()
    }

    /// Shows or hides the window tab overview.
    /// This is macOS specific.
    pub fn toggle_window_tab_overview(&self) {
        self.platform_window.toggle_window_tab_overview()
    }

    /// Sets the tabbing identifier for the window.
    /// This is macOS specific.
    pub fn set_tabbing_identifier(&self, tabbing_identifier: Option<String>) {
        self.platform_window
            .set_tabbing_identifier(tabbing_identifier)
    }
}
