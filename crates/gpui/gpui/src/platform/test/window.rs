use crate::{
    AnyWindowHandle, AtlasKey, AtlasTextureId, AtlasTile, Bounds, DispatchEventResult, GpuSpecs,
    Pixels, PlatformAtlas, PlatformDisplay, PlatformFrameRequest, PlatformFrameResult,
    PlatformInput, PlatformInputHandler, PlatformWindow, Point, PromptButton, Size, TestPlatform,
    TileId, WindowAppearance, WindowBackgroundAppearance, WindowBounds, WindowControlArea,
    WindowParams,
};
use collections::HashMap;
use parking_lot::Mutex;
use std::{
    cell::Cell,
    rc::{Rc, Weak},
    sync::{self, Arc},
    thread,
    time::Duration,
};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

pub(crate) struct TestWindowState {
    pub(crate) bounds: Bounds<Pixels>,
    pub(crate) handle: AnyWindowHandle,
    display: Rc<dyn PlatformDisplay>,
    pub(crate) title: Option<String>,
    pub(crate) edited: bool,
    pub(crate) shown: bool,
    pub(crate) focus_on_map: bool,
    platform: Weak<TestPlatform>,
    sprite_atlas: Arc<dyn PlatformAtlas>,
    pub(crate) should_close_handler: Option<Box<dyn FnMut() -> bool>>,
    close_callback: Option<Box<dyn FnOnce()>>,
    hit_test_window_control_callback: Option<Box<dyn FnMut() -> Option<WindowControlArea>>>,
    input_callback: Option<Box<dyn FnMut(PlatformInput) -> DispatchEventResult>>,
    active_status_change_callback: Option<Box<dyn FnMut(bool)>>,
    hover_status_change_callback: Option<Box<dyn FnMut(bool)>>,
    resize_callback: Option<Box<dyn FnMut(Size<Pixels>, f32)>>,
    moved_callback: Option<Box<dyn FnMut()>>,
    appearance_change_callback: Option<Box<dyn FnMut()>>,
    request_frame_callback: Option<crate::platform::frame::PlatformFrameRequestSender>,
    request_frame_count: Rc<Cell<usize>>,
    last_requested_frame: Rc<Cell<Option<PlatformFrameRequest>>>,
    start_window_move_count: Rc<Cell<usize>>,
    draw_count: Rc<Cell<usize>>,
    present_framebuffer_only_count: Rc<Cell<usize>>,
    frame_result: PlatformFrameResult,
    draw_delay: Duration,
    #[cfg(test)]
    submitted_packet: Option<crate::PresentationPacket>,
    #[cfg(test)]
    capture_submitted_packets: bool,
    #[cfg(test)]
    owns_scene_animations: bool,
    #[cfg(test)]
    deferred_scroll_support: bool,
    #[cfg(test)]
    scene_animation_query_count: usize,
    input_handler: Option<PlatformInputHandler>,
    #[cfg(test)]
    ime_geometry: Option<Bounds<Pixels>>,
    #[cfg(test)]
    ime_geometry_enabled: bool,
    is_maximized: bool,
    is_fullscreen: bool,
    scale_factor: f32,
    appearance: WindowAppearance,
    background_appearance: WindowBackgroundAppearance,
}

/// Window used by the in-process test platform.
#[derive(Clone)]
pub struct TestWindow(pub(crate) Rc<Mutex<TestWindowState>>);

impl HasWindowHandle for TestWindow {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError>
    {
        Err(raw_window_handle::HandleError::NotSupported)
    }
}

impl HasDisplayHandle for TestWindow {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError>
    {
        Err(raw_window_handle::HandleError::NotSupported)
    }
}

impl TestWindow {
    #[cfg(test)]
    pub(crate) fn enable_ime_geometry(&self) {
        self.0.lock().ime_geometry_enabled = true;
    }

    #[cfg(test)]
    pub(crate) fn ime_geometry(&self) -> Option<Bounds<Pixels>> {
        self.0.lock().ime_geometry
    }
    /// Opt into consuming submitted packets in a native integration fixture.
    #[cfg(test)]
    pub(crate) fn capture_submitted_packets(&self) {
        self.0.lock().capture_submitted_packets = true;
    }

