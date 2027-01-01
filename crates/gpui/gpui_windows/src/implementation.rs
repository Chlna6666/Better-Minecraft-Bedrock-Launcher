#![expect(
    unsafe_code,
    reason = "the Windows platform boundary calls Win32 and COM APIs"
)]

use std::{
    cell::{Cell, RefCell},
    ffi::OsStr,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use ::util::{ResultExt, paths::SanitizedPath};
use anyhow::{Context as _, Result, anyhow, bail};
use async_task::Runnable;
use collections::FxHashMap;
use futures::channel::oneshot::Receiver;
use itertools::Itertools;
use smallvec::SmallVec;
use windows::{
    UI::ViewManagement::UISettings,
    Win32::{
        Foundation::*,
        Graphics::Gdi::ScreenToClient,
        Security::Credentials::*,
        System::{
            Com::*,
            Ole::*,
            Power::{
                PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
            },
            SystemInformation::*,
            SystemServices::POWER_REQUEST_CONTEXT_VERSION,
            Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
        },
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, PROCESS_DPI_AWARENESS,
                PROCESS_PER_MONITOR_DPI_AWARE, SetProcessDpiAwareness,
                SetProcessDpiAwarenessContext,
            },
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
    core::*,
};
use ::winit::application::ApplicationHandler;
use ::winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};

use super::{
    apply_cursor_style_to_window, keystroke_from_winit, modifiers_from_winit,
    mouse_button_from_winit,
};
use gpui::*;
use gpui::diagnostics::performance_metrics::record_renderer_backend;
use crate::*;

const DISABLE_DIRECT_COMPOSITION: &str = "GPUI_DISABLE_DIRECT_COMPOSITION";

thread_local! {
    static ACTIVE_CONTEXT: RefCell<Option<(*const ActiveEventLoop, *mut WindowsApplication)>> = const { RefCell::new(None) };
    static MODAL_FOREGROUND_OWNER: RefCell<Option<Weak<WindowsPlatformInner>>> = const { RefCell::new(None) };
    static MODAL_FOREGROUND_DRAINING: Cell<bool> = const { Cell::new(false) };
}

/// Run a bounded slice of queued GPUI work while Win32 is in the native move/resize loop.
/// This pumps CPU UI work only; all backend rendering stays on the GPU RenderOwner.
pub(super) fn poll_modal_foreground_tasks() -> bool {
    MODAL_FOREGROUND_DRAINING.with(|draining| {
        if draining.replace(true) {
            return false;
        }
        let owner =
            MODAL_FOREGROUND_OWNER.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade));
        // At most 64 tasks or 2 ms of work per native message.
        let needs_more = owner.is_some_and(|owner| owner.run_foreground_tasks());
        draining.set(false);
        needs_more
    })
}

fn with_active_context<R>(
    f: impl FnOnce(&ActiveEventLoop, &mut WindowsApplication) -> R,
) -> Option<R> {
    ACTIVE_CONTEXT.with(|storage| {
        let (event_loop, app) = storage.borrow().as_ref().copied()?;
        // SAFETY: The pointers are only set while winit is executing callbacks on the same thread.
        Some(unsafe { f(&*event_loop, &mut *app) })
    })
}

#[derive(Debug)]
pub(crate) enum WindowsUserEvent {
    RunMainThreadTasks,
    DisplaysChanged,
    VSync(crate::vsync::VSyncEvent),
    RenderOwnerFrame {
        window_id: ::winit::window::WindowId,
    },
    /// Programmatic Window::remove_window bypasses winit CloseRequested.
    RemoveNativeWindow {
        window_id: ::winit::window::WindowId,
    },
    DockMenuAction(usize),
    ActivateApp,
    SetCursorStyle(CursorStyle),
    BeginNativeDrag {
        window_id: ::winit::window::WindowId,
        resize_edge: Option<ResizeEdge>,
    },
    Quit,
}

pub struct WindowsPlatform {
    inner: Rc<WindowsPlatformInner>,
    // The below members will never change throughout the entire lifecycle of the app.
    background_executor: BackgroundExecutor,
    foreground_executor: ForegroundExecutor,
    text_system: Arc<dyn PlatformTextSystem>,
    disable_direct_composition: bool,
    renderer_backend: RendererBackend,
    renderer_options: RendererOptions,
    event_loop_proxy: Arc<Mutex<Option<EventLoopProxy<WindowsUserEvent>>>>,
    vsync_scheduler: Arc<crate::vsync::VSyncScheduler>,
    ole_initialized: bool,
}

pub(crate) struct WindowsPlatformInner {
    state: RefCell<WindowsPlatformState>,
    /// Stops window commands before shutdown starts draining queued UI callbacks.
    native_owner_closing: Arc<AtomicBool>,
    // The below members will never change throughout the entire lifecycle of the app.
    main_receiver: flume::Receiver<Runnable>,
    main_thread_wakeup_pending: Arc<AtomicBool>,
}

struct PowerRequest {
    handle: HANDLE,
}

unsafe impl Send for PowerRequest {}

impl PowerRequest {
    fn prevent_idle_sleep(reason: &str) -> Result<Self> {
        let mut reason = reason.encode_utf16().chain([0]).collect::<Vec<_>>();
        let context = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(reason.as_mut_ptr()),
            },
        };
        let handle = unsafe { PowerCreateRequest(&context) }
            .context("failed to create a Windows power request")?;
        if let Err(error) = unsafe { PowerSetRequest(handle, PowerRequestSystemRequired) } {
            unsafe { CloseHandle(handle) }
                .context("failed to close the Windows power request")
                .log_err();
            return Err(error).context("failed to set the Windows power request");
        }
        Ok(Self { handle })
    }
}

impl Drop for PowerRequest {
    fn drop(&mut self) {
        unsafe { PowerClearRequest(self.handle, PowerRequestSystemRequired) }
            .context("failed to clear the Windows power request")
            .log_err();
        unsafe { CloseHandle(self.handle) }
            .context("failed to close the Windows power request")
            .log_err();
    }
}

#[derive(Default)]
struct PendingFileDrop {
    paths: SmallVec<[PathBuf; 2]>,
    submit_position: Option<Point<Pixels>>,
}

impl PendingFileDrop {
    fn push_hovered(&mut self, path: PathBuf) {
        if !self.paths.iter().any(|existing| existing == &path) {
            self.paths.push(path);
        }
    }

    fn mark_dropped(&mut self, path: PathBuf, position: Point<Pixels>) {
        self.push_hovered(path);
        self.submit_position = Some(position);
    }

    fn is_ready_to_submit(&self) -> bool {
        self.submit_position.is_some() && !self.paths.is_empty()
    }

    fn external_paths(&self) -> ExternalPaths {
        ExternalPaths::new(self.paths.clone())
    }
}

pub(crate) struct WindowsPlatformState {
    callbacks: PlatformCallbacks,
    menus: Vec<OwnedMenu>,
    jump_list: JumpList,
    cursor_style: CursorStyle,
    displays: Vec<WindowsDisplay>,
    display_ids: Rc<RefCell<super::WindowsDisplayIds>>,
    primary_display_id: Option<DisplayId>,
    active_window_handle: Option<AnyWindowHandle>,
    system_suspended: bool,
}

#[derive(Default)]
struct PlatformCallbacks {
    open_urls: Option<Box<dyn FnMut(Vec<String>)>>,
    quit: Option<Box<dyn FnMut() -> bool>>,
    reopen: Option<Box<dyn FnMut()>>,
    app_menu_action: Option<Box<dyn FnMut(&dyn Action)>>,
    will_open_app_menu: Option<Box<dyn FnMut()>>,
    validate_app_menu_command: Option<Box<dyn FnMut(&dyn Action) -> bool>>,
    keyboard_layout_change: Option<Box<dyn FnMut()>>,
    displays_changed: Option<Box<dyn FnMut()>>,
    system_sleep: Option<Box<dyn FnMut()>>,
    system_wake: Option<Box<dyn FnMut()>>,
}

impl WindowsPlatformState {
    fn new() -> Self {
        let callbacks = PlatformCallbacks::default();
        let jump_list = JumpList::new();

        Self {
            callbacks,
            jump_list,
            cursor_style: CursorStyle::Arrow,
            displays: Vec::new(),
            display_ids: Rc::default(),
            primary_display_id: None,
            active_window_handle: None,
            system_suspended: false,
            menus: Vec::new(),
        }
    }
}

fn create_windows_text_system(
    renderer_capabilities: RendererCapabilities,
) -> Result<Arc<dyn PlatformTextSystem>> {
    Ok(Arc::new(DirectWriteTextSystem::new(renderer_capabilities)?))
}

fn become_dpi_aware() {
    if set_process_dpi_awareness_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok()
        || set_process_dpi_awareness_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE).is_ok()
        || set_process_dpi_awareness(PROCESS_PER_MONITOR_DPI_AWARE).is_ok()
    {
        return;
    }

    // SAFETY: This process-wide DPI fallback is called before GPUI creates winit windows.
    unsafe {
        if !SetProcessDPIAware().as_bool() {
            log::debug!("failed to set process DPI awareness with legacy Windows API");
        }
    }
}

fn set_process_dpi_awareness_context(context: DPI_AWARENESS_CONTEXT) -> windows::core::Result<()> {
    // SAFETY: This process-wide DPI setting is only attempted during platform initialization,
    // before any GPUI platform window has been created.
    unsafe { SetProcessDpiAwarenessContext(context) }
}

fn set_process_dpi_awareness(awareness: PROCESS_DPI_AWARENESS) -> windows::core::Result<()> {
    // SAFETY: This process-wide DPI setting is only attempted during platform initialization,
    // before any GPUI platform window has been created.
    unsafe { SetProcessDpiAwareness(awareness) }
}

