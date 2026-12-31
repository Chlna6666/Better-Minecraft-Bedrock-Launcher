use super::display::PlatformDisplay;
use super::frame::{
    ActivePresentationFrame, PlatformFrameRequest, PlatformFrameRequestSender, PlatformFrameResult,
    PresentationPacket, SceneAnimationCompletionSender,
};
use super::{
    ClipboardItem, CursorStyle, GlyphRasterization, Menu, MenuItem, OwnedMenu, PathPromptOptions,
    PlatformAtlas, PlatformInputHandler, PlatformKeyboardLayout, PlatformKeyboardMapper,
    PromptButton, PromptLevel,
};
#[cfg(any(test, feature = "test-support", feature = "bench-support"))]
use super::{TestDispatcher, TestWindow};
use crate::{
    Action, AnyWindowHandle, BackgroundExecutor, Bounds, Capslock, DevicePixels,
    DispatchEventResult, Font, FontId, FontMetrics, FontRun, ForegroundExecutor, GestureTuning,
    GlyphId, GpuSpecs, GpuiMemoryTrimLevel, Keymap, LineLayout, MissingGlyphSink, Modifiers,
    Pixels, PlatformInput, Point, RenderGlyphParams, ShapedGlyph, ShapedRun, SharedString, Size,
    Task, TaskLabel, WindowAppearance, WindowBackgroundAppearance, WindowBounds, WindowControlArea,
    WindowControls, WindowDecorations, WindowParams, WindowTab, point, px, size,
    window::{Decorations, ResizeEdge},
};
use anyhow::Result;
use async_task::Runnable;
use futures::channel::oneshot;
use smallvec::SmallVec;
use std::borrow::Cow;
use std::time::{Duration, Instant};
use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

/// Parameters for GPUI's exterior client-decoration shadow, in logical pixels.
/// A native compositor extension may consume these without changing the titlebar.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClientWindowShadow {
    /// Corner radius of the window silhouette.
    pub radius: Pixels,
    /// Transparent resize margin / shadow padding.
    pub margin: Pixels,
    /// Gaussian blur radius.
    pub blur: Pixels,
    /// Offset of the shadow from the window.
    pub offset: Point<Pixels>,
    /// Opacity of the neutral black shadow.
    pub opacity: f32,
}

/// Whether the platform is currently presenting a window's frames.
///
/// This is separate from activation/focus: a visible inactive tool window can still need
/// presentation, while a minimized or occluded window should not consume animation cadence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowVisibility {
    /// At least part of the window is being presented.
    Visible,
    /// The platform is not presenting the window.
    Hidden,
}

impl WindowVisibility {
    /// Returns whether frames can currently be presented to the user.
    pub const fn is_visible(self) -> bool {
        matches!(self, Self::Visible)
    }
}

/// Platform-neutral presentation activity. Focus and visibility are
/// independent: a visible inactive window is not an occluded window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowActivity {
    /// Visible and focused.
    Foreground,
    /// Visible but unfocused; optional background redraw policy applies.
    #[default]
    Background,
    /// Not presented (hidden or occluded).
    Hidden,
    /// Explicit native minimization.
    Minimized,
}

impl WindowActivity {
    /// Classifies native window state, with minimization and visibility taking precedence over focus.
    pub const fn from_native(active: bool, visibility: WindowVisibility, minimized: bool) -> Self {
        if minimized { Self::Minimized }
        else if !visibility.is_visible() { Self::Hidden }
        else if active { Self::Foreground }
        else { Self::Background }
    }
    /// A presentation target is currently visible.
    pub const fn is_drawable(self) -> bool {
        matches!(self, Self::Foreground | Self::Background)
    }
    /// Foreground scheduling policy applies.
    pub const fn is_foreground(self) -> bool { matches!(self, Self::Foreground) }
    /// Native minimization, distinct from other visibility loss.
    pub const fn is_minimized(self) -> bool { matches!(self, Self::Minimized) }
    /// Background updates are opt-in and never override suspension.
    pub const fn allows_updates(self, background_enabled: bool) -> bool {
        self.is_foreground() || (matches!(self, Self::Background) && background_enabled)
    }
}