    /// Take the actual packet submitted by the Window, without reconstructing paint or damage.
    #[cfg(test)]
    pub(crate) fn take_submitted_packet(&self) -> Option<crate::PresentationPacket> {
        self.0.lock().submitted_packet.take()
    }

    pub(crate) fn new(
        handle: AnyWindowHandle,
        params: WindowParams,
        platform: Weak<TestPlatform>,
        display: Rc<dyn PlatformDisplay>,
    ) -> Self {
        Self(Rc::new(Mutex::new(TestWindowState {
            bounds: params.bounds,
            background_appearance: params.window_background,
            display,
            platform,
            handle,
            sprite_atlas: Arc::new(TestAtlas::new()),
            title: Default::default(),
            edited: false,
            shown: false,
            focus_on_map: params.focus,
            should_close_handler: None,
            close_callback: None,
            hit_test_window_control_callback: None,
            input_callback: None,
            active_status_change_callback: None,
            hover_status_change_callback: None,
            resize_callback: None,
            moved_callback: None,
            appearance_change_callback: None,
            request_frame_callback: None,
            request_frame_count: Rc::new(Cell::new(0)),
            last_requested_frame: Rc::new(Cell::new(None)),
            start_window_move_count: Rc::new(Cell::new(0)),
            draw_count: Rc::new(Cell::new(0)),
            present_framebuffer_only_count: Rc::new(Cell::new(0)),
            frame_result: PlatformFrameResult::Submitted,
            draw_delay: Duration::ZERO,
            #[cfg(test)]
            submitted_packet: None,
            #[cfg(test)]
            capture_submitted_packets: false,
            #[cfg(test)]
            owns_scene_animations: false,
            #[cfg(test)]
            deferred_scroll_support: false,
            #[cfg(test)]
            scene_animation_query_count: 0,
            input_handler: None,
            #[cfg(test)]
            ime_geometry: None,
            #[cfg(test)]
            ime_geometry_enabled: false,
            is_maximized: false,
            is_fullscreen: false,
            // Preserve the test platform's historical 2x default.
            scale_factor: 2.0,
            appearance: WindowAppearance::Light,
        })))
    }

    #[cfg(test)]
    pub(crate) fn simulate_display_change(&mut self, display: Rc<dyn PlatformDisplay>) {
        self.0.lock().display = display;
        self.simulate_resize(self.content_size());
    }

    #[cfg(test)]
    pub(crate) fn simulate_close(&self) {
        let callback = self.0.lock().close_callback.take();
        if let Some(callback) = callback {
            callback();
        }
    }

    pub(crate) fn simulate_resize(&mut self, size: Size<Pixels>) {
        let scale_factor = self.scale_factor();
        let mut lock = self.0.lock();
        let Some(mut callback) = lock.resize_callback.take() else {
            return;
        };
        lock.bounds.size = size;
        drop(lock);
        callback(size, scale_factor);
        self.0.lock().resize_callback = Some(callback);
    }

    /// Simulates moving this test window to a display with a different scale factor while
    /// preserving its logical bounds.
    pub(crate) fn simulate_scale_factor_change(&mut self, scale_factor: f32) {
        assert!(
            scale_factor.is_finite() && scale_factor > 0.0,
            "test scale factor must be finite and positive"
        );
        let size = {
            let mut lock = self.0.lock();
            lock.scale_factor = scale_factor;
            lock.bounds.size
        };
        self.simulate_resize(size);
    }

    pub(crate) fn simulate_active_status_change(&self, is_active: bool) {
        let mut lock = self.0.lock();
        let Some(mut callback) = lock.active_status_change_callback.take() else {
            return;
        };
        drop(lock);
        callback(is_active);
        self.0.lock().active_status_change_callback = Some(callback);
    }

    #[cfg(test)]
    pub(crate) fn simulate_appearance_change(&self, appearance: WindowAppearance) {
        let mut lock = self.0.lock();
        lock.appearance = appearance;
        let Some(mut callback) = lock.appearance_change_callback.take() else {
            return;
        };
        drop(lock);
        callback();
        self.0.lock().appearance_change_callback = Some(callback);
    }

    pub(crate) fn simulate_input(&mut self, event: PlatformInput) -> bool {
        let mut lock = self.0.lock();
        let Some(mut callback) = lock.input_callback.take() else {
            return false;
        };
        drop(lock);
        let result = callback(event);
        self.0.lock().input_callback = Some(callback);
        !result.propagate
    }