impl WindowsPlatform {
    fn new_common_parts(
        vsync_scheduler: Arc<crate::vsync::VSyncScheduler>,
    ) -> (
        Rc<WindowsPlatformInner>,
        BackgroundExecutor,
        ForegroundExecutor,
        Arc<Mutex<Option<EventLoopProxy<WindowsUserEvent>>>>,
    ) {
        let (main_sender, main_receiver) = flume::unbounded::<Runnable>();
        let main_thread_wakeup_pending = Arc::new(AtomicBool::new(false));
        let event_loop_proxy = Arc::new(Mutex::new(None));
        let native_owner_closing = Arc::new(AtomicBool::new(false));
        let inner = Rc::new(WindowsPlatformInner {
            state: RefCell::new(WindowsPlatformState::new()),
            native_owner_closing,
            main_receiver,
            main_thread_wakeup_pending: main_thread_wakeup_pending.clone(),
        });
        let dispatcher = Arc::new(WindowsDispatcher::new(
            main_sender,
            main_thread_wakeup_pending,
            event_loop_proxy.clone(),
            vsync_scheduler,
        ));
        let background_executor = BackgroundExecutor::new(dispatcher.clone());
        let foreground_executor = ForegroundExecutor::new(dispatcher);

        (
            inner,
            background_executor,
            foreground_executor,
            event_loop_proxy,
        )
    }

    pub fn new_headless() -> Self {
        let vsync_scheduler = Arc::new(crate::vsync::VSyncScheduler::new(|| gpui::default_frame_clock().interval()));
        let (inner, background_executor, foreground_executor, event_loop_proxy) =
            Self::new_common_parts(vsync_scheduler.clone());
        let renderer_backend = RendererBackend::HeadlessTest;
        let text_system = create_windows_text_system(renderer_backend.capabilities())
            .unwrap_or_else(|_| Arc::new(NoopTextSystem) as Arc<dyn PlatformTextSystem>);

        Self {
            inner,
            background_executor,
            foreground_executor,
            text_system,
            disable_direct_composition: true,
            renderer_backend,
            renderer_options: RendererOptions::with_backend(renderer_backend),
            event_loop_proxy,
            vsync_scheduler,
            ole_initialized: false,
        }
    }

    fn resolve_renderer_backend(renderer_options: &RendererOptions) -> Result<RendererBackend> {
        match renderer_options.backend {
            RendererBackend::Auto => {
                resolve_auto_renderer_backend(RendererBackend::available_backends(), |backend| {
                    match backend {
                        // OpenGL validates its version when the native context opens.
                        RendererBackend::NovaOpenGl => Ok(()),
                        RendererBackend::NovaDx11 | RendererBackend::NovaDx12 | RendererBackend::NovaVulkan => {
                            anyhow::ensure!(!enumerate_gpu_adapters(backend).is_empty(),
                                "{backend} enumerated no hardware adapters");
                            Ok(())
                        }
                        _ => bail!("{backend} is not a Windows auto GPU backend"),
                    }
                })
            }
            RendererBackend::NovaOpenGl => Ok(RendererBackend::NovaOpenGl),
            RendererBackend::NovaVulkan => Ok(RendererBackend::NovaVulkan),
            RendererBackend::NovaDx11 => Ok(RendererBackend::NovaDx11),
            RendererBackend::NovaDx12 | RendererBackend::NovaMetal => Ok(RendererBackend::NovaDx12),
            RendererBackend::HeadlessTest => {
                Err(anyhow!("headless test is not a Windows GPU backend"))
            }
        }
    }

    pub fn new(renderer_options: RendererOptions) -> Result<Self> {
        become_dpi_aware();
        unsafe {
            OleInitialize(None).context("unable to initialize Windows OLE")?;
        }

        let requested_renderer_backend = renderer_options.backend;
        let renderer_backend = match requested_renderer_backend {
            RendererBackend::HeadlessTest => RendererBackend::HeadlessTest,
            RendererBackend::Auto
            | RendererBackend::NovaOpenGl
            | RendererBackend::NovaVulkan
            | RendererBackend::NovaDx11
            | RendererBackend::NovaDx12
            | RendererBackend::NovaMetal => Self::resolve_renderer_backend(&renderer_options)?,
        };
        record_renderer_backend(renderer_backend);
        if matches!(
            requested_renderer_backend,
            RendererBackend::Auto
                | RendererBackend::NovaVulkan
                | RendererBackend::NovaDx11
                | RendererBackend::NovaDx12
                | RendererBackend::NovaMetal
        ) {
            log::info!(
                "GPUI Windows resolved renderer backend: {}",
                renderer_backend
            );
        }
        if renderer_backend != RendererBackend::HeadlessTest {
            let options = RendererOptions {
                backend: renderer_backend,
                ..renderer_options.clone()
            };
            if let Err(error) = gpui::platform::render_owner::prepare_renderer(options) {
                log::warn!("failed to queue GPUI renderer preparation: {error:#}");
            }
        }
        let text_system = create_windows_text_system(renderer_backend.capabilities())?;
        let disable_direct_composition = std::env::var(DISABLE_DIRECT_COMPOSITION)
            .is_ok_and(|value| value == "true" || value == "1");
        let vsync_scheduler = Arc::new(crate::vsync::VSyncScheduler::new(|| gpui::default_frame_clock().interval()));
        vsync_scheduler.set_unpaced(matches!(
            renderer_options.present_mode,
            gpui::PresentModePreference::Immediate
        ));
        let (inner, background_executor, foreground_executor, event_loop_proxy) =
            Self::new_common_parts(vsync_scheduler.clone());
        Ok(Self {
            inner,
            background_executor,
            foreground_executor,
            text_system,
            disable_direct_composition,
            renderer_backend,
            renderer_options,
            event_loop_proxy,
            vsync_scheduler,
            ole_initialized: true,
        })
    }

    fn generate_creation_info(&self) -> WindowCreationInfo {
        let platform = Rc::downgrade(&self.inner);
        let end_session_platform = platform.clone();
        WindowCreationInfo {
            executor: self.foreground_executor.clone(),
            display_ids: self.inner.state.borrow().display_ids.clone(),
            power_event: Rc::new(move |wparam| {
                if let Some(platform) = platform.upgrade() {
                    platform.handle_power_broadcast(wparam);
                }
            }),
            end_session_event: Rc::new(move || {
                end_session_platform
                    .upgrade()
                    .map_or(true, |platform| platform.handle_end_session())
            }),
            disable_direct_composition: self.disable_direct_composition,
            renderer_backend: self.renderer_backend,
            renderer_options: self.renderer_options.clone(),
            vsync_scheduler: self.vsync_scheduler.clone(),
        }
    }

    fn set_dock_menus(&self, menus: Vec<MenuItem>) {
        let mut actions = Vec::new();
        menus.into_iter().for_each(|menu| {
            if let Some(dock_menu) = DockMenuItem::new(menu).log_err() {
                actions.push(dock_menu);
            }
        });
        let mut lock = self.inner.state.borrow_mut();
        lock.jump_list.dock_menus = actions;
        update_jump_list(&lock.jump_list).log_err();
    }

    fn update_jump_list(
        &self,
        menus: Vec<MenuItem>,
        entries: Vec<SmallVec<[PathBuf; 2]>>,
    ) -> Vec<SmallVec<[PathBuf; 2]>> {
        let mut actions = Vec::new();
        menus.into_iter().for_each(|menu| {
            if let Some(dock_menu) = DockMenuItem::new(menu).log_err() {
                actions.push(dock_menu);
            }
        });
        let mut lock = self.inner.state.borrow_mut();
        lock.jump_list.dock_menus = actions;
        lock.jump_list.recent_workspaces = entries;
        update_jump_list(&lock.jump_list)
            .log_err()
            .unwrap_or_default()
    }
}

fn resolve_auto_renderer_backend(
    backends: &[RendererBackend],
    mut backend_available: impl FnMut(RendererBackend) -> Result<()>,
) -> Result<RendererBackend> {
    let mut unavailable = Vec::new();

    for backend in backends {
        match backend_available(*backend) {
            Ok(()) => return Ok(*backend),
            Err(error) => {
                log::warn!("GPUI Windows auto renderer skipped {backend}: {error}");
                unavailable.push(format!("{backend}: {error}"));
            }
        }
    }

    if unavailable.is_empty() {
        bail!("GPUI Windows auto renderer has no compiled GPU backends");
    }

    bail!(
        "GPUI Windows auto renderer found no usable GPU backend; checked {}",
        unavailable.join("; ")
    );
}

impl Platform for WindowsPlatform {
    fn service_driver_messages(&self) {
        crate::service_driver_messages();
    }

    fn background_executor(&self) -> BackgroundExecutor {
        self.background_executor.clone()
    }