#[allow(missing_docs)]
pub trait Platform: 'static {
    /// Allows platform-specific native driver callbacks to run while the GPU owner shuts down.
    fn service_driver_messages(&self) {}
    fn background_executor(&self) -> BackgroundExecutor;
    fn foreground_executor(&self) -> ForegroundExecutor;
    fn text_system(&self) -> Arc<dyn PlatformTextSystem>;

    /// Returns platform-specific touch and fling feel constants.
    fn gesture_tuning(&self) -> GestureTuning {
        GestureTuning::default()
    }

    fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>);
    fn quit(&self);
    fn restart(&self, binary_path: Option<PathBuf>);
    fn activate(&self, ignoring_other_apps: bool);
    fn hide(&self);
    fn hide_other_apps(&self);
    fn unhide_other_apps(&self);

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>>;
    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>>;
    /// Registers a foreground callback indicating that connected displays may have changed.
    /// Calls may be spurious; GPUI rereads display bounds and refresh intervals.
    fn on_displays_changed(&self, callback: Box<dyn FnMut()>);
    fn active_window(&self) -> Option<AnyWindowHandle>;
    fn window_stack(&self) -> Option<Vec<AnyWindowHandle>> {
        None
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        options: WindowParams,
    ) -> anyhow::Result<Box<dyn PlatformWindow>>;

    /// Returns the appearance of the application's windows.
    fn window_appearance(&self) -> WindowAppearance;

    fn open_url(&self, url: &str);
    fn on_open_urls(&self, callback: Box<dyn FnMut(Vec<String>)>);
    fn register_url_scheme(&self, url: &str) -> Task<Result<()>>;

    fn prompt_for_paths(
        &self,
        options: PathPromptOptions,
    ) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>>;
    /// Native file import with optional extension hints.
    fn prompt_for_files(
        &self,
        options: PathPromptOptions,
        _extensions: &[&str],
    ) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        self.prompt_for_paths(options)
    }

    /// Save an existing local file through a document provider. The source must
    /// stay readable until completion. The result is a display name, not a path.
    fn export_document(
        &self, _source: &Path, _name: &str, _mime: &str,
    ) -> oneshot::Receiver<Result<Option<String>>> {
        let (sender, receiver) = oneshot::channel();
        let _ = sender.send(Err(anyhow::anyhow!("document provider export is not supported")));
        receiver
    }

    fn prompt_new_path(
        &self,
        directory: &Path,
        suggested_name: Option<&str>,
    ) -> oneshot::Receiver<Result<Option<PathBuf>>>;
    fn can_select_mixed_paths(&self) -> bool;
    /// Open an application installed by the operating system.
    fn open_installed_application(&self, _application_id: &str) -> Result<()> {
        Err(anyhow::anyhow!("opening an installed application by ID is unsupported"))
    }
    fn reveal_path(&self, path: &Path);
    fn open_with_system(&self, path: &Path);

    /// Registers the application shutdown callback.
    ///
    /// The callback returns whether graceful shutdown completed synchronously. A platform may
    /// retry it after the current native callback unwinds when it returns false.
    fn on_quit(&self, callback: Box<dyn FnMut() -> bool>);
    fn on_reopen(&self, callback: Box<dyn FnMut()>);
    /// Registers a callback fired immediately before the operating system suspends the process.
    fn on_system_sleep(&self, _callback: Box<dyn FnMut()>) {}
    /// Registers a callback fired after the operating system resumes the process.
    fn on_system_wake(&self, _callback: Box<dyn FnMut()>) {}

    fn set_menus(&self, menus: Vec<Menu>, keymap: &Keymap);
    fn menus(&self) -> Option<Vec<OwnedMenu>> {
        None
    }

    fn set_dock_menu(&self, menu: Vec<MenuItem>, keymap: &Keymap);
    fn perform_dock_menu_action(&self, _action: usize) {}
    fn add_recent_document(&self, _path: &Path) {}
    fn update_jump_list(
        &self,
        _menus: Vec<MenuItem>,
        _entries: Vec<SmallVec<[PathBuf; 2]>>,
    ) -> Vec<SmallVec<[PathBuf; 2]>> {
        Vec::new()
    }
    fn on_app_menu_action(&self, callback: Box<dyn FnMut(&dyn Action)>);
    fn on_will_open_app_menu(&self, callback: Box<dyn FnMut()>);
    fn on_validate_app_menu_command(&self, callback: Box<dyn FnMut(&dyn Action) -> bool>);

    fn compositor_name(&self) -> &'static str {
        ""
    }
    fn app_path(&self) -> Result<PathBuf>;
    fn path_for_auxiliary_executable(&self, name: &str) -> Result<PathBuf>;

    fn set_cursor_style(&self, style: CursorStyle);
    fn should_auto_hide_scrollbars(&self) -> bool;

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn write_to_primary(&self, item: ClipboardItem);
    fn write_to_clipboard(&self, item: ClipboardItem);
    fn try_write_to_clipboard(&self, item: ClipboardItem) -> Result<()> {
        self.write_to_clipboard(item);
        Ok(())
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn read_from_primary(&self) -> Option<ClipboardItem>;
    fn read_from_clipboard(&self) -> Option<ClipboardItem>;

    fn write_credentials(&self, url: &str, username: &str, password: &[u8]) -> Task<Result<()>>;
    fn read_credentials(&self, url: &str) -> Task<Result<Option<(String, Vec<u8>)>>>;
    fn delete_credentials(&self, url: &str) -> Task<Result<()>>;

    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout>;
    fn keyboard_mapper(&self) -> Arc<dyn PlatformKeyboardMapper>;
    fn on_keyboard_layout_change(&self, callback: Box<dyn FnMut()>);

    /// Prevents idle system sleep while the returned guard is held.
    ///
    /// Platforms that cannot provide an inhibitor return an error without changing system policy.
    fn prevent_idle_sleep(&self, reason: &str) -> Task<Result<crate::ActivityGuard>> {
        Task::ready(Err(anyhow::anyhow!(
            "idle sleep prevention is not supported for {reason:?} on this platform"
        )))
    }
}