    #[cfg(test)]
    pub(crate) fn requested_frame_count(&self) -> usize {
        self.0.lock().request_frame_count.get()
    }

    #[cfg(test)]
    pub(crate) fn set_deferred_scroll_support(&self, enabled: bool) {
        self.0.lock().deferred_scroll_support = enabled;
    }

    #[cfg(test)]
    pub(crate) fn set_scene_animation_owner(&self, owns_scene_animations: bool) {
        self.0.lock().owns_scene_animations = owns_scene_animations;
    }

    #[cfg(test)]
    pub(crate) fn scene_animation_query_count(&self) -> usize {
        self.0.lock().scene_animation_query_count
    }

    #[cfg(test)]
    pub(crate) fn last_requested_frame(&self) -> Option<PlatformFrameRequest> {
        self.0.lock().last_requested_frame.get()
    }

    #[cfg(test)]
    pub(crate) fn start_window_move_count(&self) -> usize {
        self.0.lock().start_window_move_count.get()
    }

    #[cfg(test)]
    pub(crate) fn simulate_request_frame(&self, options: PlatformFrameRequest) {
        let sender = self.0.lock().request_frame_callback.clone();
        let Some(sender) = sender else {
            return;
        };
        if !sender.request(options) {
            log::trace!("discarding test frame request after its UI receiver closed");
        }
    }

    #[cfg(feature = "bench-support")]
    pub(crate) fn frame_scheduled(&self) -> bool {
        self.0.lock().last_requested_frame.get().is_some()
    }

    #[cfg(feature = "bench-support")]
    pub(crate) fn simulate_scheduled_frame(&self) -> bool {
        let mut lock = self.0.lock();
        let Some(options) = lock.last_requested_frame.take() else {
            return false;
        };
        let Some(sender) = lock.request_frame_callback.clone() else {
            lock.last_requested_frame.set(Some(options));
            return false;
        };
        drop(lock);
        sender.request(options)
    }

    #[cfg(test)]
    pub(crate) fn present_framebuffer_only_count(&self) -> usize {
        self.0.lock().present_framebuffer_only_count.get()
    }

    #[cfg(test)]
    pub(crate) fn draw_count(&self) -> usize {
        self.0.lock().draw_count.get()
    }

    #[cfg(test)]
    pub(crate) fn set_draw_delay(&self, delay: Duration) {
        self.0.lock().draw_delay = delay;
    }

    #[cfg(test)]
    pub(crate) fn set_frame_result(&self, result: PlatformFrameResult) {
        self.0.lock().frame_result = result;
    }

    #[cfg(test)]
    pub(crate) fn is_shown(&self) -> bool {
        self.0.lock().shown
    }
}

impl PlatformWindow for TestWindow {
    #[cfg(test)]
    fn supports_deferred_scroll(&self) -> bool {
        self.0.lock().deferred_scroll_support
    }

    #[cfg(test)]
    fn has_active_presentation_animations(&self) -> bool {
        self.0.lock().scene_animation_query_count += 1;
        false
    }