    fn foreground_executor(&self) -> ForegroundExecutor {
        self.foreground_executor.clone()
    }

    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.text_system.clone()
    }

    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        Box::new(
            WindowsKeyboardLayout::new()
                .log_err()
                .unwrap_or(WindowsKeyboardLayout::unknown()),
        )
    }

    fn keyboard_mapper(&self) -> Arc<dyn PlatformKeyboardMapper> {
        Arc::new(WindowsKeyboardMapper::new())
    }

    fn on_displays_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner.state.borrow_mut().callbacks.displays_changed = Some(callback);
    }

    fn on_keyboard_layout_change(&self, callback: Box<dyn FnMut()>) {
        self.inner
            .state
            .borrow_mut()
            .callbacks
            .keyboard_layout_change = Some(callback);
    }

    fn on_system_sleep(&self, callback: Box<dyn FnMut()>) {
        self.inner.state.borrow_mut().callbacks.system_sleep = Some(callback);
    }

    fn on_system_wake(&self, callback: Box<dyn FnMut()>) {
        self.inner.state.borrow_mut().callbacks.system_wake = Some(callback);
    }

    fn prevent_idle_sleep(&self, reason: &str) -> Task<Result<ActivityGuard>> {
        Task::ready(
            PowerRequest::prevent_idle_sleep(reason)
                .map(|request| ActivityGuard::new(move || drop(request))),
        )
    }

    fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>) {
        let mut builder = EventLoop::<WindowsUserEvent>::with_user_event();
        #[cfg(feature = "test-support")]
        {
            use ::winit::platform::windows::EventLoopBuilderExtWindows;
            // Rust's test harness runs native window fixtures on a test thread.
            builder.with_any_thread(true);
        }
        let event_loop = builder.build().expect("event loop");
        {
            let mut lock = self.event_loop_proxy.lock().unwrap();
            *lock = Some(event_loop.create_proxy());
        }
        MODAL_FOREGROUND_OWNER.with(|slot| {
            *slot.borrow_mut() = Some(Rc::downgrade(&self.inner));
        });
        let inner = self.inner.clone();
        let event_loop_proxy = self.event_loop_proxy.clone();
        let mut application = WindowsApplication {
            display_listener: None,
            inner,
            on_finish_launching: Some(on_finish_launching),
            event_loop_proxy,
            windows: FxHashMap::default(),
            focused_window_id: None,
            current_modifiers: Modifiers::default(),
            hovered_window_id: None,
            pending_file_drops: FxHashMap::default(),
            vsync_scheduler: self.vsync_scheduler.clone(),
        };
        let proxy = event_loop.create_proxy();
        if let Err(error) = crate::vsync::spawn_vsync_thread(
            move |event| proxy.send_event(WindowsUserEvent::VSync(event)).is_ok(),
            self.vsync_scheduler.clone(),
        ) {
            log::error!("failed to start GPUI Windows DWM frame pacing: {error}");
        }
        let _desktop_visibility = crate::window::DesktopVisibilityListener::install();
        if let Err(error) = event_loop.run_app(&mut application) {
            log::error!("Windows native event loop failed: {error}");
        }
        MODAL_FOREGROUND_OWNER.with(|slot| *slot.borrow_mut() = None);
    }

    fn quit(&self) {
        self.inner
            .native_owner_closing
            .store(true, Ordering::Release);
        super::hide_native_windows();
        if let Some(proxy) = self.event_loop_proxy.lock().unwrap().clone() {
            let _ = proxy.send_event(WindowsUserEvent::Quit);
        }
    }

    fn restart(&self, binary_path: Option<PathBuf>) {
        let pid = std::process::id();
        let Some(app_path) = binary_path.or(self.app_path().log_err()) else {
            return;
        };
        let script = format!(
            r#"
            $pidToWaitFor = {}
            $exePath = "{}"

            while ($true) {{
                $process = Get-Process -Id $pidToWaitFor -ErrorAction SilentlyContinue
                if (-not $process) {{
                    Start-Process -FilePath $exePath
                    break
                }}
                Start-Sleep -Seconds 0.1
            }}
            "#,
            pid,
            app_path.display(),
        );

        #[allow(
            clippy::disallowed_methods,
            reason = "We are restarting ourselves, using std command thus is fine"
        )]
        let restart_process = util::command::new_std_command("powershell.exe")
            .arg("-command")
            .arg(script)
            .spawn();

        match restart_process {
            Ok(_) => self.quit(),
            Err(e) => log::error!("failed to spawn restart script: {:?}", e),
        }
    }

    fn activate(&self, _ignoring_other_apps: bool) {
        if with_active_context(|_event_loop, app| app.activate_window()).is_none() {
            if let Some(proxy) = self.event_loop_proxy.lock().unwrap().clone() {
                let _ = proxy.send_event(WindowsUserEvent::ActivateApp);
            }
        }
    }

    fn hide(&self) {}

    // todo(windows)
    fn hide_other_apps(&self) {
        unimplemented!()
    }

    // todo(windows)
    fn unhide_other_apps(&self) {
        unimplemented!()
    }

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        if self.inner.state.borrow().displays.is_empty() {
            let _ = with_active_context(|event_loop, app| app.refresh_display_cache(event_loop));
        }

        self.inner
            .state
            .borrow()
            .displays
            .iter()
            .cloned()
            .map(|display| Rc::new(display) as Rc<dyn PlatformDisplay>)
            .collect()
    }

    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        if self.inner.state.borrow().displays.is_empty() {
            let _ = with_active_context(|event_loop, app| app.refresh_display_cache(event_loop));
        }

        let state = self.inner.state.borrow();
        let primary_id = state.primary_display_id?;
        state
            .displays
            .iter()
            .find(|display| display.id() == primary_id)
            .cloned()
            .map(|display| Rc::new(display) as Rc<dyn PlatformDisplay>)
    }

    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.inner.state.borrow().active_window_handle
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        options: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        let creation_info = self.generate_creation_info();
        let cursor_style = self.inner.state.borrow().cursor_style;
        let window = with_active_context(|event_loop, app| {
            let event_loop_proxy = app
                .event_loop_proxy
                .lock()
                .map_err(|_| anyhow!("Windows event loop proxy mutex is poisoned"))?
                .clone()
                .context("Windows event loop proxy is not initialized")?;
            let window =
                WindowsWindow::new(event_loop, handle, options, creation_info, event_loop_proxy)?;
            let window_id = window.window_id();
            apply_cursor_style_to_window(window.window(), cursor_style);
            app.windows.insert(window_id, window.clone());
            window.window().request_redraw();
            Ok::<_, anyhow::Error>(window)
        })
        .context("winit event loop is not active")??;

        Ok(Box::new(window))
    }

    fn window_appearance(&self) -> WindowAppearance {
        system_appearance().log_err().unwrap_or_default()
    }

    fn open_url(&self, url: &str) {
        if url.is_empty() {
            return;
        }
        let url_string = url.to_string();
        self.background_executor()
            .spawn(async move {
                open_target(&url_string)
                    .with_context(|| format!("Opening url: {}", url_string))
                    .log_err();
            })
            .detach();
    }

    fn on_open_urls(&self, callback: Box<dyn FnMut(Vec<String>)>) {
        self.inner.state.borrow_mut().callbacks.open_urls = Some(callback);
    }

    fn prompt_for_paths(
        &self,
        options: PathPromptOptions,
    ) -> Receiver<Result<Option<Vec<PathBuf>>>> {
        // HWND is a process-local opaque handle. Move only its integer value across the worker
        // boundary so the windows crate's raw handle wrapper itself does not need to be Send.
        let owner = with_active_context(|_event_loop, app| app.focused_window_hwnd())
            .flatten()
            .map(|hwnd| hwnd.0 as isize);
        crate::dialogs::spawn_sta_dialog("gpui-file-open-dialog", move || {
            let owner = owner.map(|raw| HWND(raw as *mut _));
            file_open_dialog(options, owner)
        })
    }

    fn prompt_new_path(
        &self,
        directory: &Path,
        suggested_name: Option<&str>,
    ) -> Receiver<Result<Option<PathBuf>>> {
        let directory = directory.to_owned();
        let suggested_name = suggested_name.map(str::to_owned);
        let owner = with_active_context(|_event_loop, app| app.focused_window_hwnd())
            .flatten()
            .map(|hwnd| hwnd.0 as isize);
        crate::dialogs::spawn_sta_dialog("gpui-file-save-dialog", move || {
            let owner = owner.map(|raw| HWND(raw as *mut _));
            file_save_dialog(directory, suggested_name, owner)
        })
    }

    fn can_select_mixed_paths(&self) -> bool {
        // The FOS_PICKFOLDERS flag toggles between "only files" and "only folders".
        false
    }

    fn reveal_path(&self, path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        let path = path.to_path_buf();
        self.background_executor()
            .spawn(async move {
                open_target_in_explorer(&path)
                    .with_context(|| format!("Revealing path {} in explorer", path.display()))
                    .log_err();
            })
            .detach();
    }

    fn open_with_system(&self, path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        let path = path.to_path_buf();
        self.background_executor()
            .spawn(async move {
                open_target(&path)
                    .with_context(|| format!("Opening {} with system", path.display()))
                    .log_err();
            })
            .detach();
    }

    fn on_quit(&self, callback: Box<dyn FnMut() -> bool>) {
        self.inner.state.borrow_mut().callbacks.quit = Some(callback);
    }

    fn on_reopen(&self, callback: Box<dyn FnMut()>) {
        self.inner.state.borrow_mut().callbacks.reopen = Some(callback);
    }

    fn set_menus(&self, menus: Vec<Menu>, _keymap: &Keymap) {
        self.inner.state.borrow_mut().menus = menus.into_iter().map(|menu| menu.owned()).collect();
    }

    fn menus(&self) -> Option<Vec<OwnedMenu>> {
        Some(self.inner.state.borrow().menus.clone())
    }

    fn set_dock_menu(&self, menus: Vec<MenuItem>, _keymap: &Keymap) {
        self.set_dock_menus(menus);
    }

    fn on_app_menu_action(&self, callback: Box<dyn FnMut(&dyn Action)>) {
        self.inner.state.borrow_mut().callbacks.app_menu_action = Some(callback);
    }

    fn on_will_open_app_menu(&self, callback: Box<dyn FnMut()>) {
        self.inner.state.borrow_mut().callbacks.will_open_app_menu = Some(callback);
    }

    fn on_validate_app_menu_command(&self, callback: Box<dyn FnMut(&dyn Action) -> bool>) {
        self.inner
            .state
            .borrow_mut()
            .callbacks
            .validate_app_menu_command = Some(callback);
    }

    fn app_path(&self) -> Result<PathBuf> {
        Ok(std::env::current_exe()?)
    }

    // todo(windows)
    fn path_for_auxiliary_executable(&self, _name: &str) -> Result<PathBuf> {
        anyhow::bail!("not yet implemented");
    }

    fn set_cursor_style(&self, style: CursorStyle) {
        let mut lock = self.inner.state.borrow_mut();
        if lock.cursor_style == style {
            return;
        }
        lock.cursor_style = style;
        drop(lock);

        if with_active_context(|_event_loop, app| {
            for window in app.windows.values() {
                apply_cursor_style_to_window(window.window(), style);
            }
        })
        .is_none()
        {
            if let Some(proxy) = self.event_loop_proxy.lock().unwrap().clone() {
                let _ = proxy.send_event(WindowsUserEvent::SetCursorStyle(style));
            }
        }
    }

    fn should_auto_hide_scrollbars(&self) -> bool {
        query_auto_hide_scrollbars().log_err().unwrap_or(false)
    }

    fn write_to_clipboard(&self, item: ClipboardItem) {
        if let Err(error) = write_to_clipboard(item) {
            log::error!("Failed to write clipboard: {error:#}");
        }
    }

    fn try_write_to_clipboard(&self, item: ClipboardItem) -> Result<()> {
        write_to_clipboard(item)
    }

    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        read_from_clipboard()
    }

    fn write_credentials(&self, url: &str, username: &str, password: &[u8]) -> Task<Result<()>> {
        let password = password.to_vec();
        let mut username = username.encode_utf16().chain(Some(0)).collect_vec();
        let mut target_name = windows_credentials_target_name(url)
            .encode_utf16()
            .chain(Some(0))
            .collect_vec();
        // Windows Credential Manager calls are synchronous and may hit disk/LSA work. Keep them
        // off the GPUI foreground executor so login/token persistence cannot stall input or frames.
        self.background_executor().spawn(async move {
            let credentials = CREDENTIALW {
                LastWritten: unsafe { GetSystemTimeAsFileTime() },
                Flags: CRED_FLAGS(0),
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR::from_raw(target_name.as_mut_ptr()),
                CredentialBlobSize: password.len() as u32,
                CredentialBlob: password.as_ptr() as *mut _,
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                UserName: PWSTR::from_raw(username.as_mut_ptr()),
                ..CREDENTIALW::default()
            };
            unsafe { CredWriteW(&credentials, 0) }?;
            Ok(())
        })
    }

    fn read_credentials(&self, url: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        let target_name = windows_credentials_target_name(url)
            .encode_utf16()
            .chain(Some(0))
            .collect_vec();
        // Windows Credential Manager calls are synchronous and may hit disk/LSA work. Keep them
        // off the GPUI foreground executor so login/token persistence cannot stall input or frames.
        self.background_executor().spawn(async move {
            let mut credentials: *mut CREDENTIALW = std::ptr::null_mut();
            unsafe {
                CredReadW(
                    PCWSTR::from_raw(target_name.as_ptr()),
                    CRED_TYPE_GENERIC,
                    None,
                    &mut credentials,
                )?
            };

            if credentials.is_null() {
                return Ok(None);
            }

            // SAFETY: CredReadW succeeded, so this points to a valid CREDENTIALW until CredFree.
            let result = unsafe { username_and_password(&*credentials) };
            unsafe { CredFree(credentials as *const _ as _) };
            result.map(Some)
        })
    }

    fn delete_credentials(&self, url: &str) -> Task<Result<()>> {
        let target_name = windows_credentials_target_name(url)
            .encode_utf16()
            .chain(Some(0))
            .collect_vec();
        // Windows Credential Manager calls are synchronous and may hit disk/LSA work. Keep them
        // off the GPUI foreground executor so login/token persistence cannot stall input or frames.
        self.background_executor().spawn(async move {
            unsafe {
                CredDeleteW(
                    PCWSTR::from_raw(target_name.as_ptr()),
                    CRED_TYPE_GENERIC,
                    None,
                )?
            };
            Ok(())
        })
    }

    fn register_url_scheme(&self, _: &str) -> Task<anyhow::Result<()>> {
        Task::ready(Err(anyhow!("register_url_scheme unimplemented")))
    }

    fn perform_dock_menu_action(&self, action: usize) {
        if let Some(proxy) = self.event_loop_proxy.lock().unwrap().clone() {
            proxy
                .send_event(WindowsUserEvent::DockMenuAction(action))
                .log_err();
        }
    }

    fn update_jump_list(
        &self,
        menus: Vec<MenuItem>,
        entries: Vec<SmallVec<[PathBuf; 2]>>,
    ) -> Vec<SmallVec<[PathBuf; 2]>> {
        self.update_jump_list(menus, entries)
    }
}

