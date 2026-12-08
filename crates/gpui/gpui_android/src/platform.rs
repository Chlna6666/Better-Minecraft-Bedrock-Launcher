//! Android Activity-side GPUI composition. All window/input work is owned by the Activity looper.
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    thread::{self, ThreadId},
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, bail};
use async_task::Runnable;
use futures::channel::oneshot;
use gpui::{
    platform::{
        CosmicTextSystem, DummyKeyboardMapper, NovaRenderer, NovaRendererAtlas, PlatformDispatcher,
        PlatformFrameRequest, PlatformFrameRequestSender, PlatformFrameResult,
        PlatformInputHandler, PlatformKeyboardLayout, PlatformKeyboardMapper, PlatformTextSystem,
        PresentationPacket, WindowVisibility,
    },
    *,
};
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
};

use crate::NativeWindow;

pub trait Looper: Send + Sync {
    fn diagnostic(&self, error: bool, text: &str);
    fn schedule_tasks(&self);
    fn schedule_frame(&self);
    fn finish(&self);
    fn open_url(&self, url: &str);
    fn open_installed_application(&self, application_id: &str) -> Result<bool>;
    fn write_clipboard(&self, text: &str);
    fn read_clipboard(&self) -> Option<String>;
    fn open_document_picker(&self, multiple: bool, extensions: &[&str]) -> Result<()>;
    fn create_document(&self, source: &Path, name: &str, mime: &str) -> Result<()>;
}

struct Dispatcher {
    owner: ThreadId,
    looper: Arc<dyn Looper>,
    tasks: Mutex<VecDeque<Runnable>>,
}

impl PlatformDispatcher for Dispatcher {
    fn is_main_thread(&self) -> bool {
        self.owner == thread::current().id()
    }

    fn dispatch(&self, runnable: Runnable, _label: Option<TaskLabel>) {
        smol::spawn(async move {
            runnable.run();
        })
        .detach();
    }

    fn dispatch_on_main_thread(&self, runnable: Runnable) {
        let wake = {
            let mut queue = self.tasks.lock().unwrap();
            let wake = queue.is_empty();
            queue.push_back(runnable);
            wake
        };
        if wake {
            self.looper.schedule_tasks();
        }
    }

    fn dispatch_after(&self, duration: Duration, runnable: Runnable) {
        smol::spawn(async move {
            smol::Timer::after(duration).await;
            runnable.run();
        })
        .detach();
    }
}

#[derive(Default)]
struct WindowCallbacks {
    input: Option<Box<dyn FnMut(PlatformInput) -> DispatchEventResult>>,
    active: Option<Box<dyn FnMut(bool)>>,
    visible: Option<Box<dyn FnMut(WindowVisibility)>>,
    resize: Option<Box<dyn FnMut(Size<Pixels>, f32)>>,
    resources_lost: Option<Box<dyn FnMut()>>,
    should_close: Option<Box<dyn FnMut() -> bool>>,
    close: Option<Box<dyn FnOnce()>>,
    appearance: Option<Box<dyn FnMut()>>,
}

struct Surface {
    renderer: NovaRenderer,
    _window: NativeWindow,
}

pub struct AndroidWindow {
    looper: Arc<dyn Looper>,
    handle: AnyWindowHandle,
    surface: RefCell<Option<Surface>>,
    atlas: NovaRendererAtlas,
    options: RendererOptions,
    renderer_backend: Cell<Option<RendererBackend>>,
    geometry: Cell<(Size<DevicePixels>, f32)>,
    active: Cell<bool>,
    visible: Cell<bool>,
    frame: Cell<Option<PlatformFrameRequest>>,
    sender: RefCell<Option<PlatformFrameRequestSender>>,
    callbacks: RefCell<WindowCallbacks>,
    input: RefCell<Option<PlatformInputHandler>>,
    pointer: Cell<Point<Pixels>>,
    appearance: Cell<WindowAppearance>,
    redraw_logged: Cell<bool>,
    last_draw_error_log: Cell<Option<Instant>>,
}

type PickResult = Result<Option<Vec<PathBuf>>>;
type ExportResult = Result<Option<String>>;