#[allow(missing_docs)]
pub trait PlatformWindow: HasWindowHandle + HasDisplayHandle {
    fn bounds(&self) -> Bounds<Pixels>;
    fn is_maximized(&self) -> bool;
    fn is_minimized(&self) -> bool {
        false
    }
    /// Whether native interactive resizing currently owns this window's dimensions.
    /// Sized image elements may reuse decoded pixels until the final size settles.
    fn is_live_resizing(&self) -> bool {
        false
    }
    /// Returns whether the platform is actually presenting this window.
    ///
    /// Platforms with richer occlusion information should override this. The fallback preserves
    /// existing behavior by treating minimization as hidden.
    fn visibility(&self) -> WindowVisibility {
        if self.is_minimized() {
            WindowVisibility::Hidden
        } else {
            WindowVisibility::Visible
        }
    }
    fn window_bounds(&self) -> WindowBounds;
    /// Whether the platform's initial content handoff has completed.
    /// Platforms without a separate startup surface have no additional readiness barrier.
    fn is_content_ready(&self) -> bool {
        true
    }
    fn content_size(&self) -> Size<Pixels>;
    /// Authoritative native client-geometry generation currently exposed by the window.
    ///
    /// A platform that owns a real Win32 client rectangle publishes a new value each
    /// time that rectangle (or its DPI scale) actually changes. Layout, Scene and
    /// presentation compare this generation instead of inferring identity from size,
    /// so a window that returns to a previous size is still a new generation.
    /// Platforms whose size updates are already frame-synchronous report 0.
    fn content_epoch(&self) -> u64 {
        0
    }
    /// Records the geometry generation of the frame GPUI last committed.
    ///
    /// Pointer coordinates must be interpreted in the same generation as the
    /// hitboxes they will be tested against, so platforms with asynchronous
    /// native resizing convert input through the committed scale factor.
    fn set_committed_geometry(&self, _epoch: u64, _size: Size<Pixels>, _scale_factor: f32) {}
    /// DPI scale of the committed frame rather than of the newest pending native size.
    fn committed_scale_factor(&self) -> f32 {
        self.scale_factor()
    }
    fn resize(&mut self, size: Size<Pixels>);
    fn set_window_origin(&mut self, _origin: Point<Pixels>) -> bool {
        false
    }
    fn scale_factor(&self) -> f32;
    fn appearance(&self) -> WindowAppearance;
    fn display(&self) -> Option<Rc<dyn PlatformDisplay>>;
    /// The window's current monitor, without materializing its properties when
    /// the backend can read a stable identity directly.
    fn display_id(&self) -> Option<crate::DisplayId> {
        self.display().map(|display| display.id())
    }
    fn mouse_position(&self) -> Point<Pixels>;
    fn modifiers(&self) -> Modifiers;
    fn capslock(&self) -> Capslock;
    fn set_input_handler(&mut self, input_handler: PlatformInputHandler);
    fn take_input_handler(&mut self) -> Option<PlatformInputHandler>;
    fn prompt(
        &self,
        level: PromptLevel,
        msg: &str,
        detail: Option<&str>,
        answers: &[PromptButton],
    ) -> Option<oneshot::Receiver<usize>>;
    fn activate(&self);
    fn is_active(&self) -> bool;
    fn is_hovered(&self) -> bool;
    fn set_title(&mut self, title: &str);
    fn set_background_appearance(&self, background_appearance: WindowBackgroundAppearance);
    fn background_appearance(&self) -> WindowBackgroundAppearance {
        WindowBackgroundAppearance::Opaque
    }
    fn background_capabilities(&self) -> crate::WindowBackgroundCapabilities {
        crate::WindowBackgroundCapabilities::default()
    }
    fn effective_background_appearance(&self) -> WindowBackgroundAppearance {
        self.background_capabilities()
            .resolve(self.background_appearance())
    }
    fn show(&self) {}
    fn hide_window(&self) {}
    /// Remove the native window after GPUI has marked its logical window closed.
    /// Other platforms already manage this in their window destruction path.
    fn request_native_close(&self) {}
    fn minimize(&self);
    fn maximize(&self) {
        self.zoom();
    }
    fn restore(&self) {
        self.zoom();
    }
    fn zoom(&self);
    fn toggle_fullscreen(&self);
    fn is_fullscreen(&self) -> bool;
    fn request_frame(&self, _options: PlatformFrameRequest) {}
    fn frame_request_timed_out(&self, _options: PlatformFrameRequest) {}
    /// Updates the cadence limit on an active renderer-owned animation packet.
    fn set_frame_interval(&self, _interval: Option<Duration>) {}
    /// Registers this window's opt-in inactive cadence with its native scheduler.
    /// None restores GPUI's normal, unconfigured inactive behavior.
    fn set_inactive_frame_interval(&self, _interval: Option<Duration>) {}
    /// Returns a raised native inactive cadence, when one has been requested
    /// and this process is in the background. Other platforms return None.
    fn native_inactive_frame_clock_interval(&self) -> Option<Duration> {
        None
    }
    /// Native UI-frame limit, if the platform itself enforces a fixed interval.
    /// A matching per-window FrameClock must not schedule a *second* timer before
    /// entering this same cadence. This includes platforms that enforce the
    /// window's cap directly on display ticks.
    fn native_frame_clock_interval(&self) -> Option<Duration> {
        None
    }
    fn set_frame_request_sender(&self, sender: PlatformFrameRequestSender);
    /// Registers an opportunistic inline UI-owner callback for native frame transactions:
    /// live resize on Windows or a drawable-bearing display-link update on macOS.
    /// Returning false retains pending work for the platform's normal retry path.
    fn on_live_resize_frame(&self, _callback: Box<dyn FnMut(PlatformFrameRequest) -> bool>) {}
    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>);
    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>);
    /// Registers a callback for presentation visibility transitions.
    fn on_visibility_change(&self, _callback: Box<dyn FnMut(WindowVisibility)>) {}
    /// Notifies GPUI when the native renderer lost atlas residency with its surface.
    #[cfg(target_os = "android")]
    fn on_render_resources_lost(&self, _callback: Box<dyn FnMut()>) {}

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>);
    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>);
    fn on_moved(&self, callback: Box<dyn FnMut()>);
    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>);
    fn on_hit_test_window_control(&self, callback: Box<dyn FnMut() -> Option<WindowControlArea>>);
    fn on_close(&self, callback: Box<dyn FnOnce()>);
    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>);
    fn draw(&self, packet: PresentationPacket) -> PlatformFrameResult;
    fn present_framebuffer_only(&self, _packet: PresentationPacket) -> PlatformFrameResult {
        PlatformFrameResult::Submitted
    }
    fn present_active_frame(
        &self,
        _now: Instant,
        _timing: Option<crate::platform::frame::ActivePresentationTiming>,
    ) -> Result<Option<ActivePresentationFrame>> {
        Ok(None)
    }
    /// Whether the platform currently has a committed scene whose visual timelines are sampled
    /// directly by native presentation frames.
    fn has_active_presentation_animations(&self) -> bool {
        false
    }
    /// Whether the platform owns sampling and completion of scene-bound animation timelines.
    ///
    /// Independent presentation owners must return true even before a queued scene is accepted:
    /// the UI must not complete its timelines before the platform successfully presents them.
    /// This is a platform ownership contract, not a current-activity query: it must remain stable
    /// while scenes are queued, deferred, or waiting for native frame readiness. It must not wait
    /// for a presentation thread. Every platform must explicitly declare its owner; platforms
    /// sampled by the UI return false.
    fn owns_scene_animations(&self) -> bool;
    /// The platform renderer consumes logical scroll operations and owns
    /// ordinary Scene fallback when direct tile composition is unavailable.
    fn supports_deferred_scroll(&self) -> bool { false }
    fn set_animation_completion_sender(&self, _sender: SceneAnimationCompletionSender) {}
    fn completed_frame(&self) {}
    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas>;

    fn trim_gpui_memory(&self, _level: GpuiMemoryTrimLevel) {}

    // macOS specific methods
    fn title(&self) -> String {
        String::new()
    }
    fn tabbed_windows(&self) -> Option<Vec<WindowTab>> {
        None
    }
    fn tab_bar_visible(&self) -> bool {
        false
    }
    fn set_edited(&mut self, _is_edited: bool) {}
    fn show_character_palette(&self) {}
    fn titlebar_double_click(&self) {
        self.zoom();
    }
    fn on_move_tab_to_new_window(&self, _callback: Box<dyn FnMut()>) {}
    fn on_merge_all_windows(&self, _callback: Box<dyn FnMut()>) {}
    fn on_select_previous_tab(&self, _callback: Box<dyn FnMut()>) {}
    fn on_select_next_tab(&self, _callback: Box<dyn FnMut()>) {}
    fn on_toggle_tab_bar(&self, _callback: Box<dyn FnMut()>) {}
    fn merge_all_windows(&self) {}
    fn move_tab_to_new_window(&self) {}
    fn toggle_window_tab_overview(&self) {}
    fn set_tabbing_identifier(&self, _identifier: Option<String>) {}

    // Linux specific methods
    fn inner_window_bounds(&self) -> WindowBounds {
        self.window_bounds()
    }
    fn request_decorations(&self, _decorations: WindowDecorations) {}
    fn show_window_menu(&self, _position: Point<Pixels>) {}
    fn start_window_move(&self) {}
    fn start_window_resize(&self, _edge: ResizeEdge) {}
    fn window_decorations(&self) -> Decorations {
        Decorations::Server
    }
    fn default_client_inset(&self) -> Option<Pixels> {
        None
    }
    fn set_app_id(&mut self, _app_id: &str) {}
    fn map_window(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
    fn window_controls(&self) -> WindowControls {
        WindowControls::default()
    }
    fn set_client_inset(&self, _inset: Pixels) {}
    /// Request composition of GPUI's client shadow by an explicitly supported
    /// native extension. Returns false if unavailable or if the request failed.
    /// Passing None removes any installed shadow; no implicit environment guesses.
    fn set_compositor_client_shadow(&self, _shadow: Option<ClientWindowShadow>) -> bool {
        false
    }

    fn gpu_specs(&self) -> Option<GpuSpecs>;

    fn update_ime_position(&self, _bounds: Bounds<Pixels>);

    /// Whether the native input method requires the application to publish
    /// the focused caret's geometry after completed layout/paint commits.
    fn tracks_ime_geometry(&self) -> bool {
        false
    }

    /// Stop publishing the previous editor's geometry when focus is lost.
    fn clear_ime_position(&self) {}

    #[cfg(any(test, feature = "test-support", feature = "bench-support"))]
    fn as_test(&mut self) -> Option<&mut TestWindow> {
        None
    }
}