impl WindowsPlatformInner {
    pub(crate) fn handle_end_session(&self) -> bool {
        let callback = self.state.borrow_mut().callbacks.quit.take();
        let Some(mut callback) = callback else {
            return true;
        };

        let completed = callback();
        let mut state = self.state.borrow_mut();
        if state.callbacks.quit.is_none() {
            state.callbacks.quit = Some(callback);
        }
        completed
    }

    pub(crate) fn handle_power_broadcast(&self, wparam: WPARAM) {
        let suspended = match wparam.0 as u32 {
            PBT_APMSUSPEND => true,
            PBT_APMRESUMEAUTOMATIC => false,
            _ => return,
        };

        let callback = {
            let mut state = self.state.borrow_mut();
            if state.system_suspended == suspended {
                return;
            }
            state.system_suspended = suspended;
            if suspended {
                state.callbacks.system_sleep.take()
            } else {
                state.callbacks.system_wake.take()
            }
        };

        if let Some(mut callback) = callback {
            callback();
            let mut state = self.state.borrow_mut();
            let slot = if suspended {
                &mut state.callbacks.system_sleep
            } else {
                &mut state.callbacks.system_wake
            };
            if slot.is_none() {
                *slot = Some(callback);
            }
        }
    }

    #[inline]
    fn run_foreground_tasks(&self) -> bool {
        let has_pending_tasks = drain_foreground_tasks(
            || self.main_receiver.try_recv().ok(),
            || !self.main_receiver.is_empty(),
        );
        if has_pending_tasks {
            return true;
        }

        // Keep the wakeup coalesced while polling tasks. A runnable may schedule itself again;
        // clearing this flag before the drain would post another winit user event for every
        // batch and can prevent the Windows message queue from reaching input and redraw events.
        self.main_thread_wakeup_pending
            .store(false, Ordering::Release);
        if self.main_receiver.is_empty() {
            false
        } else {
            self.main_thread_wakeup_pending
                .store(true, Ordering::Release);
            true
        }
    }

    pub(crate) fn handle_dock_action_event(&self, action_idx: usize) -> Option<isize> {
        let mut lock = self.state.borrow_mut();
        let mut callback = lock.callbacks.app_menu_action.take()?;
        let Some(action) = lock
            .jump_list
            .dock_menus
            .get(action_idx)
            .map(|dock_menu| dock_menu.action.boxed_clone())
        else {
            lock.callbacks.app_menu_action = Some(callback);
            log::error!("Dock menu for index {action_idx} not found");
            return Some(1);
        };
        drop(lock);
        callback(&*action);
        self.state.borrow_mut().callbacks.app_menu_action = Some(callback);
        Some(0)
    }
}

struct WindowsApplication {
    display_listener: Option<super::display_events::DisplayEventListener>,
    inner: Rc<WindowsPlatformInner>,
    on_finish_launching: Option<Box<dyn FnOnce()>>,
    event_loop_proxy: Arc<Mutex<Option<EventLoopProxy<WindowsUserEvent>>>>,
    windows: FxHashMap<::winit::window::WindowId, WindowsWindow>,
    focused_window_id: Option<::winit::window::WindowId>,
    current_modifiers: Modifiers,
    hovered_window_id: Option<::winit::window::WindowId>,
    pending_file_drops: FxHashMap<::winit::window::WindowId, PendingFileDrop>,
    vsync_scheduler: Arc<crate::vsync::VSyncScheduler>,
}

#[cfg(test)]
mod pending_file_drop_tests {
    use super::PendingFileDrop;
    use gpui::{point, px};
    use std::path::PathBuf;

    #[test]
    fn multi_file_drop_submits_only_after_every_hovered_path_arrives() {
        let mut pending = PendingFileDrop::default();
        pending.push_hovered(PathBuf::from("a.mcpack"));
        pending.push_hovered(PathBuf::from("b.mcpack"));
        pending.push_hovered(PathBuf::from("c.mcpack"));

        pending.mark_dropped(PathBuf::from("a.mcpack"), point(px(0.0), px(0.0)));
        assert!(pending.is_ready_to_submit());
        pending.mark_dropped(PathBuf::from("b.mcpack"), point(px(0.0), px(0.0)));
        pending.mark_dropped(PathBuf::from("c.mcpack"), point(px(0.0), px(0.0)));
        assert_eq!(pending.external_paths().paths().len(), 3);
    }

    #[test]
    fn repeated_hover_and_drop_events_do_not_duplicate_paths() {
        let mut pending = PendingFileDrop::default();
        pending.push_hovered(PathBuf::from("a.mcpack"));
        pending.push_hovered(PathBuf::from("a.mcpack"));

        pending.mark_dropped(PathBuf::from("a.mcpack"), point(px(0.0), px(0.0)));
        pending.mark_dropped(PathBuf::from("a.mcpack"), point(px(1.0), px(1.0)));
        assert!(pending.is_ready_to_submit());
        assert_eq!(pending.external_paths().paths().len(), 1);
        assert_eq!(pending.submit_position, Some(point(px(1.0), px(1.0))));
    }
}