pub struct AndroidPlatform {
    dispatcher: Arc<Dispatcher>,
    text: Arc<CosmicTextSystem>,
    initial: RefCell<Option<(NativeWindow, Size<DevicePixels>, f32)>>,
    window: RefCell<Option<Rc<AndroidWindow>>>,
    files: PathBuf,
    backend: RendererBackend,
    initial_fallback: Cell<RendererFallback>,
    appearance: Cell<WindowAppearance>,
    pending_documents: RefCell<Option<oneshot::Sender<PickResult>>>,
    pending_export: RefCell<Option<oneshot::Sender<ExportResult>>>,
    quit: RefCell<Option<Box<dyn FnMut() -> bool>>>,
    reopen: RefCell<Option<Box<dyn FnMut()>>>,
}

impl AndroidPlatform {
    pub fn new(
        looper: Arc<dyn Looper>,
        native: NativeWindow,
        extent: Size<DevicePixels>,
        scale: f32,
        files: PathBuf,
        backend: RendererBackend,
    ) -> Rc<Self> {
        Rc::new(Self {
            dispatcher: Arc::new(Dispatcher {
                owner: thread::current().id(),
                looper,
                tasks: Mutex::new(VecDeque::new()),
            }),
            text: Arc::new(CosmicTextSystem::new()),
            initial: RefCell::new(Some((native, extent, scale))),
            window: RefCell::new(None),
            files,
            backend,
            initial_fallback: Cell::new(RendererFallback::Available),
            appearance: Cell::new(WindowAppearance::Dark),
            pending_documents: RefCell::new(None),
            pending_export: RefCell::new(None),
            quit: RefCell::new(None),
            reopen: RefCell::new(None),
        })
    }

    /// Enables one fallback between Vulkan and OpenGL ES before the first
    /// window is published. Disable before opening a window for backend tests.
    pub fn set_initial_renderer_fallback(&self, policy: RendererFallback) {
        self.initial_fallback.set(policy);
    }

    pub fn set_system_dark_mode(&self, dark: bool) {
        let appearance = if dark { WindowAppearance::Dark } else { WindowAppearance::Light };
        self.appearance.set(appearance);
        if let Some(window) = self.window()
            && window.appearance.replace(appearance) != appearance
        {
            let mut cb = window.callbacks.borrow_mut().appearance.take();
            if let Some(cb) = cb.as_mut() { cb(); }
            window.callbacks.borrow_mut().appearance = cb;
        }
    }

    pub fn run_tasks(&self) {
        assert!(self.dispatcher.is_main_thread());
        let mut pending = std::mem::take(&mut *self.dispatcher.tasks.lock().unwrap());
        let deadline = Instant::now() + Duration::from_millis(2);
        while let Some(runnable) = pending.pop_front() {
            runnable.run();
            if !pending.is_empty() && Instant::now() >= deadline {
                // Return to the Android Looper before bulk completions can
                // monopolize input and Choreographer. Older work keeps FIFO
                // precedence over jobs that arrived during this batch.
                {
                    let mut queue = self.dispatcher.tasks.lock().unwrap();
                    pending.append(&mut queue);
                    *queue = pending;
                }
                self.dispatcher.looper.schedule_tasks();
                break;
            }
        }
    }

    pub fn window(&self) -> Option<Rc<AndroidWindow>> {
        self.window.borrow().clone()
    }

    /// Resolves the outstanding Android document selection after staging content URIs.
    pub fn documents_selected(&self, outcome: PickResult) {
        if let Some(sender) = self.pending_documents.borrow_mut().take() {
            let _ = sender.send(outcome);
        }
    }

    /// Resolves an export after the selected document has been written and closed.
    pub fn document_exported(&self, outcome: ExportResult) {
        if let Some(sender) = self.pending_export.borrow_mut().take() {
            let _ = sender.send(outcome);
        }
    }

    fn document_dialog_busy(&self) -> bool {
        self.pending_documents.borrow().is_some() || self.pending_export.borrow().is_some()
    }

    pub fn shutdown(&self) {
        self.documents_selected(Ok(None));
        self.document_exported(Ok(None));
        let window = self.window.borrow_mut().take();
        if let Some(window) = window {
            window.detach();
            let close = window.callbacks.borrow_mut().close.take();
            if let Some(close) = close {
                close();
            }
        }
        if let Some(mut quit) = self.quit.borrow_mut().take() {
            quit();
        }
    }
}