    fn owns_scene_animations(&self) -> bool {
        #[cfg(test)]
        {
            self.0.lock().owns_scene_animations
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    fn bounds(&self) -> Bounds<Pixels> {
        self.0.lock().bounds
    }

    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Windowed(self.bounds())
    }

    fn is_maximized(&self) -> bool {
        self.0.lock().is_maximized
    }

    fn is_minimized(&self) -> bool {
        !self.0.lock().shown
    }

    fn content_size(&self) -> Size<Pixels> {
        self.bounds().size
    }

    fn resize(&mut self, size: Size<Pixels>) {
        let mut lock = self.0.lock();
        lock.bounds.size = size;
    }

    fn set_window_origin(&mut self, origin: Point<Pixels>) -> bool {
        self.0.lock().bounds.origin = origin;
        true
    }

    fn scale_factor(&self) -> f32 {
        self.0.lock().scale_factor
    }

    fn appearance(&self) -> WindowAppearance {
        self.0.lock().appearance
    }

    fn display(&self) -> Option<std::rc::Rc<dyn crate::PlatformDisplay>> {
        Some(self.0.lock().display.clone())
    }

    fn mouse_position(&self) -> Point<Pixels> {
        Point::default()
    }

    fn modifiers(&self) -> crate::Modifiers {
        crate::Modifiers::default()
    }

    fn capslock(&self) -> crate::Capslock {
        crate::Capslock::default()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.0.lock().input_handler = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.0.lock().input_handler.take()
    }

    fn prompt(
        &self,
        _level: crate::PromptLevel,
        msg: &str,
        detail: Option<&str>,
        answers: &[PromptButton],
    ) -> Option<futures::channel::oneshot::Receiver<usize>> {
        Some(
            self.0
                .lock()
                .platform
                .upgrade()
                .expect("platform dropped")
                .prompt(msg, detail, answers),
        )
    }

    fn activate(&self) {
        self.0
            .lock()
            .platform
            .upgrade()
            .unwrap()
            .set_active_window(Some(self.clone()))
    }

    fn is_active(&self) -> bool {
        self.0
            .lock()
            .platform
            .upgrade()
            .and_then(|platform| platform.active_window.borrow().clone())
            .is_some_and(|window| Rc::ptr_eq(&window.0, &self.0))
    }

    fn is_hovered(&self) -> bool {
        false
    }

    fn set_title(&mut self, title: &str) {
        self.0.lock().title = Some(title.to_owned());
    }

    fn set_app_id(&mut self, _app_id: &str) {}

    fn set_background_appearance(&self, background: WindowBackgroundAppearance) {
        self.0.lock().background_appearance = background;
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        self.0.lock().background_appearance
    }

    fn set_edited(&mut self, is_edited: bool) {
        self.0.lock().edited = is_edited;
    }

    fn show_character_palette(&self) {
        unimplemented!()
    }

    fn minimize(&self) {
        let mut lock = self.0.lock();
        lock.shown = false;
    }

    fn maximize(&self) {
        let mut lock = self.0.lock();
        lock.is_maximized = true;
    }

    fn restore(&self) {
        let mut lock = self.0.lock();
        lock.is_maximized = false;
        lock.is_fullscreen = false;
    }

    fn zoom(&self) {
        let mut lock = self.0.lock();
        lock.is_maximized = !lock.is_maximized;
    }

    fn toggle_fullscreen(&self) {
        let mut lock = self.0.lock();
        lock.is_fullscreen = !lock.is_fullscreen;
    }

    fn is_fullscreen(&self) -> bool {
        self.0.lock().is_fullscreen
    }

    fn request_frame(&self, options: PlatformFrameRequest) {
        let mut lock = self.0.lock();
        lock.request_frame_count
            .set(lock.request_frame_count.get() + 1);
        lock.last_requested_frame.set(Some(options));
    }

    fn frame_request_timed_out(&self, _options: PlatformFrameRequest) {}

    fn set_frame_request_sender(&self, sender: crate::platform::frame::PlatformFrameRequestSender) {
        self.0.lock().request_frame_callback = Some(sender);
    }

    fn on_input(&self, callback: Box<dyn FnMut(crate::PlatformInput) -> DispatchEventResult>) {
        self.0.lock().input_callback = Some(callback)
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.lock().active_status_change_callback = Some(callback)
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.lock().hover_status_change_callback = Some(callback)
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.0.lock().resize_callback = Some(callback)
    }

    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.0.lock().moved_callback = Some(callback)
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.0.lock().should_close_handler = Some(callback);
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.0.lock().close_callback = Some(callback);
    }

    fn on_hit_test_window_control(&self, callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
        self.0.lock().hit_test_window_control_callback = Some(callback);
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.lock().appearance_change_callback = Some(callback);
    }

    fn draw(&self, _packet: crate::PresentationPacket) -> PlatformFrameResult {
        let lock = self.0.lock();
        #[cfg(test)]
        let mut lock = lock;
        #[cfg(test)]
        { if lock.capture_submitted_packets { lock.submitted_packet = Some(_packet); } }
        lock.draw_count.set(lock.draw_count.get().saturating_add(1));
        let draw_delay = lock.draw_delay;
        let frame_result = lock.frame_result;
        drop(lock);
        if !draw_delay.is_zero() {
            thread::sleep(draw_delay);
        }
        frame_result
    }