impl WindowsApplication {
    fn close_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: ::winit::window::WindowId,
        notify_gpui: bool,
    ) {
        let Some(window) = self.windows.get(&window_id).cloned() else {
            return;
        };
        // Native HWND visibility is a UI operation, not a GPU retirement fence.
        // Hide only the requested window before invoking GPUI close observers:
        // on DX12 a swapchain can remain alive on the shared GPU owner until
        // in-flight work is retired, but that must not leave a child on screen
        // or delay the main window's input/message loop.
        window.window().set_visible(false);
        // A native CloseRequested notifies GPUI once. A programmatic close
        // was already acknowledged by GPUI before this event was queued.
        if notify_gpui {
            window.invoke_close();
        }
        log::debug!(
            "GPUI native window close: window_id={:?} notify_gpui={} remaining={}",
            window_id,
            notify_gpui,
            self.windows.len().saturating_sub(1)
        );
        if self.hovered_window_id == Some(window_id) {
            self.hovered_window_id = None;
        }
        if self.focused_window_id == Some(window_id) {
            self.focused_window_id = None;
        }
        self.windows.remove(&window_id);
        self.sync_active_window_handle();
        if self.windows.is_empty() {
            self.inner
                .native_owner_closing
                .store(true, Ordering::Release);
            event_loop.exit();
        }
    }

    fn run_foreground_tasks(&self, event_loop: &ActiveEventLoop) {
        let control_flow = if self.inner.run_foreground_tasks() {
            ControlFlow::Poll
        } else {
            ControlFlow::Wait
        };
        event_loop.set_control_flow(control_flow);
    }

    fn dispatch_pending_window_updates(&self, timing: crate::vsync::VSyncEventTiming, monitor: Option<isize>) {
        let event_received_at = Instant::now();
        // A global DWM cadence is not a global redraw. Static companion windows
        // incur no per-tick work. Release the window-map borrow before dispatch:
        // GPUI callbacks are allowed to close/create other windows reentrantly.
        let windows = self
            .windows
            .values()
            .filter(|window| monitor.is_none_or(|monitor| window.native_monitor() == Some(monitor)))
            .filter(|window| window.has_pending_native_frame())
            .cloned()
            .collect::<Vec<_>>();
        for window in windows {
            window.dispatch_pending_update_from_vsync(timing, event_received_at);
        }
    }

    fn refresh_display_cache(&mut self, event_loop: &ActiveEventLoop) {
        let display_ids = self.inner.state.borrow().display_ids.clone();
        let displays: Vec<WindowsDisplay> = event_loop
            .available_monitors()
            .map(|monitor| {
                WindowsDisplay::from_monitor_handle(display_ids.borrow_mut().id(&monitor), &monitor)
            })
            .collect();
        let primary_display_id = event_loop.primary_monitor().and_then(|primary_monitor| {
            displays
                .iter()
                .find(|display| display.matches_monitor(&primary_monitor))
                .map(PlatformDisplay::id)
        });

        let mut state = self.inner.state.borrow_mut();
        let changed = state.displays != displays;
        state.displays = displays;
        state.primary_display_id = primary_display_id;
        if changed {
            let count = state.displays.len();
            let callback = state.callbacks.displays_changed.take();
            drop(state);
            self.vsync_scheduler.reset_output_clocks(count);
            for window in self.windows.values() {
                if window.has_pending_native_frame() {
                    window.request_native_frame_tick();
                }
            }
            if let Some(mut callback) = callback {
                callback();
                self.inner
                    .state
                    .borrow_mut()
                    .callbacks
                    .displays_changed
                    .get_or_insert(callback);
            }
        }
    }

    fn sync_active_window_handle(&mut self) {
        let active_window_handle = self
            .focused_window_id
            .and_then(|window_id| self.windows.get(&window_id))
            .map(|window| window.0.handle);
        self.inner.state.borrow_mut().active_window_handle = active_window_handle;
    }

    fn activate_window(&mut self) {
        let window = self
            .focused_window_id
            .and_then(|window_id| self.windows.get(&window_id))
            .or_else(|| self.windows.values().next())
            .cloned();

        if let Some(window) = window {
            window.activate();
        }
    }

    fn flush_pending_file_drops(&mut self) {
        let ready = self
            .pending_file_drops
            .iter()
            .filter_map(|(window_id, pending)| pending.is_ready_to_submit().then_some(*window_id))
            .collect::<Vec<_>>();

        for window_id in ready {
            let Some(pending) = self.pending_file_drops.remove(&window_id) else {
                continue;
            };
            let Some(position) = pending.submit_position else {
                continue;
            };
            let Some(window) = self.windows.get(&window_id).cloned() else {
                continue;
            };

            let paths = ExternalPaths::new(pending.paths);
            let mut state = window.0.state.borrow_mut();
            let input_callback = state.callbacks.input.take();
            drop(state);
            if let Some(mut callback) = input_callback {
                // Winit emits one DroppedFile event per path. Waiting until AboutToWait
                // preserves the entire native event burst as one logical ExternalPaths drop,
                // without guessing completion from HoveredFile coverage.
                let _ = callback(PlatformInput::FileDrop(FileDropEvent::Entered {
                    position,
                    paths,
                }));
                let _ = callback(PlatformInput::FileDrop(FileDropEvent::Submit { position }));
                window.0.state.borrow_mut().callbacks.input = Some(callback);
            }
        }
    }

    fn focused_window_hwnd(&self) -> Option<HWND> {
        self.focused_window_id
            .and_then(|window_id| self.windows.get(&window_id))
            .and_then(WindowsWindow::native_hwnd)
    }
}

fn current_cursor_position(hwnd: HWND, scale_factor: f32) -> Option<Point<Pixels>> {
    let mut cursor = POINT::default();
    unsafe {
        GetCursorPos(&mut cursor).ok()?;
        if !ScreenToClient(hwnd, &mut cursor).as_bool() {
            return None;
        }
    }
    Some(point(
        px(cursor.x as f32 / scale_factor),
        px(cursor.y as f32 / scale_factor),
    ))
}