/// Guard returned by `PlatformDispatcher::increase_timer_resolution`.
///
/// The default dispatcher implementation is a no-op. Platforms that temporarily increase timer
/// precision attach their matching release operation so the higher-resolution request is scoped
/// exactly to the blocking wait that needs it.
#[doc(hidden)]
pub struct TimerResolutionGuard(Option<Box<dyn FnOnce() + Send>>);

impl TimerResolutionGuard {
    #[doc(hidden)]
    pub fn new(release: impl FnOnce() + Send + 'static) -> Self {
        Self(Some(Box::new(release)))
    }

    #[doc(hidden)]
    pub fn noop() -> Self {
        Self(None)
    }
}

impl Drop for TimerResolutionGuard {
    fn drop(&mut self) {
        if let Some(release) = self.0.take() {
            release();
        }
    }
}

/// This type is public so that our test macro can generate and use it, but it should not
/// be considered part of our public API.
#[doc(hidden)]
pub trait PlatformDispatcher: Send + Sync {
    fn is_main_thread(&self) -> bool;
    fn dispatch(&self, runnable: Runnable, label: Option<TaskLabel>);
    fn dispatch_on_main_thread(&self, runnable: Runnable);
    fn dispatch_after(&self, duration: Duration, runnable: Runnable);
    fn now(&self) -> Instant {
        Instant::now()
    }