#[derive(Debug)]
struct AndroidDisplay(Bounds<Pixels>);
impl PlatformDisplay for AndroidDisplay {
    fn id(&self) -> DisplayId {
        DisplayId::from_native(0)
    }
    fn uuid(&self) -> Result<uuid::Uuid> {
        Err(anyhow!(
            "Android Activity display does not expose a persistent hardware UUID"
        ))
    }
    fn bounds(&self) -> Bounds<Pixels> {
        self.0
    }
}
struct Keyboard;
impl PlatformKeyboardLayout for Keyboard {
    fn id(&self) -> &str {
        "android"
    }
    fn name(&self) -> &str {
        "Android"
    }
}

fn unsupported<T>(what: &str) -> Result<T> {
    Err(anyhow!("{what} is not wired to the Android Activity yet"))
}
fn result_channel<T>(value: T) -> oneshot::Receiver<T> {
    let (tx, rx) = oneshot::channel();
    let _ = tx.send(value);
    rx
}

impl Platform for AndroidPlatform {
    fn background_executor(&self) -> BackgroundExecutor {
        BackgroundExecutor::new(self.dispatcher.clone())
    }
    fn foreground_executor(&self) -> ForegroundExecutor {
        ForegroundExecutor::new(self.dispatcher.clone())
    }
    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.text.clone()
    }
    fn run(&self, ready: Box<dyn FnOnce()>) {
        assert!(self.dispatcher.is_main_thread());
        ready();
    }
    fn quit(&self) {
        self.dispatcher.looper.finish();
    }
    fn restart(&self, _binary: Option<PathBuf>) {
        self.dispatcher.looper.finish();
    }
    fn activate(&self, _: bool) {}
    fn hide(&self) {}
    fn hide_other_apps(&self) {}
    fn unhide_other_apps(&self) {}
    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        self.primary_display().into_iter().collect()
    }
    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        let bounds = self.window().map(|w| w.bounds()).or_else(|| {
            self.initial
                .borrow()
                .as_ref()
                .map(|(_, extent, scale)| geometry(*extent, *scale))
        })?;
        Some(Rc::new(AndroidDisplay(bounds)))
    }
    fn on_displays_changed(&self, _: Box<dyn FnMut()>) {}
    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.window().filter(|w| w.active.get()).map(|w| w.handle)
    }
    fn open_window(
        &self,
        handle: AnyWindowHandle,
        _: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        if self.window.borrow().is_some() {
            bail!("Android Activity has one GPUI window");
        }
        let (native, extent, scale) = self
            .initial
            .borrow_mut()
            .take()
            .ok_or_else(|| anyhow!("Android Surface is not ready"))?;
        let window = Rc::new(AndroidWindow {
            looper: self.dispatcher.looper.clone(),
            handle,
            surface: RefCell::new(None),
            atlas: NovaRendererAtlas::new(),
            options: RendererOptions {
                backend: self.backend,
                fallback: self.initial_fallback.get(),
                ..Default::default()
            },
            renderer_backend: Cell::new(None),
            geometry: Cell::new((extent, scale)),
            active: Cell::new(true),
            visible: Cell::new(true),
            frame: Cell::new(None),
            sender: RefCell::new(None),
            callbacks: RefCell::default(),
            input: RefCell::default(),
            pointer: Cell::new(point(px(0.), px(0.))),
            appearance: Cell::new(self.appearance.get()),
            redraw_logged: Cell::new(false),
            last_draw_error_log: Cell::new(None),
        });
        window.attach(native, extent, scale)?;
        self.window.replace(Some(window.clone()));
        Ok(Box::new(WindowRef(window)))
    }
    fn window_appearance(&self) -> WindowAppearance {
        self.appearance.get()
    }
    fn open_url(&self, url: &str) {
        self.dispatcher.looper.open_url(url);
    }
    fn on_open_urls(&self, _: Box<dyn FnMut(Vec<String>)>) {}
    fn register_url_scheme(&self, _: &str) -> Task<Result<()>> {
        Task::ready(unsupported("URL scheme"))
    }
    fn prompt_for_paths(&self, options: PathPromptOptions) -> oneshot::Receiver<PickResult> {
        self.prompt_for_files(options, &[])
    }

    fn prompt_for_files(&self, options: PathPromptOptions, extensions: &[&str]) -> oneshot::Receiver<PickResult> {
        if !options.files || options.directories {
            return result_channel(unsupported(
                "directory paths from Android storage providers",
            ));
        }
        if self.document_dialog_busy() {
            return result_channel(Err(anyhow!("Android document picker is already open")));
        }
        let (sender, receiver) = oneshot::channel();
        self.pending_documents.replace(Some(sender));
        if let Err(error) = self
            .dispatcher
            .looper
            .open_document_picker(options.multiple, extensions)
        {
            self.documents_selected(Err(error));
        }
        receiver
    }
    fn export_document(&self, source: &Path, name: &str, mime: &str) -> oneshot::Receiver<ExportResult> {
        if self.document_dialog_busy() {
            return result_channel(Err(anyhow!("Android document picker is already open")));
        }
        let (sender, receiver) = oneshot::channel();
        self.pending_export.replace(Some(sender));
        if let Err(error) = self.dispatcher.looper.create_document(source, name, mime) {
            self.document_exported(Err(error));
        }
        receiver
    }

    fn prompt_new_path(
        &self,
        _: &Path,
        _: Option<&str>,
    ) -> oneshot::Receiver<Result<Option<PathBuf>>> {
        result_channel(unsupported("save picker"))
    }
    fn can_select_mixed_paths(&self) -> bool {
        false
    }
    fn open_installed_application(&self, application_id: &str) -> Result<()> {
        if self.dispatcher.looper.open_installed_application(application_id)? {
            Ok(())
        } else {
            Err(anyhow!("installed application is not available"))
        }
    }
    fn reveal_path(&self, _: &Path) {}
    fn open_with_system(&self, _: &Path) {}
    fn on_quit(&self, cb: Box<dyn FnMut() -> bool>) {
        self.quit.replace(Some(cb));
    }
    fn on_reopen(&self, cb: Box<dyn FnMut()>) {
        self.reopen.replace(Some(cb));
    }
    fn set_menus(&self, _: Vec<Menu>, _: &Keymap) {}
    fn set_dock_menu(&self, _: Vec<MenuItem>, _: &Keymap) {}
    fn on_app_menu_action(&self, _: Box<dyn FnMut(&dyn Action)>) {}
    fn on_will_open_app_menu(&self, _: Box<dyn FnMut()>) {}
    fn on_validate_app_menu_command(&self, _: Box<dyn FnMut(&dyn Action) -> bool>) {}
    fn app_path(&self) -> Result<PathBuf> {
        Ok(self.files.clone())
    }
    fn path_for_auxiliary_executable(&self, _: &str) -> Result<PathBuf> {
        unsupported("desktop executables")
    }
    fn set_cursor_style(&self, _: CursorStyle) {}
    fn should_auto_hide_scrollbars(&self) -> bool {
        true
    }
    fn write_to_clipboard(&self, item: ClipboardItem) {
        if let Some(text) = item.text() {
            self.dispatcher.looper.write_clipboard(&text);
        }
    }
    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.dispatcher
            .looper
            .read_clipboard()
            .map(ClipboardItem::new_string)
    }
    fn write_credentials(&self, _: &str, _: &str, _: &[u8]) -> Task<Result<()>> {
        Task::ready(unsupported("Keystore"))
    }
    fn read_credentials(&self, _: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        Task::ready(unsupported("Keystore"))
    }
    fn delete_credentials(&self, _: &str) -> Task<Result<()>> {
        Task::ready(unsupported("Keystore"))
    }
    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        Box::new(Keyboard)
    }
    fn keyboard_mapper(&self) -> Arc<dyn PlatformKeyboardMapper> {
        Arc::new(DummyKeyboardMapper)
    }
    fn on_keyboard_layout_change(&self, _: Box<dyn FnMut()>) {}
}