impl ApplicationHandler<WindowsUserEvent> for WindowsApplication {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.display_listener.is_none() {
            let proxy = self
                .event_loop_proxy
                .lock()
                .ok()
                .and_then(|proxy| proxy.clone());
            if let Some(proxy) = proxy {
                self.display_listener =
                    super::display_events::DisplayEventListener::new(event_loop, proxy).log_err();
            }
        }
        ACTIVE_CONTEXT.with(|storage| {
            *storage.borrow_mut() = Some((event_loop as *const _, self as *mut _));
        });
        self.refresh_display_cache(event_loop);
        if let Some(on_finish_launching) = self.on_finish_launching.take() {
            on_finish_launching();
        }
        ACTIVE_CONTEXT.with(|storage| {
            *storage.borrow_mut() = None;
        });
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: WindowsUserEvent) {
        ACTIVE_CONTEXT.with(|storage| {
            *storage.borrow_mut() = Some((event_loop as *const _, self as *mut _));
        });
        match event {
            WindowsUserEvent::RunMainThreadTasks => self.run_foreground_tasks(event_loop),
            WindowsUserEvent::DisplaysChanged => self.refresh_display_cache(event_loop),
            WindowsUserEvent::VSync(crate::vsync::VSyncEvent::Compositor) => {
                if let Some(timing) = self.vsync_scheduler.take_vsync() {
                    self.dispatch_pending_window_updates(timing, None);
                }
            }
            WindowsUserEvent::VSync(crate::vsync::VSyncEvent::Output { monitor, generation }) => {
                if let Some(timing) = self.vsync_scheduler.take_output_vsync(monitor, generation) {
                    self.dispatch_pending_window_updates(timing, Some(monitor));
                }
            }
            WindowsUserEvent::RemoveNativeWindow { window_id } => {
                // GPUI already acknowledged this close; never invoke its
                // close callback a second time from the native event loop.
                self.close_window(event_loop, window_id, false);
            }
            WindowsUserEvent::RenderOwnerFrame { window_id } => {
                // The frame data lives in a per-window latest-wins mailbox. Release
                // the registry lookup before invoking potentially reentrant callbacks.
                if let Some(window) = self.windows.get(&window_id).cloned() {
                    window.drain_gpu_reports();
                }
            }
            WindowsUserEvent::DockMenuAction(action_index) => {
                self.inner.handle_dock_action_event(action_index);
            }
            WindowsUserEvent::ActivateApp => self.activate_window(),
            WindowsUserEvent::BeginNativeDrag {
                window_id,
                resize_edge,
            } => {
                // The caller's input callback has returned. Keep App callbacks outside
                // the native modal loop; HWND resize events schedule bounded task slices.
                ACTIVE_CONTEXT.with(|storage| *storage.borrow_mut() = None);
                if let Some(window) = self.windows.get(&window_id).cloned() {
                    match resize_edge {
                        Some(edge) => window.start_native_resize_now(edge),
                        None => window.start_native_move_now(),
                    }
                }
            }
            WindowsUserEvent::SetCursorStyle(style) => {
                self.inner.state.borrow_mut().cursor_style = style;
                for window in self.windows.values() {
                    apply_cursor_style_to_window(window.window(), style);
                }
            }
            WindowsUserEvent::Quit => {
                self.inner
                    .native_owner_closing
                    .store(true, Ordering::Release);
                event_loop.exit();
            }
        }
        ACTIVE_CONTEXT.with(|storage| {
            *storage.borrow_mut() = None;
        });
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        ACTIVE_CONTEXT.with(|storage| {
            *storage.borrow_mut() = Some((event_loop as *const _, self as *mut _));
        });
        self.flush_pending_file_drops();
        self.run_foreground_tasks(event_loop);
        ACTIVE_CONTEXT.with(|storage| {
            *storage.borrow_mut() = None;
        });
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: ::winit::window::WindowId,
        event: ::winit::event::WindowEvent,
    ) {
        ACTIVE_CONTEXT.with(|storage| {
            *storage.borrow_mut() = Some((event_loop as *const _, self as *mut _));
        });
        let Some(window) = self.windows.get(&window_id) else {
            ACTIVE_CONTEXT.with(|storage| {
                *storage.borrow_mut() = None;
            });
            return;
        };
        let window = window.clone();

        match event {
            ::winit::event::WindowEvent::Resized(_reported_size) => {
                // A queued Resized event can arrive after a newer Win32 WM_SIZE.
                // Re-read HWND instead of replacing the latest scene generation
                // with a stale event payload during rapid opposite-edge drags.
                window.sync_current_native_size();
                // `sync_size` queues the newest extent and requests a platform frame.
                // Maximize/restore may emit this event reentrantly from a GPUI window-control
                // callback, so invoking the resize/frame callbacks here would borrow Window twice.
            }
            ::winit::event::WindowEvent::Moved(_) => {
                window.resend_ime_position();
                // Moving this HWND can change its monitor, not the system's
                // monitor topology. The per-window callback reads the HWND's
                // live monitor ID. Keep polling only as a listener fallback.
                if self.display_listener.is_none() || self.inner.state.borrow().displays.is_empty() {
                    self.refresh_display_cache(event_loop);
                }
                if window.has_pending_native_frame() {
                    window.request_native_frame_tick();
                }
                let callback = window.0.state.borrow_mut().callbacks.moved.take();
                if let Some(mut callback) = callback {
                    callback();
                    window.0.state.borrow_mut().callbacks.moved = Some(callback);
                }
            }
            ::winit::event::WindowEvent::Focused(active) => {
                if !active {
                    window.clear_ime_position();
                    window.0.pressed_button.set(None);
                }
                if active {
                    self.focused_window_id = Some(window_id);
                    window.rearm_presentation_on_focus();
                    window.request_frame(PlatformFrameRequest::ui_commit());
                } else if self.focused_window_id == Some(window_id) {
                    self.focused_window_id = None;
                }
                self.sync_active_window_handle();
                window.invoke_active_status_change(active);
            }
            ::winit::event::WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                // Preserve winit's DPI notification but take the *current* HWND
                // client bounds, not a possibly stale cached inner_size.
                let physical_size = window.window().inner_size();
                window.sync_size(physical_size, scale_factor as f32);
                self.refresh_display_cache(event_loop);
            }
            ::winit::event::WindowEvent::ThemeChanged(_) => {
                let callback = window
                    .0
                    .state
                    .borrow_mut()
                    .callbacks
                    .appearance_changed
                    .take();
                if let Some(mut callback) = callback {
                    callback();
                    window.0.state.borrow_mut().callbacks.appearance_changed = Some(callback);
                }
            }
            ::winit::event::WindowEvent::CloseRequested => {
                let should_close = window.take_close_decision().unwrap_or(true);
                if should_close {
                    self.close_window(event_loop, window_id, true);
                }
            }
            ::winit::event::WindowEvent::RedrawRequested => {
                // WM_PAINT is also the foreground-task/frame pump while Win32 is inside its modal
                // size/move loop. Run queued work before consuming the newest resize generation.
                self.run_foreground_tasks(event_loop);
                window.dispatch_pending_update();
            }
            ::winit::event::WindowEvent::CursorEntered { .. } => {
                self.hovered_window_id = Some(window_id);
                let mut state = window.0.state.borrow_mut();
                if !state.hovered.get() {
                    state.hovered.set(true);
                    let callback = state.callbacks.hovered_status_change.take();
                    // Winit 0.30 filters CursorMoved at its last client pixel,
                    // even across CursorLeft. Re-entry at that exact position
                    // must still reach the core as a verified positional event.
                    // For a different pixel, leave dispatch to CursorMoved.
                    let same_position = window.native_hwnd().and_then(|hwnd| {
                        current_cursor_position(hwnd, window.committed_scale_factor())
                    }).filter(|position| *position == state.mouse_position.get());
                    let same_position_input = same_position
                        .zip(state.callbacks.input.take_if(|_| same_position.is_some()));
                    drop(state);
                    if let Some(mut callback) = callback {
                        callback(true);
                        window.0.state.borrow_mut().callbacks.hovered_status_change =
                            Some(callback);
                    }
                    if let Some((position, mut callback)) = same_position_input {
                        let _ = callback(PlatformInput::MouseMove(MouseMoveEvent {
                            position,
                            pressed_button: window.0.pressed_button.get(),
                            modifiers: self.current_modifiers,
                        }));
                        window.0.state.borrow_mut().callbacks.input = Some(callback);
                    }
                }
            }
            ::winit::event::WindowEvent::CursorMoved { position, .. } => {
                self.hovered_window_id = Some(window_id);
                // Hit-testing runs against the committed frame's hitboxes, so the
                // live cursor must be converted in that same geometry generation.
                let scale_factor = window.committed_scale_factor();
                let position = point(
                    px(position.x as f32 / scale_factor),
                    px(position.y as f32 / scale_factor),
                );
                let mut state = window.0.state.borrow_mut();
                state.mouse_position.set(position);
                let hovered_callback = if !state.hovered.get() {
                    state.hovered.set(true);
                    state.callbacks.hovered_status_change.take()
                } else {
                    None
                };
                let input_callback = state.callbacks.input.take();
                drop(state);
                if let Some(mut callback) = hovered_callback {
                    callback(true);
                    window.0.state.borrow_mut().callbacks.hovered_status_change = Some(callback);
                }
                if let Some(mut callback) = input_callback {
                    let _ = callback(PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        pressed_button: window.0.pressed_button.get(),
                        modifiers: self.current_modifiers,
                    }));
                    window.0.state.borrow_mut().callbacks.input = Some(callback);
                }
            }
            ::winit::event::WindowEvent::CursorLeft { .. } => {
                if self.hovered_window_id == Some(window_id) {
                    self.hovered_window_id = None;
                }
                let mut state = window.0.state.borrow_mut();
                state.hovered.set(false);
                let position = state.mouse_position.get();
                let pressed_button = window.0.pressed_button.get();
                let modifiers = self.current_modifiers;
                let hovered_callback = state.callbacks.hovered_status_change.take();
                let input_callback = state.callbacks.input.take();
                drop(state);
                if let Some(mut callback) = hovered_callback {
                    callback(false);
                    window.0.state.borrow_mut().callbacks.hovered_status_change = Some(callback);
                }
                if let Some(mut callback) = input_callback {
                    let _ = callback(PlatformInput::MouseExited(MouseExitEvent {
                        position,
                        pressed_button,
                        modifiers,
                    }));
                    window.0.state.borrow_mut().callbacks.input = Some(callback);
                }
            }
            ::winit::event::WindowEvent::HoveredFile(path) => {
                let position = window.0.state.borrow().mouse_position.get();
                let entry = self.pending_file_drops.entry(window_id).or_default();
                entry.push_hovered(path);
                let paths = entry.external_paths();
                let mut state = window.0.state.borrow_mut();
                let input_callback = state.callbacks.input.take();
                drop(state);
                if let Some(mut callback) = input_callback {
                    let _ = callback(PlatformInput::FileDrop(FileDropEvent::Entered {
                        position,
                        paths,
                    }));
                    window.0.state.borrow_mut().callbacks.input = Some(callback);
                }
            }
            ::winit::event::WindowEvent::DroppedFile(path) => {
                let position = window.0.state.borrow().mouse_position.get();
                let entry = self.pending_file_drops.entry(window_id).or_default();
                entry.mark_dropped(path, position);

                // Keep the active drag payload current for hover previews, but defer MouseUp
                // until AboutToWait so every DroppedFile from this native event burst joins the
                // same logical drop.
                let paths = entry.external_paths();
                let mut state = window.0.state.borrow_mut();
                let input_callback = state.callbacks.input.take();
                drop(state);
                if let Some(mut callback) = input_callback {
                    let _ = callback(PlatformInput::FileDrop(FileDropEvent::Entered {
                        position,
                        paths,
                    }));
                    window.0.state.borrow_mut().callbacks.input = Some(callback);
                }
            }
            ::winit::event::WindowEvent::HoveredFileCancelled => {
                self.pending_file_drops.remove(&window_id);
                let mut state = window.0.state.borrow_mut();
                let position = state.mouse_position.get();
                let input_callback = state.callbacks.input.take();
                drop(state);
                if let Some(mut callback) = input_callback {
                    let _ = callback(PlatformInput::FileDrop(FileDropEvent::Exited));
                    let _ = callback(PlatformInput::FileDrop(FileDropEvent::Pending { position }));
                    window.0.state.borrow_mut().callbacks.input = Some(callback);
                }
            }
            ::winit::event::WindowEvent::MouseInput { state, button, .. } => {
                let native_kind = NativeMouseKind::Button(button, state);
                if let Some(button) = mouse_button_from_winit(button) {
                    let mut window_state = window.0.state.borrow_mut();
                    let modifiers = self.current_modifiers;
                    let scale_factor = window.committed_scale_factor();
                    let position = window
                        .0
                        .native_mouse_position
                        .take(native_kind, scale_factor)
                        .or_else(|| {
                            window.native_hwnd().and_then(|hwnd| current_cursor_position(hwnd, scale_factor))
                        })
                        .unwrap_or_else(|| window_state.mouse_position.get());
                    window_state.mouse_position.set(position);
                    let input_callback = window_state.callbacks.input.take();
                    match state {
                        ::winit::event::ElementState::Pressed => {
                            window.0.pressed_button.set(Some(button));
                            let click_count = window_state.click_state.borrow_mut().update(
                                button,
                                point(
                                    DevicePixels((f32::from(position.x) * scale_factor) as i32),
                                    DevicePixels((f32::from(position.y) * scale_factor) as i32),
                                ),
                            );
                            drop(window_state);
                            if let Some(mut callback) = input_callback {
                                let _ = callback(PlatformInput::MouseDown(MouseDownEvent {
                                    button,
                                    position,
                                    modifiers,
                                    click_count,
                                    first_mouse: false,
                                }));
                                window.0.state.borrow_mut().callbacks.input = Some(callback);
                            }
                        }
                        ::winit::event::ElementState::Released => {
                            window.0.pressed_button.set(None);
                            let click_count = window_state.click_state.borrow().current_count;
                            drop(window_state);
                            if let Some(mut callback) = input_callback {
                                let _ = callback(PlatformInput::MouseUp(MouseUpEvent {
                                    button,
                                    position,
                                    modifiers,
                                    click_count,
                                }));
                                window.0.state.borrow_mut().callbacks.input = Some(callback);
                            }
                        }
                    }
                }
            }
            ::winit::event::WindowEvent::MouseWheel { delta, phase, .. } => {
                let mut state = window.0.state.borrow_mut();
                let scale_factor = window.committed_scale_factor();
                let native_position = match delta {
                    ::winit::event::MouseScrollDelta::LineDelta(x, y) => window
                        .0
                        .native_mouse_position
                        .take(NativeMouseKind::Wheel(x, y), scale_factor),
                    ::winit::event::MouseScrollDelta::PixelDelta(_) => None,
                };
                let position = native_position
                    .or_else(|| {
                        window.native_hwnd().and_then(|hwnd| current_cursor_position(hwnd, scale_factor))
                    })
                    .unwrap_or_else(|| state.mouse_position.get());
                state.mouse_position.set(position);
                let delta = match delta {
                    ::winit::event::MouseScrollDelta::LineDelta(x, y) => {
                        ScrollDelta::Lines(point(x, y))
                    }
                    ::winit::event::MouseScrollDelta::PixelDelta(pixel) => {
                        ScrollDelta::Pixels(point(
                            px(pixel.x as f32 / scale_factor),
                            px(pixel.y as f32 / scale_factor),
                        ))
                    }
                };
                let touch_phase = match phase {
                    ::winit::event::TouchPhase::Started => TouchPhase::Started,
                    ::winit::event::TouchPhase::Moved => TouchPhase::Moved,
                    ::winit::event::TouchPhase::Ended => TouchPhase::Ended,
                    ::winit::event::TouchPhase::Cancelled => TouchPhase::Cancelled,
                };
                let input_callback = state.callbacks.input.take();
                drop(state);
                if let Some(mut callback) = input_callback {
                    let _ = callback(PlatformInput::ScrollWheel(ScrollWheelEvent {
                        position,
                        delta,
                        modifiers: self.current_modifiers,
                        touch_phase,
                    }));
                    window.0.state.borrow_mut().callbacks.input = Some(callback);
                }
            }
            ::winit::event::WindowEvent::Touch(touch) => {
                let scale_factor = window.committed_scale_factor();
                let position = point(
                    px(touch.location.x as f32 / scale_factor),
                    px(touch.location.y as f32 / scale_factor),
                );
                let phase = match touch.phase {
                    ::winit::event::TouchPhase::Started => TouchPhase::Started,
                    ::winit::event::TouchPhase::Moved => TouchPhase::Moved,
                    ::winit::event::TouchPhase::Ended => TouchPhase::Ended,
                    ::winit::event::TouchPhase::Cancelled => TouchPhase::Cancelled,
                };
                let force = touch.force.map(|force| force.normalized() as f32);
                let mut state = window.0.state.borrow_mut();
                let input_callback = state.callbacks.input.take();
                drop(state);
                if let Some(mut callback) = input_callback {
                    let _ = callback(PlatformInput::Touch(TouchEvent {
                        id: TouchId(touch.id),
                        phase,
                        position,
                        predicted_position: None,
                        force,
                    }));
                    window.0.state.borrow_mut().callbacks.input = Some(callback);
                }
            }
            ::winit::event::WindowEvent::ModifiersChanged(new_modifiers) => {
                let modifiers = modifiers_from_winit(new_modifiers.state());
                self.current_modifiers = modifiers;
                let mut state = window.0.state.borrow_mut();
                state.modifiers.set(modifiers);
                let capslock = state.capslock.get();
                let input_callback = state.callbacks.input.take();
                drop(state);
                if let Some(mut callback) = input_callback {
                    let _ = callback(PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                        modifiers,
                        capslock,
                    }));
                    window.0.state.borrow_mut().callbacks.input = Some(callback);
                }
            }
            ::winit::event::WindowEvent::KeyboardInput {
                event:
                    ::winit::event::KeyEvent {
                        logical_key,
                        physical_key,
                        state,
                        text,
                        repeat,
                        ..
                    },
                is_synthetic,
                ..
            } => {
                // Winit reconstructs pressed keys when a window gains focus.
                // Those are state reconciliation, not new user actions: an
                // Escape used to close a native dialog must not also dismiss
                // its owner's page/modal. Keep synthetic releases so key-up
                // consumers can clear state after focus loss; modifiers are
                // independently synchronized by ModifiersChanged.
                if should_dispatch_winit_key(state, is_synthetic)
                    && let Some(keystroke) =
                    keystroke_from_winit(&logical_key, &physical_key, self.current_modifiers, &text)
                {
                    let mut state_ref = window.0.state.borrow_mut();
                    let input_callback = state_ref.callbacks.input.take();
                    drop(state_ref);
                    if let Some(mut callback) = input_callback {
                        let input = match state {
                            ::winit::event::ElementState::Pressed => {
                                PlatformInput::KeyDown(KeyDownEvent {
                                    keystroke,
                                    is_held: repeat,
                                })
                            }
                            ::winit::event::ElementState::Released => {
                                PlatformInput::KeyUp(KeyUpEvent { keystroke })
                            }
                        };
                        let _ = callback(input);
                        window.0.state.borrow_mut().callbacks.input = Some(callback);
                    }
                }
            }
            // Text coming from TSF/IME and Unicode virtual keyboards is not a
            // hardware keystroke. Forward it as text so it cannot activate a
            // shortcut, and preserve the marked-text lifecycle for CJK input.
            ::winit::event::WindowEvent::Ime(ime) => {
                let input = match ime {
                    ::winit::event::Ime::Commit(text) => Some(PlatformInput::TextInput(text)),
                    ::winit::event::Ime::Preedit(text, _) => Some(PlatformInput::TextPreedit(text)),
                    // Cancelling an IME session must also discard provisional
                    // text; otherwise it can linger in an RDP-disconnected field.
                    ::winit::event::Ime::Disabled => Some(PlatformInput::TextPreedit(String::new())),
                    ::winit::event::Ime::Enabled => {
                        // A new native composition session may reset the
                        // candidate rectangle even when the logical caret
                        // hasn't moved.
                        window.resend_ime_position();
                        None
                    }
                };
                if let Some(input) = input {
                    let callback = window.0.state.borrow_mut().callbacks.input.take();
                    if let Some(mut callback) = callback {
                        let _ = callback(input);
                        window.0.state.borrow_mut().callbacks.input = Some(callback);
                    }
                }
            }
            _ => {}
        }
        ACTIVE_CONTEXT.with(|storage| {
            *storage.borrow_mut() = None;
        });
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.inner
            .native_owner_closing
            .store(true, Ordering::Release);
        super::hide_native_windows();
        self.vsync_scheduler.shutdown();
        if !self.inner.handle_end_session() {
            log::warn!(
                "GPUI shutdown callback remained borrowed while the Windows event loop exited"
            );
        }
        *self.event_loop_proxy.lock().unwrap() = None;
        ACTIVE_CONTEXT.with(|storage| {
            *storage.borrow_mut() = None;
        });
    }
}