    fn present_framebuffer_only(&self, _packet: crate::PresentationPacket) -> PlatformFrameResult {
        let lock = self.0.lock();
        #[cfg(test)]
        let mut lock = lock;
        #[cfg(test)]
        { if lock.capture_submitted_packets { lock.submitted_packet = Some(_packet); } }
        lock.present_framebuffer_only_count
            .set(lock.present_framebuffer_only_count.get() + 1);
        lock.frame_result
    }

    fn sprite_atlas(&self) -> sync::Arc<dyn crate::PlatformAtlas> {
        self.0.lock().sprite_atlas.clone()
    }

    fn as_test(&mut self) -> Option<&mut TestWindow> {
        Some(self)
    }

    fn show_window_menu(&self, _position: Point<Pixels>) {
        unimplemented!()
    }

    fn start_window_move(&self) {
        let lock = self.0.lock();
        lock.start_window_move_count
            .set(lock.start_window_move_count.get() + 1);
    }

    fn map_window(&mut self) -> anyhow::Result<()> {
        let mut lock = self.0.lock();
        lock.shown = true;
        let focus_on_map = lock.focus_on_map;
        lock.focus_on_map = false;
        drop(lock);
        if focus_on_map {
            self.activate();
        }
        Ok(())
    }

    fn update_ime_position(&self, _bounds: Bounds<Pixels>) {
        #[cfg(test)]
        {
            self.0.lock().ime_geometry = Some(_bounds);
        }
    }

    fn tracks_ime_geometry(&self) -> bool {
        #[cfg(test)]
        { self.0.lock().ime_geometry_enabled }
        #[cfg(not(test))]
        { false }
    }

    fn clear_ime_position(&self) {
        #[cfg(test)]
        {
            self.0.lock().ime_geometry = None;
        }
    }

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        None
    }
}

pub(crate) struct TestAtlasState {
    next_id: u32,
    tiles: HashMap<AtlasKey, AtlasTile>,
}

pub(crate) struct TestAtlas(Mutex<TestAtlasState>);

impl TestAtlas {
    pub fn new() -> Self {
        TestAtlas(Mutex::new(TestAtlasState {
            next_id: 0,
            tiles: HashMap::default(),
        }))
    }
}

impl PlatformAtlas for TestAtlas {
    fn ensure_tile_with<'a>(
        &self,
        key: crate::AtlasKey,
        build: &mut dyn FnMut() -> anyhow::Result<
            Option<(Size<crate::DevicePixels>, std::borrow::Cow<'a, [u8]>)>,
        >,
    ) -> anyhow::Result<Option<crate::AtlasTile>> {
        let mut state = self.0.lock();
        if let Some(tile) = state.tiles.get(&key) {
            return Ok(Some(*tile));
        }
        drop(state);

        let Some((size, _)) = build()? else {
            return Ok(None);
        };

        let mut state = self.0.lock();
        state.next_id += 1;
        let texture_id = state.next_id;
        state.next_id += 1;
        let tile_id = state.next_id;

        let tile = crate::AtlasTile {
            texture_id: AtlasTextureId {
                index: texture_id,
                kind: key.texture_kind(),
            },
            tile_id: TileId(tile_id),
            padding: 0,
            bounds: crate::Bounds {
                origin: Point::default(),
                size,
            },
        };
        state.tiles.insert(key, tile);

        Ok(Some(tile))
    }

    fn refresh_tile_with<'a>(
        &self,
        key: &crate::AtlasKey,
        build: &mut dyn FnMut() -> anyhow::Result<
            Option<(Size<crate::DevicePixels>, std::borrow::Cow<'a, [u8]>)>,
        >,
    ) -> anyhow::Result<Option<crate::AtlasTile>> {
        let Some((size, _)) = build()? else {
            return Ok(None);
        };
        let mut state = self.0.lock();
        if let Some(tile) = state.tiles.get_mut(key)
            && tile.bounds.size == size
        {
            return Ok(Some(*tile));
        }
        drop(state);
        self.remove(key);
        self.ensure_tile_with(key.clone(), &mut || {
            Ok(Some((size, std::borrow::Cow::Borrowed(&[]))))
        })
    }

    fn clear_glyphs(&self) {
        let mut state = self.0.lock();
        state
            .tiles
            .retain(|key, _| !matches!(key, AtlasKey::Glyph(_)));
    }

    fn remove(&self, key: &AtlasKey) {
        let mut state = self.0.lock();
        state.tiles.remove(key);
    }
}