fn geometry(extent: Size<DevicePixels>, scale: f32) -> Bounds<Pixels> {
    Bounds::new(
        point(px(0.), px(0.)),
        size(
            px(extent.width.0 as f32 / scale),
            px(extent.height.0 as f32 / scale),
        ),
    )
}

impl AndroidWindow {
    /// The backend that successfully created this window. This remains stable
    /// across Android Surface destruction and recreation.
    pub fn renderer_backend(&self) -> RendererBackend {
        self.renderer_backend.get().unwrap_or(self.options.backend)
    }

    fn bounds(&self) -> Bounds<Pixels> {
        let (extent, scale) = self.geometry.get();
        geometry(extent, scale)
    }

    pub fn attach(
        &self,
        window: NativeWindow,
        extent: Size<DevicePixels>,
        scale: f32,
    ) -> Result<()> {
        self.detach();
        let selected = self.renderer_backend.get();
        let preferred = selected.unwrap_or(match self.options.backend {
            RendererBackend::Auto => RendererBackend::platform_default(),
            backend => backend,
        });
        let create = |backend| {
            let options = RendererOptions { backend, ..self.options.clone() };
            NovaRenderer::with_atlas(
                &window,
                backend,
                &options,
                GpuSubmissionMode::Deferred,
                extent,
                false,
                self.atlas.clone(),
            )
        };
        let (backend, renderer) = match create(preferred) {
            Ok(renderer) => (preferred, renderer),
            Err(primary) => {
                // A recreated surface must keep the application's renderer
                // identity. Never migrate live GPUI extension resources.
                let alternate = selected.is_none().then(|| {
                    self.options.candidates(preferred).get(1).copied()
                }).flatten();
                let Some(alternate) = alternate else {
                    return Err(primary);
                };
                self.atlas.invalidate_residency();
                self.looper.diagnostic(
                    true,
                    &format!("GPUI {preferred:?} initialization failed: {primary:#}; trying {alternate:?}"),
                );
                let renderer = create(alternate).map_err(|fallback| {
                    anyhow!(
                        "GPUI could not open either Android backend; {preferred:?}: {primary:#}; {alternate:?}: {fallback:#}"
                    )
                })?;
                (alternate, renderer)
            }
        };
        self.renderer_backend.set(Some(backend));
        self.surface.replace(Some(Surface {
            renderer,
            _window: window,
        }));
        self.geometry.set((extent, scale));
        let mut resize = self.callbacks.borrow_mut().resize.take();
        if let Some(cb) = &mut resize {
            cb(self.bounds().size, scale);
        }
        self.callbacks.borrow_mut().resize = resize;
        self.visible(true);
        self.queue(PlatformFrameRequest::ui_commit());
        Ok(())
    }