/// Focus reconciliation must never produce a fresh key-down action.
fn should_dispatch_winit_key(state: ::winit::event::ElementState, is_synthetic: bool) -> bool {
    !is_synthetic || state == ::winit::event::ElementState::Released
}

#[cfg(test)]
mod keyboard_focus_tests {
    use super::should_dispatch_winit_key;
    use ::winit::event::ElementState;

    #[test]
    fn synthetic_focus_press_is_not_a_user_action() {
        assert!(!should_dispatch_winit_key(ElementState::Pressed, true));
        assert!(should_dispatch_winit_key(ElementState::Released, true));
        assert!(should_dispatch_winit_key(ElementState::Pressed, false));
        assert!(should_dispatch_winit_key(ElementState::Released, false));
    }
}

impl Drop for WindowsPlatform {
    fn drop(&mut self) {
        if self.ole_initialized {
            unsafe {
                OleUninitialize();
            }
        }
    }
}

impl Drop for WindowsPlatformState {
    fn drop(&mut self) {}
}

#[derive(Clone)]
pub(crate) struct WindowCreationInfo {
    pub(crate) display_ids: Rc<RefCell<super::WindowsDisplayIds>>,
    pub(crate) executor: ForegroundExecutor,
    pub(crate) power_event: Rc<dyn Fn(WPARAM)>,
    pub(crate) end_session_event: Rc<dyn Fn() -> bool>,
    pub(crate) disable_direct_composition: bool,
    pub(crate) renderer_backend: RendererBackend,
    pub(crate) renderer_options: RendererOptions,
    pub(crate) vsync_scheduler: Arc<crate::vsync::VSyncScheduler>,
}

fn open_target(target: impl AsRef<OsStr>) -> Result<()> {
    let target = target.as_ref();
    let ret = unsafe {
        ShellExecuteW(
            None,
            windows::core::w!("open"),
            &HSTRING::from(target),
            None,
            None,
            SW_SHOWDEFAULT,
        )
    };
    if ret.0 as isize <= 32 {
        Err(anyhow::anyhow!(
            "Unable to open target: {}",
            std::io::Error::last_os_error()
        ))
    } else {
        Ok(())
    }
}

fn open_target_in_explorer(target: &Path) -> Result<()> {
    let dir = target.parent().context("No parent folder found")?;
    let desktop = unsafe { SHGetDesktopFolder()? };

    let mut dir_item = std::ptr::null_mut();
    unsafe {
        desktop.ParseDisplayName(
            HWND::default(),
            None,
            &HSTRING::from(dir),
            None,
            &mut dir_item,
            std::ptr::null_mut(),
        )?;
    }

    let mut file_item = std::ptr::null_mut();
    unsafe {
        desktop.ParseDisplayName(
            HWND::default(),
            None,
            &HSTRING::from(target),
            None,
            &mut file_item,
            std::ptr::null_mut(),
        )?;
    }

    let highlight = [file_item as *const _];
    unsafe { SHOpenFolderAndSelectItems(dir_item as _, Some(&highlight), 0) }.or_else(|err| {
        if err.code().0 == ERROR_FILE_NOT_FOUND.0 as i32 {
            // On some systems, the above call mysteriously fails with "file not
            // found" even though the file is there.  In these cases, ShellExecute()
            // seems to work as a fallback (although it won't select the file).
            open_target(dir).context("Opening target parent folder")
        } else {
            Err(anyhow::anyhow!("Can not open target path: {}", err))
        }
    })
}