    /// Temporarily requests finer timer granularity while a timed blocking wait is active.
    ///
    /// Platforms without a process timer-resolution concept keep the default no-op guard.
    fn increase_timer_resolution(&self) -> TimerResolutionGuard {
        TimerResolutionGuard::noop()
    }

    #[cfg(any(test, feature = "test-support", feature = "bench-support"))]
    fn as_test(&self) -> Option<&TestDispatcher> {
        None
    }
}

/// Controls how GPUI rasterizes and composites text glyph coverage.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum TextRenderingMode {
    /// Use the platform and renderer default behavior.
    #[default]
    PlatformDefault,
    /// Request RGB subpixel (ClearType-style) rendering where the platform can provide it.
    Subpixel,
    /// Force single-channel grayscale antialiasing.
    Grayscale,
}

#[allow(missing_docs)]
pub trait PlatformTextSystem: Send + Sync {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()>;
    fn add_font_paths(&self, paths: Vec<PathBuf>) -> Result<()>;
    /// Installs a nonblocking sink for grapheme clusters that exhaust platform font fallback.
    fn set_missing_glyph_sink(&self, _sink: Option<Arc<dyn MissingGlyphSink>>) {}
    /// Performs expensive platform font discovery without mutating the live text system.
    fn prepare_system_fonts(&self) {}
    /// Publishes previously prepared platform font metadata into the live text system.
    ///
    /// Returns true when the live font catalog changed.
    fn publish_prepared_system_fonts(&self) -> bool {
        false
    }
    fn set_application_font_family(&self, _family: SharedString) {}
    fn platform_font_family(&self) -> SharedString;
    fn all_font_names(&self) -> Vec<String>;
    fn font_id(&self, descriptor: &Font) -> Result<FontId>;
    /// Prewarms platform font-match caches for already resolved font IDs.
    fn prewarm_fonts(&self, _font_ids: &[FontId]) {}
    fn font_metrics(&self, font_id: FontId) -> FontMetrics;
    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>>;
    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>>;
    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId>;
    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>>;
    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<GlyphRasterization>;
    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout;
}