    pub fn detach(&self) {
        let surface = self.surface.borrow_mut().take();
        self.visible(false);
        if let Some(surface) = surface {
            drop(surface);
            self.atlas.invalidate_residency();
            self.redraw_logged.set(false);
            self.last_draw_error_log.set(None);
            let mut notify = self.callbacks.borrow_mut().resources_lost.take();
            if let Some(notify) = &mut notify {
                notify();
            }
            self.callbacks.borrow_mut().resources_lost = notify;
        }
    }

    pub fn geometry_changed(&self, extent: Size<DevicePixels>, scale: f32) {
        if self.geometry.replace((extent, scale)) == (extent, scale) {
            return;
        }
        if let Some(surface) = self.surface.borrow_mut().as_mut() {
            surface.renderer.update_drawable_size(extent, None);
        }
        let mut cb = self.callbacks.borrow_mut().resize.take();
        if let Some(cb) = &mut cb {
            cb(self.bounds().size, scale);
        }
        self.callbacks.borrow_mut().resize = cb;
        self.queue(PlatformFrameRequest::ui_commit());
    }

    pub fn visible(&self, visible: bool) {
        if self.visible.replace(visible) == visible {
            return;
        }
        let mut cb = self.callbacks.borrow_mut().visible.take();
        if let Some(cb) = &mut cb {
            cb(if visible {
                WindowVisibility::Visible
            } else {
                WindowVisibility::Hidden
            });
        }
        self.callbacks.borrow_mut().visible = cb;
        if visible {
            self.queue(PlatformFrameRequest::ui_commit());
        }
    }

    pub fn focused(&self, active: bool) {
        if self.active.replace(active) == active {
            return;
        }
        let mut cb = self.callbacks.borrow_mut().active.take();
        if let Some(cb) = &mut cb {
            cb(active);
        }
        self.callbacks.borrow_mut().active = cb;
    }