fn file_open_dialog(
    options: PathPromptOptions,
    window: Option<HWND>,
) -> Result<Option<Vec<PathBuf>>> {
    let folder_dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)? };

    let mut dialog_options = FOS_FILEMUSTEXIST;
    if options.multiple {
        dialog_options |= FOS_ALLOWMULTISELECT;
    }
    if options.directories {
        dialog_options |= FOS_PICKFOLDERS;
    }

    unsafe {
        folder_dialog.SetOptions(dialog_options)?;

        if let Some(prompt) = options.prompt {
            let prompt: &str = &prompt;
            folder_dialog.SetOkButtonLabel(&HSTRING::from(prompt))?;
        }

        if let Err(error) = folder_dialog.Show(window) {
            if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(None);
            }
            return Err(error.into());
        }
    }

    let results = unsafe { folder_dialog.GetResults()? };
    let file_count = unsafe { results.GetCount()? };
    if file_count == 0 {
        return Ok(None);
    }

    let mut paths = Vec::with_capacity(file_count as usize);
    for i in 0..file_count {
        let item = unsafe { results.GetItemAt(i)? };
        let path = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH)?.to_string()? };
        paths.push(PathBuf::from(path));
    }

    Ok(Some(paths))
}

fn file_save_dialog(
    directory: PathBuf,
    suggested_name: Option<String>,
    window: Option<HWND>,
) -> Result<Option<PathBuf>> {
    let dialog: IFileSaveDialog = unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL)? };
    if !directory.to_string_lossy().is_empty()
        && let Some(full_path) = directory
            .canonicalize()
            .context("failed to canonicalize directory")
            .log_err()
    {
        let full_path = SanitizedPath::new(&full_path);
        let full_path_string = full_path.to_string();
        let path_item: IShellItem =
            unsafe { SHCreateItemFromParsingName(&HSTRING::from(full_path_string), None)? };
        unsafe {
            dialog
                .SetFolder(&path_item)
                .context("failed to set dialog folder")
                .log_err()
        };
    }

    if let Some(suggested_name) = suggested_name {
        unsafe {
            dialog
                .SetFileName(&HSTRING::from(suggested_name))
                .context("failed to set file name")
                .log_err()
        };
    }

    unsafe {
        dialog.SetFileTypes(&[Common::COMDLG_FILTERSPEC {
            pszName: windows::core::w!("All files"),
            pszSpec: windows::core::w!("*.*"),
        }])?;
        if let Err(error) = dialog.Show(window) {
            if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(None);
            }
            return Err(error.into());
        }
    }
    let shell_item = unsafe { dialog.GetResult()? };
    let file_path_string = unsafe {
        let pwstr = shell_item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let string = pwstr.to_string()?;
        CoTaskMemFree(Some(pwstr.0 as _));
        string
    };
    Ok(Some(PathBuf::from(file_path_string)))
}

/// Copies the optional username and secret out of a credential returned by CredReadW.
///
/// Credential Manager legally returns null pointers for an absent username and for an empty
/// credential blob. Treat both as empty values and finish copying before CredFree releases the
/// native allocation.
///
/// # Safety
///
/// A non-null UserName must point to a NUL-terminated wide string and a non-null CredentialBlob
/// must be readable for CredentialBlobSize bytes, as guaranteed for values returned by CredReadW.
unsafe fn username_and_password(credential: &CREDENTIALW) -> Result<(String, Vec<u8>)> {
    let username = if credential.UserName.is_null() {
        String::new()
    } else {
        // SAFETY: guaranteed by the caller.
        unsafe { credential.UserName.to_string()? }
    };
    let password = if credential.CredentialBlob.is_null() {
        Vec::new()
    } else {
        // SAFETY: guaranteed by the caller.
        unsafe {
            std::slice::from_raw_parts(
                credential.CredentialBlob,
                credential.CredentialBlobSize as usize,
            )
        }
        .to_vec()
    };
    Ok((username, password))
}

#[inline]
fn query_auto_hide_scrollbars() -> Result<bool> {
    let ui_settings = UISettings::new()?;
    Ok(ui_settings.AutoHideScrollBars()?)
}

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        rc::Rc,
        sync::{Arc, atomic::Ordering},
    };

    use super::username_and_password;
    use crate::{read_from_clipboard, write_to_clipboard};
    use gpui::{ClipboardItem, RendererBackend};
    use windows::Win32::Security::Credentials::CREDENTIALW;

    #[test]
    fn credential_copy_accepts_absent_username_and_secret() {
        let credential = CREDENTIALW::default();

        // SAFETY: both optional pointers are null, which the helper explicitly supports.
        let (username, password) = unsafe { username_and_password(&credential) }
            .expect("empty credential fields should be accepted");

        assert!(username.is_empty());
        assert!(password.is_empty());
    }

    #[test]
    fn test_clipboard() {
        let item = ClipboardItem::new_string("你好，我是张小白".to_string());
        write_to_clipboard(item.clone()).expect("writes CJK clipboard text");
        assert_eq!(read_from_clipboard(), Some(item));

        let item = ClipboardItem::new_string("12345".to_string());
        write_to_clipboard(item.clone()).expect("writes ASCII clipboard text");
        assert_eq!(read_from_clipboard(), Some(item));

        let item = ClipboardItem::new_string_with_json_metadata("abcdef".to_string(), vec![3, 4]);
        write_to_clipboard(item.clone()).expect("writes clipboard metadata");
        assert_eq!(read_from_clipboard(), Some(item));
    }

    #[test]
    fn windows_renderer_backends_remain_nova_only() {
        assert_eq!(
            "nova-vulkan".parse::<RendererBackend>().unwrap(),
            RendererBackend::NovaVulkan
        );
        assert_eq!(
            "nova-dx12".parse::<RendererBackend>().unwrap(),
            RendererBackend::NovaDx12
        );
    }

    #[test]
    fn windows_auto_renderer_skips_unavailable_backend() {
        let resolved = super::resolve_auto_renderer_backend(
            &[
                RendererBackend::NovaDx12,
                RendererBackend::NovaDx11,
                RendererBackend::NovaVulkan,
            ],
            |backend| match backend {
                RendererBackend::NovaDx12 => Err(anyhow::anyhow!("DX12 driver unavailable")),
                RendererBackend::NovaDx11 => Ok(()),
                RendererBackend::NovaVulkan => Err(anyhow::anyhow!("Vulkan driver unavailable")),
                RendererBackend::Auto
                | RendererBackend::NovaOpenGl
                | RendererBackend::NovaMetal
                | RendererBackend::HeadlessTest => Err(anyhow::anyhow!("unexpected backend")),
            },
        )
        .unwrap();

        assert_eq!(resolved, RendererBackend::NovaDx11);
    }

    #[test]
    fn windows_auto_renderer_reports_all_unavailable_backends() {
        let error = super::resolve_auto_renderer_backend(
            &[
                RendererBackend::NovaDx12,
                RendererBackend::NovaDx11,
                RendererBackend::NovaVulkan,
            ],
            |backend| Err(anyhow::anyhow!("{backend} unavailable")),
        )
        .unwrap_err()
        .to_string();

        assert!(error.contains("nova-dx12"));
        assert!(error.contains("nova-dx11"));
        assert!(error.contains("nova-vulkan"));
    }

    #[test]
    fn windows_auto_renderer_reports_empty_backend_list() {
        let error = super::resolve_auto_renderer_backend(&[], |_| Ok(()))
            .unwrap_err()
            .to_string();

        assert!(error.contains("no compiled GPU backends"));
    }

    #[test]
    fn windows_headless_platform_skips_gpu_initialization() {
        let platform = super::WindowsPlatform::new_headless();

        assert_eq!(platform.renderer_backend, RendererBackend::HeadlessTest);
        assert!(!platform.ole_initialized);
        assert!(platform.disable_direct_composition);
    }

    #[test]
    fn windows_foreground_task_drain_clears_coalesced_wakeup() {
        let (inner, _background_executor, foreground_executor, _event_loop_proxy) =
            super::WindowsPlatform::new_common_parts(Arc::new(
                crate::vsync::VSyncScheduler::new(|| gpui::default_frame_clock().interval()),
            ));
        let task_ran = Rc::new(Cell::new(false));

        foreground_executor
            .spawn({
                let task_ran = task_ran.clone();
                async move {
                    task_ran.set(true);
                }
            })
            .detach();
        inner
            .main_thread_wakeup_pending
            .store(true, Ordering::Release);

        assert!(!inner.run_foreground_tasks());
        assert!(task_ran.get());
        assert!(!inner.main_thread_wakeup_pending.load(Ordering::Acquire));
    }

    #[test]
    fn windows_quit_marks_native_owner_closed_before_queued_ui_callbacks() {
        use gpui::platform::traits::Platform as _;

        let platform = super::WindowsPlatform::new_headless();
        let observed_closing = Rc::new(Cell::new(false));
        let inner = platform.inner.clone();
        platform
            .foreground_executor
            .spawn({
                let observed_closing = observed_closing.clone();
                let inner = inner.clone();
                async move {
                    observed_closing.set(inner.native_owner_closing.load(Ordering::Acquire));
                }
            })
            .detach();

        assert!(!inner.native_owner_closing.load(Ordering::Acquire));
        platform.quit();
        assert!(!inner.run_foreground_tasks());
        assert!(observed_closing.get());
    }
}

#[cfg(test)]
mod file_drop_batch_tests {
    use super::PendingFileDrop;
    use gpui::{point, px};
    use std::path::PathBuf;

    #[test]
    fn pending_file_drop_keeps_complete_unique_batch() {
        let mut pending = PendingFileDrop::default();
        pending.push_hovered(PathBuf::from("a.mcpack"));
        pending.push_hovered(PathBuf::from("b.mcpack"));
        pending.push_hovered(PathBuf::from("a.mcpack"));
        pending.mark_dropped(PathBuf::from("c.mcpack"), point(px(10.0), px(20.0)));

        assert!(pending.is_ready_to_submit());
        assert_eq!(
            pending.paths.as_slice(),
            &[
                PathBuf::from("a.mcpack"),
                PathBuf::from("b.mcpack"),
                PathBuf::from("c.mcpack"),
            ]
        );
    }
}