#[doc(hidden)]
pub struct NoopTextSystem;

impl NoopTextSystem {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self
    }
}

impl PlatformTextSystem for NoopTextSystem {
    fn add_fonts(&self, _fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        Ok(())
    }

    fn add_font_paths(&self, _paths: Vec<PathBuf>) -> Result<()> {
        Ok(())
    }

    fn platform_font_family(&self) -> SharedString {
        ".SystemUIFont".into()
    }

    fn all_font_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn font_id(&self, _descriptor: &Font) -> Result<FontId> {
        Ok(FontId(1))
    }

    fn font_metrics(&self, _font_id: FontId) -> FontMetrics {
        FontMetrics {
            units_per_em: 1000,
            ascent: 1025.0,
            descent: -275.0,
            line_gap: 0.0,
            underline_position: -95.0,
            underline_thickness: 60.0,
            cap_height: 698.0,
            x_height: 516.0,
            bounding_box: Bounds {
                origin: Point {
                    x: -260.0,
                    y: -245.0,
                },
                size: Size {
                    width: 1501.0,
                    height: 1364.0,
                },
            },
        }
    }

    fn typographic_bounds(&self, _font_id: FontId, _glyph_id: GlyphId) -> Result<Bounds<f32>> {
        Ok(Bounds {
            origin: Point { x: 54.0, y: 0.0 },
            size: size(392.0, 528.0),
        })
    }