    fn queue(&self, request: PlatformFrameRequest) {
        self.frame.set(Some(
            self.frame
                .get()
                .map_or(request, |pending| pending.merge(request)),
        ));
        if self.visible.get() && self.surface.borrow().is_some() {
            self.looper.schedule_frame();
        }
    }

    pub fn on_vsync(&self) {
        if !self.visible.get() || self.surface.borrow().is_none() {
            return;
        }
        if let Some(request) = self.frame.take()
            && let Some(sender) = self.sender.borrow().as_ref()
        {
            sender.request(request);
        }
    }

    pub fn dispatch(&self, input: PlatformInput) {
        let mut callback = self.callbacks.borrow_mut().input.take();
        if let Some(callback) = &mut callback {
            callback(input);
        }
        self.callbacks.borrow_mut().input = callback;
    }

    pub fn touch(&self, id: u64, action: i32, x: f32, y: f32, pressure: f32) {
        let phase = match action {
            0 => TouchPhase::Started,
            1 => TouchPhase::Moved,
            2 => TouchPhase::Ended,
            3 => TouchPhase::Cancelled,
            _ => return,
        };
        let scale = self.geometry.get().1;
        let position = point(px(x / scale), px(y / scale));
        self.pointer.set(position);
        self.dispatch(PlatformInput::Touch(TouchEvent {
            id: TouchId(id),
            phase,
            position,
            predicted_position: None,
            force: pressure.is_finite().then_some(pressure.clamp(0., 1.)),
        }));
    }

    pub fn has_surface(&self) -> bool {
        self.surface.borrow().is_some()
    }

    pub fn has_input(&self) -> bool {
        self.input.borrow().is_some()
    }

    pub fn with_input<T>(&self, f: impl FnOnce(&mut PlatformInputHandler) -> T) -> Option<T> {
        let mut handler = self.input.borrow_mut().take()?;
        let result = f(&mut handler);
        let mut slot = self.input.borrow_mut();
        if slot.is_none() {
            *slot = Some(handler);
        }
        Some(result)
    }
}

struct WindowRef(Rc<AndroidWindow>);
impl std::ops::Deref for WindowRef {
    type Target = AndroidWindow;
    fn deref(&self) -> &AndroidWindow {
        &self.0
    }
}
impl HasDisplayHandle for WindowRef {
    fn display_handle(&self) -> std::result::Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::android())
    }
}
impl HasWindowHandle for WindowRef {
    fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, HandleError> {
        // PlatformWindow is exposed to callers. A replaceable Surface cannot promise
        // the required borrow lifetime outside the owner; only Nova receives a raw handle.
        Err(HandleError::Unavailable)
    }
}