    fn advance(&self, _font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        Ok(size(600.0 * glyph_id.0 as f32, 0.0))
    }

    fn glyph_for_char(&self, _font_id: FontId, ch: char) -> Option<GlyphId> {
        Some(GlyphId(ch.len_utf16() as u32))
    }

    fn glyph_raster_bounds(&self, _params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        Ok(Default::default())
    }

    fn rasterize_glyph(
        &self,
        _params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<GlyphRasterization> {
        Ok(GlyphRasterization::Bitmap {
            size: raster_bounds.size,
            bytes: Vec::new(),
        })
    }

    fn layout_line(&self, text: &str, font_size: Pixels, _runs: &[FontRun]) -> LineLayout {
        let mut position = px(0.);
        let metrics = self.font_metrics(FontId(0));
        let em_width = font_size
            * self
                .advance(FontId(0), self.glyph_for_char(FontId(0), 'm').unwrap())
                .unwrap()
                .width
            / metrics.units_per_em as f32;
        let mut glyphs = Vec::new();
        for (ix, c) in text.char_indices() {
            if let Some(glyph) = self.glyph_for_char(FontId(0), c) {
                glyphs.push(ShapedGlyph {
                    id: glyph,
                    position: point(position, px(0.)),
                    render_offset: Point::default(),
                    font_size,
                    index: ix,
                    is_emoji: glyph.0 == 2,
                    is_cjk: false,
                });
                if glyph.0 == 2 {
                    position += em_width * 2.0;
                } else {
                    position += em_width;
                }
            } else {
                position += em_width
            }
        }
        let mut runs = Vec::default();
        if !glyphs.is_empty() {
            runs.push(ShapedRun {
                font_id: FontId(0),
                glyphs,
            });
        } else {
            position = px(0.);
        }

        LineLayout {
            font_size,
            width: position,
            ascent: font_size * (metrics.ascent / metrics.units_per_em as f32),
            descent: font_size * (metrics.descent / metrics.units_per_em as f32),
            runs,
            len: text.len(),
        }
    }
}