impl PlatformWindow for WindowRef {
    fn bounds(&self) -> Bounds<Pixels> {
        self.0.bounds()
    }
    fn is_maximized(&self) -> bool {
        false
    }
    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Windowed(self.bounds())
    }
    fn visibility(&self) -> WindowVisibility {
        if self.visible.get() {
            WindowVisibility::Visible
        } else {
            WindowVisibility::Hidden
        }
    }
    fn content_size(&self) -> Size<Pixels> {
        self.bounds().size
    }
    fn resize(&mut self, _: Size<Pixels>) {}
    fn scale_factor(&self) -> f32 {
        self.geometry.get().1
    }
    fn appearance(&self) -> WindowAppearance {
        self.appearance.get()
    }
    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(Rc::new(AndroidDisplay(self.bounds())))
    }
    fn mouse_position(&self) -> Point<Pixels> {
        self.pointer.get()
    }
    fn modifiers(&self) -> Modifiers {
        Modifiers::default()
    }
    fn capslock(&self) -> Capslock {
        Capslock::default()
    }
    fn set_input_handler(&mut self, input: PlatformInputHandler) {
        self.input.replace(Some(input));
    }
    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.input.borrow_mut().take()
    }
    fn prompt(
        &self,
        _: PromptLevel,
        _: &str,
        _: Option<&str>,
        _: &[PromptButton],
    ) -> Option<oneshot::Receiver<usize>> {
        None
    }
    fn activate(&self) {}
    fn is_active(&self) -> bool {
        self.active.get()
    }
    fn is_hovered(&self) -> bool {
        false
    }
    fn set_title(&mut self, _: &str) {}
    fn set_background_appearance(&self, _: WindowBackgroundAppearance) {}
    fn minimize(&self) {}
    fn zoom(&self) {}
    fn toggle_fullscreen(&self) {}
    fn is_fullscreen(&self) -> bool {
        false
    }
    fn request_native_close(&self) {
        self.looper.finish();
    }
    fn request_frame(&self, request: PlatformFrameRequest) {
        self.queue(request);
    }
    fn set_frame_request_sender(&self, sender: PlatformFrameRequestSender) {
        self.sender.replace(Some(sender));
    }
    fn on_input(&self, f: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.callbacks.borrow_mut().input = Some(f);
    }
    fn on_active_status_change(&self, f: Box<dyn FnMut(bool)>) {
        self.callbacks.borrow_mut().active = Some(f);
    }
    fn on_visibility_change(&self, f: Box<dyn FnMut(WindowVisibility)>) {
        self.callbacks.borrow_mut().visible = Some(f);
    }
    fn on_render_resources_lost(&self, f: Box<dyn FnMut()>) {
        self.callbacks.borrow_mut().resources_lost = Some(f);
    }
    fn on_resize(&self, f: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.callbacks.borrow_mut().resize = Some(f);
    }
    fn on_hover_status_change(&self, _: Box<dyn FnMut(bool)>) {}
    fn on_moved(&self, _: Box<dyn FnMut()>) {}
    fn on_should_close(&self, f: Box<dyn FnMut() -> bool>) {
        self.callbacks.borrow_mut().should_close = Some(f);
    }
    fn on_hit_test_window_control(&self, _: Box<dyn FnMut() -> Option<WindowControlArea>>) {}
    fn on_close(&self, f: Box<dyn FnOnce()>) {
        self.callbacks.borrow_mut().close = Some(f);
    }
    fn on_appearance_changed(&self, f: Box<dyn FnMut()>) {
        self.callbacks.borrow_mut().appearance = Some(f);
    }

    fn draw(&self, packet: PresentationPacket) -> PlatformFrameResult {
        let result = self
            .surface
            .borrow_mut()
            .as_mut()
            .map(|s| s.renderer.draw(packet));
        match result {
            Some(Ok(true)) => {
                if !self.redraw_logged.replace(true) {
                    let message = match self.renderer_backend() {
                        RendererBackend::NovaOpenGl => "GPUI OpenGL ES frame presented",
                        RendererBackend::NovaVulkan => "GPUI Vulkan frame presented",
                        _ => "GPUI frame presented",
                    };
                    self.looper.diagnostic(false, message);
                }
                PlatformFrameResult::Submitted
            }
            Some(Ok(false)) => {
                // A busy or recreated swapchain has not consumed the packet.
                // Retry the current publication; a separate UI invalidation
                // still merges its commit with this presentation request.
                self.queue(PlatformFrameRequest::presentation());
                PlatformFrameResult::Deferred
            }
            Some(Err(error)) => {
                let now = Instant::now();
                if self.last_draw_error_log.get().is_none_or(|last| {
                    now.duration_since(last) >= Duration::from_secs(1)
                }) {
                    self.last_draw_error_log.set(Some(now));
                    self.looper.diagnostic(true, &format!("GPUI draw: {error:#}"));
                }
                PlatformFrameResult::Deferred
            }
            None => PlatformFrameResult::Deferred,
        }
    }
    fn present_framebuffer_only(&self, packet: PresentationPacket) -> PlatformFrameResult {
        // Android samples retained animations on the UI lane. A presentation-only
        // tick still has real GPU work: submit the updated immutable packet through
        // the same Vulkan swapchain path as a scene commit, without relayout.
        self.draw(packet)
    }

    fn owns_scene_animations(&self) -> bool {
        false
    }
    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.atlas.platform_atlas()
    }
    fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.surface
            .borrow()
            .as_ref()
            .map(|s| s.renderer.gpu_specs())
    }
    fn update_ime_position(&self, _: Bounds<Pixels>) {}
}
