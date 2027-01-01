#![deny(unsafe_op_in_unsafe_fn)]
#![expect(
    unsafe_code,
    reason = "the native window boundary calls Win32 APIs with HWND-owned state"
)]

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::{HashMap, HashSet},
    ffi::c_void,
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use ::util::ResultExt;
use anyhow::{Context as _, Result};
use futures::channel::oneshot::{self, Receiver};
use parking_lot::Mutex as ParkingMutex;
use slotmap::Key;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{
                DWM_SYSTEMBACKDROP_TYPE, DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TABBEDWINDOW,
                DWMSBT_TRANSIENTWINDOW, DWMWA_CLOAKED, DWMWA_SYSTEMBACKDROP_TYPE,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                DWMWCP_DONOTROUND, DWMWCP_ROUND, DWMWCP_ROUNDSMALL, DwmExtendFrameIntoClientArea,
                DwmGetWindowAttribute, DwmSetWindowAttribute,
            },
            Gdi::{
                CreateRoundRectRgn, DeleteObject, HDC, HGDIOBJ, RDW_ERASE, RDW_INVALIDATE, ScreenToClient,
                RDW_NOERASE, RDW_UPDATENOW, RedrawWindow, SetWindowRgn,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            Controls::*,
            HiDpi::GetDpiForWindow,
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED, GetClientRect, HICON, ICON_BIG,
                ICON_SMALL, IDCANCEL, IDOK, IMAGE_ICON, IsIconic, OBJID_WINDOW,
                WINEVENT_OUTOFCONTEXT,
                IsWindowVisible, IsZoomed, KillTimer, LR_DEFAULTSIZE, LR_SHARED, LoadImageW,
                PostQuitMessage, SW_RESTORE, SendMessageW, SetForegroundWindow, SetTimer,
                ShowWindow, USER_TIMER_MINIMUM, WM_CAPTURECHANGED, WM_ENDSESSION, WM_ENTERSIZEMOVE,
                WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_NCDESTROY, WM_POWERBROADCAST,
                WM_QUERYENDSESSION, WM_SETICON, WM_SIZE, WM_TIMER, WM_WINDOWPOSCHANGED,
                WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP,
                WM_MBUTTONDOWN, WM_MBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
                WM_MOUSEWHEEL, WM_MOUSEHWHEEL,
            },
        },
    },
    core::*,
};

use super::implementation::WindowsUserEvent;
use gpui::diagnostics::performance_metrics::{
    record_frame_request, record_gpu_adapter_diagnostics, record_present_attempt,
    record_renderer_backend, record_active_presentation_retry,
    record_backend_ready_wake, record_native_vsync_wake,
    record_redraw_request,
};
use crate::winit_support::{
    maximize_window, minimize_window, request_window_inner_size,
    restore_window as restore_winit_window, start_window_move as start_winit_window_move,
    start_window_resize as start_winit_window_resize, toggle_window_fullscreen,
    toggle_window_maximized,
};
use gpui::platform::{NovaRenderer, NovaRendererAtlas, render_owner::RenderOwner};
use gpui::*;
use crate::*;
use ::winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use ::winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use ::winit::platform::windows::{CornerPreference, WindowAttributesExtWindows, WindowExtWindows};
use ::winit::raw_window_handle;
use ::winit::raw_window_handle::HasWindowHandle as _;
use ::winit::window::Window as WinitWindow;

mod startup;
use startup::StartupBackground;

pub(crate) struct WindowsWindow(pub Rc<WindowsWindowInner>);

impl WindowsWindow {
    /// Winit routes this to both ImmSetCompositionWindow and
    /// ImmSetCandidateWindow. IMM expects native *client* pixel coordinates,
    /// never the desktop position or an already transformed caret quad.
    pub(crate) fn resend_ime_position(&self) {
        if let Some(area) = self.0.ime_cursor_area.get() {
            self.window().set_ime_cursor_area(area.origin, area.extent);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ImeCursorArea {
    origin: PhysicalPosition<i32>,
    extent: PhysicalSize<u32>,
}

impl ImeCursorArea {
    fn from_bounds(bounds: Bounds<Pixels>, scale: f32, client: Size<Pixels>) -> Option<Self> {
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let to_px = |value: Pixels| f32::from(value) * scale;
        let (width, height) = (to_px(client.width).round(), to_px(client.height).round());
        let (left, top, right, bottom) = (
            to_px(bounds.left()), to_px(bounds.top()),
            to_px(bounds.right()), to_px(bounds.bottom()),
        );
        if width < 1. || height < 1.
            || ![width, height, left, top, right, bottom].iter().all(|v| v.is_finite())
        {
            return None;
        }
        // A collapsed selection legitimately reports a zero-sized width.
        // IMM's exclusion rectangle must still contain a pixel of the caret.
        let left = left.min(right).round().clamp(0., width - 1.);
        let top = top.min(bottom).round().clamp(0., height - 1.);
        let right = right.round().clamp(left + 1., width);
        let bottom = bottom.round().clamp(top + 1., height);
        Some(Self {
            origin: PhysicalPosition::new(left as i32, top as i32),
            extent: PhysicalSize::new((right - left) as u32, (bottom - top) as u32),
        })
    }
}

/// Latest deferred GPU scene; owned by the native window, never a secondary UI proxy.
pub(crate) struct QueuedScene {
    pub(crate) packet: PresentationPacket,
    pub(crate) framebuffer_only: bool,
}

/// A resize packet is valid only for its layout generation. A zero-sized
/// minimized client does not accept a replacement Present; synthetic packets
/// (no layout extent) retain their existing backend-test behavior.
/// Win32 reports the window DPI authoritatively; a queued winit
/// ScaleFactorChanged can still carry the previous monitor's value while a drag
/// moves the client rect. Dividing the new physical extent by that stale value
/// produces a wrong logical layout (elements sized for the old DPI).
fn resolved_scale_factor(native_dpi: u32, reported: f32) -> f32 {
    let native = f64::from(native_dpi) / 96.0;
    if native.is_finite() && native > 0.0 {
        native as f32
    } else if reported.is_finite() && reported > 0.0 {
        reported
    } else {
        1.0
    }
}

/// A native resize that could not be matched to a Scene generation must not
/// block presentation forever. When the committed Scene already covers the
/// current native client extent and no UI commit is queued, the pending request
/// is stale (typically an epoch overtaken by a deferred resize callback): retarget
/// the renderer to the committed generation so animation-only frames can resume.
/// A caller that needs a genuinely new layout keeps the pending request.
fn stale_pending_resize_recovery(
    pending: Option<(u64, (u32, u32))>,
    committed_epoch: u64,
    committed_extent: Option<(u32, u32)>,
    native_extent: Option<(u32, u32)>,
    ui_commit_pending: bool,
) -> Option<(u32, u32, u64)> {
    let (pending_epoch, pending_extent) = pending?;
    if ui_commit_pending {
        return None;
    }
    let committed = committed_extent?;
    if Some(committed) != native_extent {
        return None;
    }
    if pending_epoch == committed_epoch && pending_extent == committed {
        return None;
    }
    Some((committed.0, committed.1, committed_epoch))
}

fn native_extent_matches_layout(
    layout: Option<(u32, u32)>,
    client: ::winit::dpi::PhysicalSize<u32>,
) -> bool {
    client.width == 0
        || client.height == 0
        || layout.is_none_or(|(width, height)| width == client.width && height == client.height)
}

impl QueuedScene {
    fn prepare_for_native_frame(&mut self, now: Instant) {
        self.packet.set_frame_time(now);
    }
}

/// One bounded status mailbox per HWND: GPU completion events cannot accumulate in
/// winit's outer user-event queue while Win32 runs a modal move/resize loop.
/// Animation completions are lossless; ordinary frame status is latest-wins.
#[derive(Default)]
struct GpuReportMailbox {
    latest: Option<gpui::platform::render_owner::RenderOwnerFrame>,
}

impl GpuReportMailbox {
    /// True if an empty mailbox became nonempty, requiring a new wake.
    fn push(&mut self, incoming: gpui::platform::render_owner::RenderOwnerFrame) -> bool {
        if let Some(previous) = &mut self.latest {
            previous.submitted |= incoming.submitted;
            previous.pending = incoming.pending;
            previous.waiting_for_frame_ready = incoming.waiting_for_frame_ready;
            previous.failed |= incoming.failed;
            if incoming.waiting_for_frame_ready || incoming.submitted || incoming.failed {
                previous.ready_enqueued_at = None;
            } else if incoming.ready_enqueued_at.is_some() {
                previous.ready_enqueued_at = incoming.ready_enqueued_at;
            }
            previous
                .completed_animations
                .extend(incoming.completed_animations);
            false
        } else {
            self.latest = Some(incoming);
            true
        }
    }

    fn take(&mut self) -> Option<gpui::platform::render_owner::RenderOwnerFrame> {
        self.latest.take()
    }
}

const SIZE_MOVE_LOOP_SUBCLASS_ID: usize = 0x4750_5549;
const SIZE_MOVE_LOOP_TIMER_ID: usize = 0x4750_5549;
// WM_PAINT / winit RedrawRequested must never become a second high-frequency
// animation clock alongside DWM VSync. Recover only if native frame delivery stalls.
const UNPACED_FRAME_WATCHDOG_INTERVAL: Duration = Duration::from_millis(33);
// A stalled GPU readiness wait must not gate UI frame requests forever.
const UI_FRAME_BACKPRESSURE_STALL_TIMEOUT: Duration = Duration::from_millis(250);

/// Prefer DWM's cadence even during live resizing. Running a full GPUI
/// commit on every WM_SIZE/WM_APP wake can starve the native drag loop when
/// layout takes longer than one high-refresh interval. If VSync stalls, the
/// bounded watchdog still makes forward progress without stretching old Scenes.
fn allow_unpaced_native_frame(
    scheduler_active: bool,
    now: Instant,
    last_vsync: Option<Instant>,
    last_fallback: Option<Instant>,
) -> bool {
    if !scheduler_active {
        return true;
    }
    let stalled = last_vsync
        .is_none_or(|last| now.saturating_duration_since(last) >= UNPACED_FRAME_WATCHDOG_INTERVAL);
    let fallback_available = last_fallback
        .is_none_or(|last| now.saturating_duration_since(last) >= UNPACED_FRAME_WATCHDOG_INTERVAL);
    stalled && fallback_available
}

/// A held resize gesture is not itself an uncommitted geometry change.
/// Once the latest native epoch has a matching committed Scene, compositor
/// animations may continue even if WM_EXITSIZEMOVE has not arrived.
fn native_resize_needs_matching_scene(
    pending_resize: bool,
    pending_native_size_retry: bool,
    native_epoch: u64,
    committed_epoch: u64,
) -> bool {
    pending_resize || pending_native_size_retry || native_epoch != committed_epoch
}

/// A native drag gesture is not sufficient reason to synchronously rebuild a
/// whole GPUI page in the Win32 modal frame handler. Reserve the inline UI
/// owner path for a genuinely uncommitted client geometry generation; unrelated
/// StateNotify/layout animation work uses the coalesced foreground sender.
fn inline_resize_commit_required(
    ui_commit_required: bool,
    live_resizing: bool,
    pending_renderer_resize: bool,
    pending_native_resize: bool,
    pending_native_size_retry: bool,
    native_epoch: u64,
    committed_epoch: u64,
) -> bool {
    ui_commit_required
        && (pending_renderer_resize
            || (live_resizing
                && native_resize_needs_matching_scene(
                    pending_native_resize,
                    pending_native_size_retry,
                    native_epoch,
                    committed_epoch,
                )))
}

/// Do not present a previous-size Scene while a newer geometry generation
/// is in flight. Unlike the modal gesture flag, this gate opens again as
/// soon as the matching Scene has been committed.
fn should_attempt_animation_present(
    has_active_animation: bool,
    native_resize_in_progress: bool,
    renderer_resize_pending: bool,
) -> bool {
    has_active_animation && !native_resize_in_progress && !renderer_resize_pending
}

thread_local! {
    // Each modal frame rotates the first window serviced. The HWND registry
    // uses a HashMap, whose iteration order is arbitrary and can otherwise
    // make one expensive Resize monopolize the front of every dispatch burst.
    static MODAL_WINDOW_DISPATCH_CURSOR: Cell<usize> = const { Cell::new(0) };
    static WINDOWS_WITH_SIZE_MOVE_TIMER: RefCell<HashSet<isize>> = RefCell::new(HashSet::new());
    static OBSERVING_DESKTOP_VISIBILITY: Cell<bool> = const { Cell::new(false) };
    static WINDOWS_BY_HWND: RefCell<HashMap<isize, Weak<WindowsWindowInner>>> =
        RefCell::new(HashMap::new());
}

/// The native mouse message carries its own position, unlike winit's button and wheel events.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum NativeMouseKind {
    Button(::winit::event::MouseButton, ::winit::event::ElementState),
    Wheel(f32, f32),
}

impl NativeMouseKind {
    fn from_message(message: u32, wparam: WPARAM) -> Option<Self> {
        use ::winit::event::{ElementState::{Pressed, Released}, MouseButton::*};
        let wheel = ((wparam.0 >> 16) as i16) as f32 / 120.0;
        Some(match message {
            WM_MOUSEWHEEL => Self::Wheel(0.0, wheel),
            WM_MOUSEHWHEEL => Self::Wheel(-wheel, 0.0),
            WM_LBUTTONDOWN => Self::Button(Left, Pressed),
            WM_LBUTTONUP => Self::Button(Left, Released),
            WM_RBUTTONDOWN => Self::Button(Right, Pressed),
            WM_RBUTTONUP => Self::Button(Right, Released),
            WM_MBUTTONDOWN => Self::Button(Middle, Pressed),
            WM_MBUTTONUP => Self::Button(Middle, Released),
            WM_XBUTTONDOWN | WM_XBUTTONUP => {
                let button = match (wparam.0 >> 16) as u16 {
                    1 => Back,
                    2 => Forward,
                    _ => return None,
                };
                Self::Button(button, if message == WM_XBUTTONDOWN { Pressed } else { Released })
            }
            _ => return None,
        })
    }
}

fn native_mouse_point(lparam: LPARAM) -> POINT {
    // Signed 16-bit coordinates support negative client/monitor positions.
    POINT { x: (lparam.0 as i16) as i32, y: ((lparam.0 >> 16) as i16) as i32 }
}

/// A synchronous hint, never a second input dispatcher. Winit retains ownership of
/// button capture, modifier updates and event order. A nested native mouse message
/// may be buffered by winit and delivered out of the outer message's scope, so
/// invalidate the hint rather than associate a later position with an older event.
#[derive(Default)]
pub(crate) struct NativeMousePosition {
    depth: Cell<u32>,
    hint: Cell<Option<(NativeMouseKind, POINT)>>,
}

struct NativeMouseScope<'a>(&'a NativeMousePosition);

impl NativeMousePosition {
    fn enter(&self, kind: NativeMouseKind, position: Option<POINT>) -> NativeMouseScope<'_> {
        let depth = self.depth.get();
        self.depth.set(depth + 1);
        self.hint.set(if depth == 0 { position.map(|point| (kind, point)) } else { None });
        NativeMouseScope(self)
    }

    pub(crate) fn take(&self, kind: NativeMouseKind, scale_factor: f32) -> Option<Point<Pixels>> {
        let (captured_kind, position) = self.hint.get()?;
        if captured_kind != kind {
            return None;
        }
        self.hint.set(None);
        Some(point(px(position.x as f32 / scale_factor), px(position.y as f32 / scale_factor)))
    }
}

impl Drop for NativeMouseScope<'_> {
    fn drop(&mut self) {
        self.0.hint.set(None);
        self.0.depth.set(self.0.depth.get() - 1);
    }
}

fn register_native_window(hwnd: HWND, window: &WindowsWindow) {
    WINDOWS_BY_HWND.with(|windows| {
        windows
            .borrow_mut()
            .insert(hwnd.0 as isize, Rc::downgrade(&window.0));
    });
}

fn unregister_native_window(hwnd: HWND) {
    WINDOWS_BY_HWND.with(|windows| {
        windows.borrow_mut().remove(&(hwnd.0 as isize));
    });
}

fn native_window(hwnd: HWND) -> Option<WindowsWindow> {
    WINDOWS_BY_HWND.with(|windows| {
        let mut windows = windows.borrow_mut();
        let window = windows
            .get(&(hwnd.0 as isize))
            .and_then(Weak::upgrade)
            .map(WindowsWindow);
        if window.is_none() {
            windows.remove(&(hwnd.0 as isize));
        }
        window
    })
}

/// Virtual desktops can cloak an already-visible HWND without WM_SIZE or focus.
pub(crate) struct DesktopVisibilityListener(HWINEVENTHOOK);

impl DesktopVisibilityListener {
    pub(crate) fn install() -> Option<Self> {
        // SAFETY: The callback lives for the process and runs on this event-loop
        // thread. Limit delivery to this process; no hook DLL is injected.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_CLOAKED,
                EVENT_OBJECT_UNCLOAKED,
                None,
                Some(report_desktop_visibility),
                std::process::id(),
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if hook.is_invalid() {
            log::warn!("could not subscribe to Windows desktop visibility events");
            None
        } else {
            OBSERVING_DESKTOP_VISIBILITY.set(true);
            Some(Self(hook))
        }
    }
}

impl Drop for DesktopVisibilityListener {
    fn drop(&mut self) {
        // SAFETY: The event loop owns the listener and drops it on the same thread.
        let _ = unsafe { UnhookWinEvent(self.0) };
        OBSERVING_DESKTOP_VISIBILITY.set(false);
    }
}

unsafe extern "system" fn report_desktop_visibility(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    if hwnd.is_invalid() || object != OBJID_WINDOW.0 || child != 0 {
        return;
    }
    // Only known GPUI windows are eligible. Leave the registry borrow and the
    // accessibility callback before querying DWM, touching the GPU, or running UI code.
    let window = WINDOWS_BY_HWND
        .try_with(|registry| {
            let windows = registry.try_borrow().ok()?;
            windows.get(&(hwnd.0 as isize)).and_then(Weak::upgrade)
        })
        .ok()
        .flatten();
    if let Some(window) = window {
        WindowsWindow(window).schedule_visibility_report(true);
    }
}

fn dwm_cloaked(hwnd: HWND) -> Option<bool> {
    // Without the listener, retain the existing Win32 path rather than cache
    // a cloaked state that we may never receive a notification to clear.
    if !OBSERVING_DESKTOP_VISIBILITY.get() {
        return None;
    }
    let mut flags = 0_u32;
    // SAFETY: DWMWA_CLOAKED writes one DWORD to this initialized out-buffer.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut flags).cast(),
            std::mem::size_of_val(&flags) as u32,
        )
    }
    .ok()
    .map(|()| flags != 0)
}

/// Retire visibility before application callbacks and GPU resource destruction.
pub(super) fn hide_native_windows() {
    let windows = WINDOWS_BY_HWND.with(|registry| {
        registry
            .borrow()
            .values()
            .filter_map(Weak::upgrade)
            .map(WindowsWindow)
            .collect::<Vec<_>>()
    });
    // ShowWindow can send messages reentrantly; release the registry borrow first.
    for window in windows {
        window.hide_window();
    }
}

/// A lightweight native modal watchdog. DWM VSync remains the normal frame cadence;
/// this timer only checks whether any window has pending work if the OS temporarily
/// withholds a posted WM_APP wake during interactive resizing.
fn modal_size_move_watchdog_period(dwm_active: bool) -> u32 {
    if dwm_active { 33 } else { USER_TIMER_MINIMUM }
}

fn start_size_move_timer(hwnd: HWND, dwm_active: bool) {
    // The DWM path uses a 33ms watchdog, not a redundant 240Hz redraw pump.
    // If DWM pacing is unavailable, retain the original minimum-period fallback.
    let period_ms = modal_size_move_watchdog_period(dwm_active);
    // SAFETY: This live HWND owns the fallback timer, removed on exit/destroy.
    let timer = unsafe { SetTimer(Some(hwnd), SIZE_MOVE_LOOP_TIMER_ID, period_ms, None) };
    if timer == 0 {
        log::warn!("failed to start GPUI native size/move redraw timer");
    } else {
        WINDOWS_WITH_SIZE_MOVE_TIMER.with(|windows| windows.borrow_mut().insert(hwnd.0 as isize));
    }
}

fn stop_size_move_timer(hwnd: HWND) {
    let owned = WINDOWS_WITH_SIZE_MOVE_TIMER
        .with(|windows| windows.borrow_mut().remove(&(hwnd.0 as isize)));
    if owned && let Err(error) = unsafe { KillTimer(Some(hwnd), SIZE_MOVE_LOOP_TIMER_ID) } {
        log::warn!("failed to stop GPUI native size/move redraw timer: {error}");
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SizeMoveLoopAction {
    Start,
    Tick,
    VSync,
    UiTasks,
    Finish,
    SyncExtent,
    SuppressErase,
    Destroy,
    Forward,
}

fn size_move_loop_action(message: u32, timer_id: usize) -> SizeMoveLoopAction {
    match message {
        WM_ENTERSIZEMOVE => SizeMoveLoopAction::Start,
        WM_TIMER if timer_id == SIZE_MOVE_LOOP_TIMER_ID => SizeMoveLoopAction::Tick,
        crate::vsync::WM_MODAL_VSYNC => SizeMoveLoopAction::VSync,
        crate::vsync::WM_MODAL_UI_TASKS => SizeMoveLoopAction::UiTasks,
        WM_EXITSIZEMOVE => SizeMoveLoopAction::Finish,
        WM_SIZE | WM_WINDOWPOSCHANGED => SizeMoveLoopAction::SyncExtent,
        WM_ERASEBKGND => SizeMoveLoopAction::SuppressErase,
        WM_NCDESTROY => SizeMoveLoopAction::Destroy,
        _ => SizeMoveLoopAction::Forward,
    }
}

fn redraw_size_move_frame(hwnd: HWND) {
    // `RDW_UPDATENOW` sends WM_PAINT while Win32 is inside its modal size/move loop. Winit then
    // emits `RedrawRequested`, which consumes one latest-wins resize generation and presents it.
    if !unsafe {
        RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_UPDATENOW | RDW_NOERASE,
        )
    }
    .as_bool()
    {
        log::warn!("failed to redraw GPUI window from the native size/move loop");
    }
}

/// Service the exposed resize geometry first, then rotate its peers fairly.
/// Every pending window still runs once; no additional timer or frame is created.
fn rotate_modal_window_dispatch<T>(windows: &mut [T], cursor: usize, resizing: Option<usize>) {
    let windows = if let Some(index) = resizing {
        windows[..=index].rotate_right(1);
        &mut windows[1..]
    } else {
        windows
    };
    if !windows.is_empty() {
        windows.rotate_left(cursor % windows.len());
    }
}

/// Snapshot registered windows without holding the HWND registry across GPUI callbacks.
/// The winit event loop cannot dispatch user events while Windows is in its nested drag loop;
/// active companion windows must still receive their own pending presentation requests.
fn dispatch_modal_window_updates(hwnd: HWND, timing: Option<crate::vsync::VSyncEventTiming>) {
    let mut windows = WINDOWS_BY_HWND.with(|registry| {
        registry
            .borrow()
            .values()
            .filter_map(Weak::upgrade)
            .map(WindowsWindow)
            .collect::<Vec<_>>()
    });
    // Synchronize the dragged HWND before any expensive work on its peers,
    // otherwise a slow child-window Paint can postpone the latest WM_SIZE.
    if let Some(active) = native_window(hwnd) {
        active.sync_current_native_size();
    }
    // Finish GPU reports for ALL windows before anyone starts a potentially
    // expensive UI commit. This keeps child window completions responsive
    // when another HWND is continuously live-resizing.
    for window in &windows {
        window.drain_gpu_reports();
    }
    windows.sort_by_key(|window| window.native_hwnd().map_or(0, |hwnd| hwnd.0 as usize));
    let cursor = MODAL_WINDOW_DISPATCH_CURSOR.with(|cursor| {
        let previous = cursor.get();
        cursor.set(previous.wrapping_add(1));
        previous
    });
    let resizing = windows.iter().position(|window| {
        window.native_hwnd() == Some(hwnd)
            && window.is_live_resizing()
            && (window.0.pending_resize.get().is_some()
                || window.0.pending_renderer_size.get().is_some()
                || window.0.pending_native_size_retry.get())
    });
    rotate_modal_window_dispatch(&mut windows, cursor, resizing);
    for window in windows {
        if !window.has_pending_native_frame() {
            continue;
        }
        if let Some(timing) = timing {
            window.dispatch_pending_update_from_vsync(timing, Instant::now());
        } else {
            window.dispatch_pending_update();
        }
    }
}

/// Drain completion reports from all Windows HWNDs while the outer winit
/// user-event loop is paused. The registry borrow ends before any callbacks.
fn drain_modal_gpu_reports() {
    let windows = WINDOWS_BY_HWND.with(|registry| {
        registry
            .borrow()
            .values()
            .filter_map(Weak::upgrade)
            .map(WindowsWindow)
            .collect::<Vec<_>>()
    });
    for window in windows {
        window.drain_gpu_reports();
    }
}

fn dispatch_size_move_frame(hwnd: HWND) {
    if native_window(hwnd).is_none() {
        redraw_size_move_frame(hwnd);
        return;
    }

    // The timer is modal-only. Reconcile native geometry, then run bounded
    // foreground tasks that may build the newest UI Scene. Flush any work queued
    // by those callbacks in the same nested message-loop turn.
    dispatch_modal_window_updates(hwnd, None);
    let needs_more_tasks = super::implementation::poll_modal_foreground_tasks();
    dispatch_modal_window_updates(hwnd, None);
    if needs_more_tasks && let Some(window) = native_window(hwnd) {
        window.0.vsync_scheduler.wake_modal_ui_tasks();
    }
}

unsafe extern "system" fn size_move_loop_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass_id: usize,
    _reference_data: usize,
) -> windows::Win32::Foundation::LRESULT {
    if let Some(kind) = NativeMouseKind::from_message(message, wparam)
        && let Some(window) = native_window(hwnd)
    {
        let mut position = native_mouse_point(lparam);
        // WM_MOUSEWHEEL/HWHEEL use screen coordinates; button messages carry client coordinates.
        let valid = !matches!(kind, NativeMouseKind::Wheel(..))
            || unsafe { ScreenToClient(hwnd, &mut position) }.as_bool();
        let _scope = window.0.native_mouse_position.enter(kind, valid.then_some(position));
        // The native winit procedure still dispatches and owns all input state.
        return unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    }
    if message == WM_CAPTURECHANGED && lparam.0 != hwnd.0 as isize {
        if let Some(window) = native_window(hwnd) {
            // Capture can leave this window without a subsequent MouseInput release.
            // Keep this independent of the callback RefCell for native reentrancy.
            window.0.pressed_button.set(None);
        }
    }
    if message == WM_QUERYENDSESSION {
        return windows::Win32::Foundation::LRESULT(1);
    }

    if message == WM_ENDSESSION {
        if wparam.0 != 0 {
            let shutdown_completed =
                native_window(hwnd).is_some_and(|window| (window.0.end_session_event)());
            log::logger().flush();
            if shutdown_completed {
                std::process::exit(0);
            }
            // The AppCell is currently borrowed. Ask winit's native loop to unwind, then the
            // regular exiting callback gets another chance to perform graceful shutdown.
            unsafe { PostQuitMessage(0) };
        }
        return windows::Win32::Foundation::LRESULT(0);
    }

    if message == WM_POWERBROADCAST
        && let Some(window) = native_window(hwnd)
    {
        (window.0.power_event)(wparam);
    }

    match size_move_loop_action(message, wparam.0) {
        SizeMoveLoopAction::Start => {
            let modal_window = native_window(hwnd);
            let scheduled = modal_window
                .as_ref()
                .is_some_and(|window| window.0.vsync_scheduler.start_modal_loop(hwnd.0 as isize));
            // The last outer RunMainThreadTasks event can already be coalesced
            // before WM_ENTERSIZEMOVE. Explicitly wake the modal HWND now so that
            // pending UI commits are not stranded until WM_EXITSIZEMOVE.
            if let Some(window) = modal_window.as_ref() {
                // Native move and native resize share WM_ENTERSIZEMOVE.
                // Do not force full-GPU redraw for a pure window move.
                window.0.size_move_active.set(true);
                window.0.size_move_has_resized.set(false);
                window.0.vsync_scheduler.wake_modal_ui_tasks();
            }
            // Always keep one LOW-RATE fallback while nested in the OS message
            // loop. Only windows with pending frame/resize work are dispatched.
            start_size_move_timer(hwnd, scheduled);
        }
        SizeMoveLoopAction::Tick => {
            dispatch_size_move_frame(hwnd);
            return windows::Win32::Foundation::LRESULT(0);
        }
        SizeMoveLoopAction::Finish => {
            stop_size_move_timer(hwnd);
            let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
            if let Some(window) = native_window(hwnd) {
                window.0.vsync_scheduler.finish_modal_loop(hwnd.0 as isize);
                window.0.size_move_active.set(false);
                let resized = window.0.size_move_has_resized.replace(false);
                if resized {
                    window.set_live_resize_active(false);
                }
                // Win32's nested size/move loop suspended outer winit event delivery.
                // Always request one final fresh GPUI Scene after the modal operation;
                // stretching the old swapchain pixels is only a transient fallback.
                // Pure moves pay for at most this one final reconciliation, never a
                // recurring frame or GPU animation pump.
                window.sync_current_native_size();
                if resized && let Some(extent) = window.native_client_extent() {
                    // Exiting releases temporary GPU capacity even when the
                    // client extent did not change. Pair that settle with a
                    // fresh scene before accepting subsequent client input.
                    window.queue_resize(PendingWindowsResize {
                        epoch: window.0.size_epoch.get(),
                        logical_size: window.content_size(),
                        scale_factor: window.scale_factor(),
                        drawable_size: gpui::size(
                            DevicePixels(extent.width as i32),
                            DevicePixels(extent.height as i32),
                        ),
                    });
                }
                window.request_frame(PlatformFrameRequest::ui_commit());
            }
            dispatch_size_move_frame(hwnd);
            return result;
        }
        SizeMoveLoopAction::SyncExtent => {
            // Let Win32 finish its native client-geometry update first. DefWindowProc
            // also dispatches WM_SIZE from WM_WINDOWPOSCHANGED when appropriate.
            // Neither native message may execute GPUI layout/prepaint synchronously:
            // sync_size -> queue_resize records the latest extent/epoch and posts
            // a coalesced modal wake; no GPUI layout/prepaint runs on this stack.
            let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
            if let Some(window) = native_window(hwnd) {
                window.sync_current_native_size();
                if window.0.size_move_active.get() && window.0.pending_native_size_retry.get() {
                    // Commit the latest size on a posted modal-loop wake instead of
                    // waiting for the next DWM VSync after a reentrant size read.
                    // This does not run GPUI layout on the WM_SIZE stack.
                    window.0.vsync_scheduler.wake_modal_ui_tasks();
                }
                window.schedule_visibility_report(false);
            }
            return result;
        }
        // The GPU surface owns the complete client area. Letting DefWindowProc erase an enlarged
        // update region exposes the class background brush before the next swapchain present.
        SizeMoveLoopAction::SuppressErase => {
            if let Some(window) = native_window(hwnd)
                && let Some(background) = window.0.startup_background.borrow().as_ref()
                && let Err(error) = background.paint(hwnd, HDC(wparam.0 as *mut c_void))
            {
                log::warn!("failed to repaint Windows startup background: {error:#}");
            }
            return windows::Win32::Foundation::LRESULT(1);
        }
        SizeMoveLoopAction::Destroy => {
            if let Some(window) = native_window(hwnd) {
                window.0.vsync_scheduler.finish_modal_loop(hwnd.0 as isize);
                window.0.size_move_active.set(false);
                if window.0.size_move_has_resized.replace(false) {
                    window.set_live_resize_active(false);
                }
            }
            unregister_native_window(hwnd);
            stop_size_move_timer(hwnd);
            if !unsafe {
                RemoveWindowSubclass(
                    hwnd,
                    Some(size_move_loop_subclass_proc),
                    SIZE_MOVE_LOOP_SUBCLASS_ID,
                )
            }
            .as_bool()
            {
                log::debug!("GPUI native size/move window subclass was already removed");
            }
        }
        SizeMoveLoopAction::VSync => {
            if let Some(window) = native_window(hwnd)
                && let Some(timing) = window.0.vsync_scheduler.take_modal_frame(hwnd.0 as isize)
            {
                // Even if this HWND is in the native modal loop, other GPUI windows
                // can have pending animation/presentation work. Never tick idle windows.
                dispatch_modal_window_updates(hwnd, Some(timing));
                if super::implementation::poll_modal_foreground_tasks() {
                    window.0.vsync_scheduler.wake_modal_ui_tasks();
                }
            }
            return windows::Win32::Foundation::LRESULT(0);
        }
        SizeMoveLoopAction::UiTasks => {
            if let Some(window) = native_window(hwnd)
                && window
                    .0
                    .vsync_scheduler
                    .take_modal_ui_task_wake(hwnd.0 as isize)
            {
                // GPU reports may be the only reason for this wake. Drain them
                // independently; pending native resize work is dispatched below.
                drain_modal_gpu_reports();
                let needs_more_tasks = super::implementation::poll_modal_foreground_tasks();
                // A foreground runnable can enqueue the newest frame request. Flush
                // it here rather than waiting for an outer winit user event which
                // cannot run until the native resize loop exits.
                dispatch_modal_window_updates(hwnd, None);
                if needs_more_tasks {
                    window.0.vsync_scheduler.wake_modal_ui_tasks();
                }
            }
            return windows::Win32::Foundation::LRESULT(0);
        }
        SizeMoveLoopAction::Forward => {}
    }

    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

fn install_size_move_loop_subclass(hwnd: HWND) {
    if !unsafe {
        SetWindowSubclass(
            hwnd,
            Some(size_move_loop_subclass_proc),
            SIZE_MOVE_LOOP_SUBCLASS_ID,
            0,
        )
    }
    .as_bool()
    {
        log::warn!("failed to install GPUI native size/move window subclass");
    }
}

fn should_use_native_decorations(params: &WindowParams) -> bool {
    if params.kind == WindowKind::PopUp {
        return false;
    }

    !params
        .titlebar
        .as_ref()
        .is_some_and(|titlebar| titlebar.appears_transparent)
}

fn should_use_transparent_background(params: &WindowParams) -> bool {
    params.window_background != WindowBackgroundAppearance::Opaque
}

fn should_use_no_redirection_bitmap(
    disable_direct_composition: bool,
    transparent_background: bool,
    resolved_backend: RendererBackend,
) -> bool {
    !disable_direct_composition
        && transparent_background
        && matches!(
            resolved_backend,
            RendererBackend::NovaDx11 | RendererBackend::NovaDx12
        )
}

fn prefers_opaque_fifo_hwnd(
    renderer_options: &RendererOptions,
    backend: RendererBackend,
    transparent: bool,
) -> bool {
    !transparent
        && matches!(backend, RendererBackend::NovaDx11 | RendererBackend::NovaDx12)
        && renderer_options.present_mode == PresentModePreference::Fifo
}

fn renderer_backend_candidates(
    renderer_options: &RendererOptions,
    resolved_backend: RendererBackend,
    transparent: bool,
) -> Vec<RendererBackend> {
    let _ = transparent;
    renderer_options.candidates(resolved_backend)
}

fn configure_renderer_window_style(
    window: &impl raw_window_handle::HasWindowHandle,
    no_redirection: bool,
) -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WS_EX_NOREDIRECTIONBITMAP,
    };
    let raw_window_handle::RawWindowHandle::Win32(handle) = window.window_handle()?.as_raw() else {
        anyhow::bail!("Windows renderer requires HWND");
    };
    let hwnd = HWND(handle.hwnd.get() as *mut _);
    // SAFETY: the window retains the live HWND. Only the composition style changes,
    // before initialization or before the matching swapchain alpha-mode transition.
    unsafe {
        let old = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let mask = WS_EX_NOREDIRECTIONBITMAP.0 as isize;
        let next = if no_redirection {
            old | mask
        } else {
            old & !mask
        };
        if next != old {
            windows::Win32::Foundation::SetLastError(windows::Win32::Foundation::ERROR_SUCCESS);
            if SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next) == 0
                && windows::Win32::Foundation::GetLastError()
                    != windows::Win32::Foundation::ERROR_SUCCESS
            {
                return Err(windows::core::Error::from_thread().into());
            }
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )?;
        }
    }
    Ok(())
}

fn system_backdrop(background_appearance: WindowBackgroundAppearance) -> DWM_SYSTEMBACKDROP_TYPE {
    match background_appearance {
        WindowBackgroundAppearance::Opaque | WindowBackgroundAppearance::Transparent => DWMSBT_NONE,
        WindowBackgroundAppearance::Blurred => DWMSBT_TRANSIENTWINDOW,
        WindowBackgroundAppearance::Mica => DWMSBT_MAINWINDOW,
        WindowBackgroundAppearance::MicaAlt => DWMSBT_TABBEDWINDOW,
    }
}

fn native_system_backdrop(hwnd: HWND) -> windows::core::Result<DWM_SYSTEMBACKDROP_TYPE> {
    let mut backdrop = DWMSBT_NONE;
    // SAFETY: The live HWND and correctly sized stack output remain valid during this call.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &raw mut backdrop as *mut c_void,
            std::mem::size_of_val(&backdrop) as u32,
        )?;
    }
    Ok(backdrop)
}

fn corner_preference_to_windows(
    preference: WindowCornerPreference,
) -> Option<CornerPreference> {
    match preference {
        WindowCornerPreference::SystemDefault => None,
        WindowCornerPreference::Rounded => Some(CornerPreference::Round),
        WindowCornerPreference::RoundedSmall => Some(CornerPreference::RoundSmall),
        WindowCornerPreference::Square => Some(CornerPreference::DoNotRound),
    }
}

fn fallback_corner_radius(hwnd: HWND, preference: WindowCornerPreference) -> Option<Pixels> {
    let (dwm_preference, radius) = match preference {
        WindowCornerPreference::SystemDefault => return None,
        WindowCornerPreference::Rounded => (DWMWCP_ROUND, Some(px(8.0))),
        WindowCornerPreference::RoundedSmall => (DWMWCP_ROUNDSMALL, Some(px(4.0))),
        WindowCornerPreference::Square => (DWMWCP_DONOTROUND, None),
    };
    // Windows 11 accepts this DWM attribute. Windows 10 returns an unsupported-attribute error,
    // in which case a window region supplies the same visible corner without an alpha surface.
    let applied = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &raw const dwm_preference as *const c_void,
            std::mem::size_of_val(&dwm_preference) as u32,
        )
    }
    .is_ok();
    (!applied).then_some(radius).flatten()
}

fn apply_fallback_corner_region(
    hwnd: HWND,
    size: Size<DevicePixels>,
    scale_factor: f32,
    radius: Pixels,
    maximized: bool,
) {
    if maximized {
        // SAFETY: The HWND is live and a null region restores the full rectangular window.
        unsafe { SetWindowRgn(hwnd, None, true) };
        return;
    }
    let width = size.width.0.max(1);
    let height = size.height.0.max(1);
    let diameter = (f32::from(radius) * scale_factor * 2.0).round().max(1.0) as i32;
    // The right and bottom edges are exclusive. Including one extra device pixel keeps the last
    // row and column inside the region while retaining the requested corner radius.
    let region = unsafe { CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter) };
    if region.is_invalid() {
        log::warn!("failed to create Windows fallback rounded-corner region");
        return;
    }
    // On success Windows owns the region handle. Delete it only if ownership was not transferred.
    if unsafe { SetWindowRgn(hwnd, Some(region), true) } == 0
        && !unsafe { DeleteObject(HGDIOBJ(region.0)) }.as_bool()
    {
        log::warn!("failed to dispose an unused Windows rounded-corner region");
    }
}

impl Clone for WindowsWindow {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl WindowsWindow {
    fn default_resize_inset() -> Pixels {
        px(8.0)
    }

    fn native_is_maximized(&self) -> Option<bool> {
        let hwnd = self.native_hwnd()?;
        if hwnd.is_invalid() {
            return None;
        }
        // SAFETY: The HWND comes from the live winit window handle and was checked for null.
        Some(unsafe { IsZoomed(hwnd).as_bool() })
    }

    fn apply_process_default_window_icon(hwnd: HWND) {
        let Some(module) = (unsafe { GetModuleHandleW(None) }).ok() else {
            return;
        };
        let Some(icon) = (unsafe {
            LoadImageW(
                Some(module.into()),
                PCWSTR(1 as _),
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE | LR_SHARED,
            )
        })
        .ok()
        .map(|handle| HICON(handle.0)) else {
            return;
        };

        unsafe {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(icon.0 as isize)),
            );
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(icon.0 as isize)),
            );
        }
    }

    pub(crate) fn window(&self) -> &WinitWindow {
        &self
            .0
            .winit_window
            .get()
            .expect("winit_window should be initialized")
    }

    pub(crate) fn window_id(&self) -> ::winit::window::WindowId {
        self.window().id()
    }

    fn queue_native_drag(&self, resize_edge: Option<ResizeEdge>) {
        if let Err(error) = self
            .0
            .event_loop_proxy
            .send_event(WindowsUserEvent::BeginNativeDrag {
                window_id: self.window_id(),
                resize_edge,
            })
        {
            log::warn!("failed to queue native drag: {error:?}");
        }
    }

    pub(crate) fn start_native_move_now(&self) {
        if let Err(error) = start_winit_window_move(self.window()) {
            log::debug!("winit drag_window failed: {error}");
        }
    }

    pub(crate) fn start_native_resize_now(&self, edge: ResizeEdge) {
        if let Err(error) = start_winit_window_resize(self.window(), edge) {
            log::debug!("winit drag_resize_window failed: {error}");
        }
    }

    pub(crate) fn native_monitor(&self) -> Option<isize> {
        self.native_hwnd().and_then(crate::vsync::monitor_for_window)
    }

    pub(crate) fn request_native_frame_tick(&self) -> bool {
        self.0.vsync_scheduler.request_window_frame(self.native_monitor())
    }

    pub(crate) fn native_hwnd(&self) -> Option<HWND> {
        let raw_handle = self.window().window_handle().ok()?.as_raw();
        match raw_handle {
            raw_window_handle::RawWindowHandle::Win32(handle) => {
                Some(HWND(handle.hwnd.get() as *mut _))
            }
            _ => None,
        }
    }

    pub(crate) fn try_borrow_state(
        &self,
    ) -> Result<std::cell::RefMut<'_, WindowsWindowState>, std::cell::BorrowMutError> {
        self.0.state.try_borrow_mut()
    }

    pub(crate) fn invoke_resize(&self, size: Size<Pixels>, scale_factor: f32) {
        let mut state = self.0.state.borrow_mut();
        if let Some(mut callback) = state.callbacks.resize.take() {
            drop(state);
            callback(size, scale_factor);
            self.0.state.borrow_mut().callbacks.resize = Some(callback);
        }
    }

    pub(crate) fn invoke_active_status_change(&self, is_active: bool) {
        let mut state = self.0.state.borrow_mut();
        if let Some(mut callback) = state.callbacks.active_status_change.take() {
            drop(state);
            callback(is_active);
            self.0.state.borrow_mut().callbacks.active_status_change = Some(callback);
        }
    }

    fn current_visibility(&self) -> WindowVisibility {
        let is_visible = self.native_hwnd().is_some_and(|hwnd| unsafe {
            IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool()
                && !self.0.dwm_cloaked.get()
        });
        if is_visible {
            WindowVisibility::Visible
        } else {
            WindowVisibility::Hidden
        }
    }

    pub(crate) fn rearm_presentation_on_focus(&self) {
        if self.current_visibility() == WindowVisibility::Visible
            && let Ok(renderer) = self.0.renderer.try_borrow()
            && let WindowsRendererState::Ready(owner) = &*renderer
            && owner.ui_frame_backpressured()
        {
            // An occluded window can regain focus without a visibility callback.
            owner.set_presentation_visibility(true);
        }
    }

    fn schedule_visibility_report(&self, desktop_event: bool) {
        // WM_WINDOWPOSCHANGED/WM_SIZE can run hundreds of times during a drag.
        // Visibility normally stays constant; avoid queueing hundreds of tasks
        // in front of the UI resize callback on the same foreground executor.
        if !desktop_event
            && self.0.state.try_borrow().is_ok_and(|state| {
                state.last_visibility.get().is_none()
                    || state.last_visibility.get() == Some(self.current_visibility())
            })
        {
            return;
        }
        if self.0.visibility_report_scheduled.replace(true) {
            return;
        }
        let window = Rc::downgrade(&self.0);
        self.0
            .executor
            .spawn(async move {
                let Some(window) = window.upgrade() else {
                    return;
                };
                let window = WindowsWindow(window);
                window.0.visibility_report_scheduled.set(false);
                // Cloak/uncloak can both arrive before this task runs. Ask DWM for
                // the latest state here, not on every frame or for each duplicate event.
                if let Some(cloaked) = window.native_hwnd().and_then(dwm_cloaked) {
                    window.0.dwm_cloaked.set(cloaked);
                }
                let visibility = window.current_visibility();
                let mut state = window.0.state.borrow_mut();
                if state.last_visibility.get() == Some(visibility) {
                    return;
                }
                state.last_visibility.set(Some(visibility));
                let callback = state.callbacks.visibility_change.take();
                drop(state);
                let visible = matches!(visibility, WindowVisibility::Visible);
                // A startup-hidden HWND must still submit its first frame.
                if (visible || window.is_content_ready())
                    && let WindowsRendererState::Ready(owner) = &*window.0.renderer.borrow()
                {
                    owner.set_presentation_visibility(visible);
                }
                if let Some(mut callback) = callback {
                    callback(visibility);
                    window.0.state.borrow_mut().callbacks.visibility_change = Some(callback);
                }
                if visible {
                    // A hidden window may have a latched request that did not
                    // arm the native scheduler. Restoration owns this wake.
                    window.0.queue_frame_request(PlatformFrameRequest::presentation());
                    if !window.request_native_frame_tick() {
                        window.window().request_redraw();
                    }
                }
            })
            .detach();
    }

    pub(crate) fn take_close_decision(&self) -> Option<bool> {
        let mut state = self.0.state.borrow_mut();
        let mut callback = state.callbacks.should_close.take()?;
        drop(state);
        let should_close = callback();
        self.0.state.borrow_mut().callbacks.should_close = Some(callback);
        Some(should_close)
    }

    pub(crate) fn invoke_close(&self) {
        let callback = self.0.state.borrow_mut().callbacks.close.take();
        if let Some(callback) = callback {
            callback();
        }
    }

    pub(crate) fn invoke_request_frame(&self, options: PlatformFrameRequest) {
        // An already-committed native size must not pull an unrelated
        // ManageTabBody/Download StateNotify through a synchronous full UI draw
        // merely because the mouse button remains held on a resize border.
        if inline_resize_commit_required(
            options.ui_commit_required(),
            self.is_live_resizing(),
            self.0.pending_renderer_size.get().is_some(),
            self.0.pending_resize.get().is_some(),
            self.0.pending_native_size_retry.get(),
            self.0.size_epoch.get(),
            self.0.committed_epoch.get(),
        ) {
            let callback = self.0.state.borrow_mut().callbacks.live_resize_frame.take();
            if let Some(mut callback) = callback {
                let handled = callback(options);
                self.0.state.borrow_mut().callbacks.live_resize_frame = Some(callback);
                if handled {
                    return;
                }
            }
        }
        let sender = self.0.state.borrow().callbacks.request_frame.clone();
        if let Some(sender) = sender
            && !sender.request(options)
        {
            log::trace!("discarding frame request after its UI receiver closed");
        }
    }

    fn invoke_presentation_animation_completed(&self, completion: SceneAnimationCompletion) {
        let state = self.0.state.borrow();
        if let Some(sender) = state.callbacks.presentation_animation_completed.as_ref()
            && sender.unbounded_send(completion).is_err()
        {
            log::trace!("discarding presentation completion after its UI receiver closed");
        }
    }

    pub(crate) fn take_pending_frame_request(&self) -> PlatformFrameRequest {
        let state = self.0.state.borrow();
        let request = state.pending_frame_request.get();
        state
            .pending_frame_request
            .set(PlatformFrameRequest::default());
        request
    }

    pub(crate) fn request_frame(&self, options: PlatformFrameRequest) {
        let newly_pending = self.0.queue_frame_request(options);
        if newly_pending {
            record_redraw_request(self.0.handle.window_id().data().as_ffi());
        }
        if self.is_content_ready() && self.current_visibility() != WindowVisibility::Visible {
            return;
        }
        if self.ui_frame_backpressured()
            && self.0.pending_resize.get().is_none()
            && self.0.pending_renderer_size.get().is_none()
            && !self.0.pending_native_size_retry.get()
        {
            return;
        }
        // A retry may merge into an already-latched slot after its native wake was
        // lost. Re-arming is cheap: the scheduler coalesces pending wakes.
        if !self.request_native_frame_tick() {
            self.window().request_redraw();
        }
    }

    fn request_first_presentable_frame(&self, has_committed_scene: bool) {
        let options = if has_committed_scene {
            PlatformFrameRequest::presentation()
        } else {
            PlatformFrameRequest::ui_commit_and_presentation()
        };
        let callback_registered = self.0.state.borrow().callbacks.request_frame.is_some();
        if !callback_registered {
            self.request_frame(options);
            return;
        }

        // Windows can suppress RedrawRequested for a hidden HWND. Once renderer initialization
        // completes, dispatch exactly this first presentable frame directly so visibility does
        // not wait on a native redraw that cannot arrive until the window is already visible.
        let pending = self.take_pending_frame_request();
        record_frame_request();
        self.invoke_request_frame(pending.merge(options));
    }

    pub(crate) fn clear_timed_out_frame_request(&self, _options: PlatformFrameRequest) {
        // The UI watchdog covers an outstanding UI-owner callback, not the
        // lifetime of the native latest-wins slot. A newer native request may
        // have merged into that slot while the UI callback was queued. Clearing
        // it here loses that newer work (including presentation animation).
        // The watchdog retry merges its original request into the same slot;
        // explicitly wake the native scheduler when the slot is already armed.
        let pending = self.0.state.borrow().pending_frame_request.get();
        if pending.requires_frame()
            && (!self.ui_frame_backpressured() || self.0.pending_renderer_size.get().is_some())
            && !self.request_native_frame_tick()
        {
            self.window().request_redraw();
        }
    }

    pub(crate) fn restore_minimized_window(&self) {
        let Some(hwnd) = self.native_hwnd() else {
            return;
        };
        if hwnd.is_invalid() {
            return;
        }

        // SAFETY: The HWND comes from the live winit window handle and was checked for null.
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
        }
    }

    pub(crate) fn bring_to_foreground(&self) {
        let Some(hwnd) = self.native_hwnd() else {
            return;
        };
        if hwnd.is_invalid() {
            return;
        }

        // SAFETY: The HWND comes from the live winit window handle and was checked for null.
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

pub struct WindowsWindowState {
    pub callbacks: Callbacks,
    pub mouse_position: Cell<Point<Pixels>>,
    pub modifiers: Cell<Modifiers>,
    pub capslock: Cell<Capslock>,
    pub hovered: Cell<bool>,
    pub last_visibility: Cell<Option<WindowVisibility>>,
    pub logical_size: Cell<Size<Pixels>>,
    pub scale_factor: Cell<f32>,
    background_appearance: Cell<WindowBackgroundAppearance>,
    pending_frame_request: Cell<PlatformFrameRequest>,
    pub click_state: RefCell<ClickState>,
}

fn create_windows_renderer(initialization: WindowsRendererInitialization) -> Result<NovaRenderer> {
    let WindowsRendererInitialization {
        window,
        logical_size,
        scale_factor,
        disable_direct_composition,
        renderer_backend_candidates,
        renderer_options,
        window_id,
        transparent,
        atlas,
        no_redirection_bitmap_for_transparency,
        composed,
    } = initialization;
    let drawable_size = logical_size
        .to_device_pixels(scale_factor)
        .map(|axis| DevicePixels(axis.0.max(1)));
    let candidate_count = renderer_backend_candidates.len();
    let mut last_error = None;

    for (candidate_index, candidate) in renderer_backend_candidates.into_iter().enumerate() {
        let composition_available =
            should_use_no_redirection_bitmap(disable_direct_composition, true, candidate);
        let prefer_hwnd = prefers_opaque_fifo_hwnd(&renderer_options, candidate, transparent);
        let mut candidate_composed = composition_available && !prefer_hwnd;
        let create = |use_composition| {
            configure_renderer_window_style(&window, use_composition)?;
            NovaRenderer::with_atlas(
                &window,
                candidate,
                &renderer_options,
                GpuSubmissionMode::Deferred,
                drawable_size,
                transparent || use_composition,
                atlas.clone(),
            )
        };
        let result = match create(candidate_composed) {
            Err(error) if prefer_hwnd && composition_available => {
                // Keep the existing DirectComposition path if this adapter
                // cannot create the opaque HWND FIFO swapchain.
                log::warn!("opaque FIFO HWND unavailable on {candidate:?}; falling back to DirectComposition: {error:#}");
                candidate_composed = true;
                create(true)
            }
            result => result,
        };
        match result {
            Ok(renderer) => {
                composed.store(candidate_composed, Ordering::Release);
                no_redirection_bitmap_for_transparency.store(
                    composition_available,
                    Ordering::Release,
                );
                let gpu_specs = renderer.gpu_specs();
                record_renderer_backend(candidate);
                record_gpu_adapter_diagnostics(&gpu_specs.device_name, &gpu_specs.driver_name);
                log::info!(
                    "Created Windows nova/{} renderer: gpu=\"{}\" driver=\"{}\" info=\"{}\" software={}",
                    candidate,
                    gpu_specs.device_name,
                    gpu_specs.driver_name,
                    gpu_specs.driver_info,
                    gpu_specs.is_software_emulated
                );
                return Ok(renderer);
            }
            Err(error) => {
                let should_try_next = candidate_index + 1 < candidate_count;
                if should_try_next {
                    log::warn!(
                        "Windows nova/{} renderer failed; trying next backend: {error:#}",
                        candidate
                    );
                    last_error = Some(error);
                    continue;
                }
                return Err(error);
            }
        }
    }

    let _ = (disable_direct_composition, window_id);
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no Windows nova renderer candidates")))
}
fn apply_window_background_appearance(
    hwnd: HWND,
    background_appearance: WindowBackgroundAppearance,
) {
    if hwnd.is_invalid() {
        return;
    }

    let backdrop = system_backdrop(background_appearance);
    // Expose native material across the client area. Plain transparency must remove the frame
    // extension as well as the material, so it reveals other windows instead of DWM's frame fill.
    let inset = if backdrop == DWMSBT_NONE { 0 } else { -1 };
    let margins = MARGINS {
        cxLeftWidth: inset,
        cxRightWidth: inset,
        cyTopHeight: inset,
        cyBottomHeight: inset,
    };
    // Attribute support is probed by DWM itself; older Windows versions reject it. No legacy
    // AccentPolicy or desktop capture is used to emulate an unavailable native material.
    // SAFETY: The live HWND and correctly sized stack input remain valid during this call.
    let result = unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) }.and_then(|()| unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &raw const backdrop as *const c_void,
            std::mem::size_of_val(&backdrop) as u32,
        )
    });
    if let Err(error) = result {
        log::debug!("applying native Windows background failed: {error}");
        if backdrop != DWMSBT_NONE {
            let none = DWMSBT_NONE;
            // SAFETY: Same live window and synchronous stack-input contract as above.
            if let Err(error) = unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_SYSTEMBACKDROP_TYPE,
                    &raw const none as *const c_void,
                    std::mem::size_of_val(&none) as u32,
                )
            } {
                log::debug!("clearing native Windows background failed: {error}");
            }
        }
    }
}

enum WindowsRendererState {
    Initializing { has_committed_scene: bool },
    Ready(RenderOwner),
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NativeWindowVisibilityAction {
    None,
    Show { focus: bool },
    Hide,
    Focus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WindowsWindowPresentationState {
    mapped: bool,
    show_requested: bool,
    first_frame_presented: bool,
    background_ready: bool,
    native_visible: bool,
    focus_requested: bool,
}

impl WindowsWindowPresentationState {
    fn new(show_requested: bool, focus_requested: bool) -> Self {
        Self {
            mapped: false,
            show_requested,
            first_frame_presented: false,
            background_ready: false,
            native_visible: false,
            focus_requested,
        }
    }

    fn map(&mut self) -> NativeWindowVisibilityAction {
        self.mapped = true;
        self.reconcile()
    }

    fn request_show(&mut self) -> NativeWindowVisibilityAction {
        self.show_requested = true;
        self.reconcile()
    }

    fn request_hide(&mut self) -> NativeWindowVisibilityAction {
        self.show_requested = false;
        self.focus_requested = false;
        self.reconcile()
    }

    fn request_activation(&mut self) -> NativeWindowVisibilityAction {
        self.show_requested = true;
        self.focus_requested = true;
        self.reconcile()
    }

    fn first_frame_presented(&mut self) -> NativeWindowVisibilityAction {
        self.first_frame_presented = true;
        self.reconcile()
    }

    fn background_ready(&mut self) -> NativeWindowVisibilityAction {
        self.background_ready = true;
        self.reconcile()
    }

    fn revoke_background(&mut self) -> NativeWindowVisibilityAction {
        self.background_ready = false;
        self.reconcile()
    }

    fn reconcile(&mut self) -> NativeWindowVisibilityAction {
        let should_be_visible = self.mapped
            && self.show_requested
            && (self.first_frame_presented || self.background_ready);
        match (self.native_visible, should_be_visible) {
            (false, true) => {
                self.native_visible = true;
                let focus = std::mem::take(&mut self.focus_requested);
                NativeWindowVisibilityAction::Show { focus }
            }
            (true, false) => {
                self.native_visible = false;
                NativeWindowVisibilityAction::Hide
            }
            (true, true) if std::mem::take(&mut self.focus_requested) => {
                NativeWindowVisibilityAction::Focus
            }
            _ => NativeWindowVisibilityAction::None,
        }
    }
}

struct WindowsRendererInitialization {
    window: WindowsRendererWindowHandle,
    logical_size: Size<Pixels>,
    scale_factor: f32,
    disable_direct_composition: bool,
    renderer_backend_candidates: Vec<RendererBackend>,
    renderer_options: RendererOptions,
    window_id: WindowId,
    transparent: bool,
    atlas: NovaRendererAtlas,
    no_redirection_bitmap_for_transparency: Arc<AtomicBool>,
    composed: Arc<AtomicBool>,
}

struct WindowsRendererWindowHandle {
    _window: Arc<WinitWindow>,
    raw_window_handle: raw_window_handle::RawWindowHandle,
}

impl WindowsRendererWindowHandle {
    fn new(window: Arc<WinitWindow>) -> Result<Self> {
        let raw_window_handle = window
            .window_handle()
            .context("capturing Windows renderer window handle")?
            .as_raw();
        anyhow::ensure!(
            matches!(
                raw_window_handle,
                raw_window_handle::RawWindowHandle::Win32(_)
            ),
            "Windows renderer requires a Win32 window handle"
        );
        Ok(Self {
            _window: window,
            raw_window_handle,
        })
    }
}

// SAFETY: The raw Win32 handle is captured on the main thread and remains valid because the
// wrapper owns an Arc to the winit window. Background initialization only borrows the immutable
// HWND/HINSTANCE values to create a graphics surface; it never calls winit APIs off-thread.
unsafe impl Send for WindowsRendererWindowHandle {}

impl raw_window_handle::HasWindowHandle for WindowsRendererWindowHandle {
    fn window_handle(
        &self,
    ) -> std::result::Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError>
    {
        // SAFETY: The raw handle lifetime is bounded by self, which keeps the winit window alive.
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(self.raw_window_handle) })
    }
}

impl raw_window_handle::HasDisplayHandle for WindowsRendererWindowHandle {
    fn display_handle(
        &self,
    ) -> std::result::Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError>
    {
        Ok(raw_window_handle::DisplayHandle::windows())
    }
}

pub(crate) struct WindowsWindowInner {
    display_ids: Rc<RefCell<super::WindowsDisplayIds>>,
    pub(crate) use_native_decorations: bool,
    pub(crate) state: RefCell<WindowsWindowState>,
    pub(crate) pressed_button: Cell<Option<MouseButton>>,
    pub(crate) native_mouse_position: NativeMousePosition,
    pub(crate) input_handler: RefCell<Option<PlatformInputHandler>>,
    ime_cursor_area: Cell<Option<ImeCursorArea>>,
    pub(crate) handle: AnyWindowHandle,
    pub(crate) executor: ForegroundExecutor,
    power_event: Rc<dyn Fn(WPARAM)>,
    end_session_event: Rc<dyn Fn() -> bool>,
    renderer: RefCell<WindowsRendererState>,
    no_redirection_bitmap_for_transparency: Arc<AtomicBool>,
    renderer_atlas: NovaRendererAtlas,
    startup_background: RefCell<Option<StartupBackground>>,
    pub(crate) content_ready: Arc<AtomicBool>,
    presentation_state: Cell<WindowsWindowPresentationState>,
    pending_resize: Cell<Option<PendingWindowsResize>>,
    // Monotonic Win32 client-geometry generation. It changes only when the
    // authoritative HWND client extent or DPI scale actually changed, so an
    // unchanged size can never masquerade as a newer layout generation.
    size_epoch: Cell<u64>,
    // Committed input geometry, mirrored from the frame GPUI last finished.
    // Plain cells (not a state borrow) so pointer conversion never re-enters the
    // window state during input handling.
    committed_epoch: Cell<u64>,
    committed_logical_size: Cell<Size<Pixels>>,
    committed_scale_factor: Cell<f32>,
    // WM_SIZE may arrive while a reentrant input/visibility callback borrows state.
    // Retain one retry bit so the next native cadence re-reads the authoritative HWND size.
    pending_native_size_retry: Cell<bool>,
    frame_dispatch_in_progress: Cell<bool>,
    backpressure_since: Cell<Option<Instant>>,
    ui_frame_cadence: Cell<gpui::platform::FrameCadence>,

    // Native and watchdog frame starts are separate clocks. OS WM_PAINT and modal
    // UI-task callbacks must not consume the queued scene ahead of DWM.
    last_native_vsync_frame_at: Cell<Option<Instant>>,
    last_unpaced_frame_at: Cell<Option<Instant>>,
    visibility_report_scheduled: Cell<bool>,
    dwm_cloaked: Cell<bool>,
    size_move_active: Cell<bool>,
    size_move_has_resized: Cell<bool>,
    pending_live_resize_active: Cell<Option<bool>>,
    vsync_scheduler: Arc<crate::vsync::VSyncScheduler>,
    pub(crate) pending_renderer_size: Cell<Option<PendingWindowsResize>>,
    /// DirectComposition-backed presentation: the previous visual stays published and is
    /// stretched across a native resize, so the client area never shows undefined black.
    composed: Arc<AtomicBool>,
    fallback_corner_radius: Option<Pixels>,
    pub(crate) winit_window: OnceCell<Arc<WinitWindow>>,
    pending_scene: RefCell<Option<QueuedScene>>,
    gpu_reports: Arc<ParkingMutex<GpuReportMailbox>>,
    event_loop_proxy: EventLoopProxy<WindowsUserEvent>,
}

fn defer_scene_until_native_frame(
    window: &WindowsWindow,
    mut packet: PresentationPacket,
    framebuffer_only: bool,
) -> PlatformFrameResult {
    if window.0.presentation_state.get().first_frame_presented {
        let mut pending = window.0.pending_scene.borrow_mut();
        if let Some(previous) = pending.take() {
            packet.merge_pending_damage_from(&previous.packet);
        }
        *pending = Some(QueuedScene {
            packet,
            framebuffer_only,
        });
        drop(pending);
        PlatformWindow::request_frame(window, PlatformFrameRequest::presentation());
        PlatformFrameResult::Queued
    } else {
        PlatformWindow::request_frame(window, PlatformFrameRequest::ui_commit());
        PlatformFrameResult::Deferred
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PendingWindowsResize {
    /// Authoritative client-size generation this geometry belongs to.
    ///
    /// Win32 owns the newest generation; a Scene may only be presented at the
    /// drawable extent of the generation it was laid out for.
    pub(crate) epoch: u64,
    pub(crate) logical_size: Size<Pixels>,
    pub(crate) drawable_size: Size<DevicePixels>,
    pub(crate) scale_factor: f32,
}

impl WindowsWindowInner {
    fn queue_frame_request(&self, options: PlatformFrameRequest) -> bool {
        let state = self.state.borrow();
        let pending = state.pending_frame_request.get();
        let (pending, should_schedule_frame) = merge_frame_request(pending, options);
        state.pending_frame_request.set(pending);
        drop(state);
        record_frame_request();
        should_schedule_frame
    }

    fn window(&self) -> &WinitWindow {
        self.winit_window
            .get()
            .expect("winit_window should be initialized")
    }
}

fn merge_frame_request(
    pending: PlatformFrameRequest,
    options: PlatformFrameRequest,
) -> (PlatformFrameRequest, bool) {
    let already_pending = pending.requires_frame();
    (
        pending.merge(options),
        !already_pending && options.requires_frame(),
    )
}

#[derive(Default)]
pub(crate) struct Callbacks {
    pub(crate) request_frame: Option<gpui::platform::frame::PlatformFrameRequestSender>,
    live_resize_frame: Option<Box<dyn FnMut(PlatformFrameRequest) -> bool>>,
    pub(crate) presentation_animation_completed:
        Option<gpui::platform::frame::SceneAnimationCompletionSender>,
    pub(crate) input: Option<Box<dyn FnMut(gpui::PlatformInput) -> DispatchEventResult>>,
    pub(crate) active_status_change: Option<Box<dyn FnMut(bool)>>,
    pub(crate) visibility_change: Option<Box<dyn FnMut(WindowVisibility)>>,
    pub(crate) hovered_status_change: Option<Box<dyn FnMut(bool)>>,
    pub(crate) resize: Option<Box<dyn FnMut(Size<Pixels>, f32)>>,
    pub(crate) moved: Option<Box<dyn FnMut()>>,
    pub(crate) should_close: Option<Box<dyn FnMut() -> bool>>,
    pub(crate) close: Option<Box<dyn FnOnce()>>,
    pub(crate) hit_test_window_control: Option<Box<dyn FnMut() -> Option<WindowControlArea>>>,
    pub(crate) appearance_changed: Option<Box<dyn FnMut()>>,
}

impl WindowsWindow {
    pub(crate) fn set_frame_interval(&self, interval: Option<std::time::Duration>) {
        let mut cadence = self.0.ui_frame_cadence.get();
        cadence.set_interval(interval);
        self.0.ui_frame_cadence.set(cadence);
        let mut renderer_state = self.0.renderer.borrow_mut();
        if let WindowsRendererState::Ready(renderer) = &mut *renderer_state {
            renderer.set_frame_interval(interval);
        }
    }

    fn ui_frame_backpressured(&self) -> bool {
        let backpressured = self.0.renderer.try_borrow().ok().is_some_and(|renderer| {
            matches!(&*renderer, WindowsRendererState::Ready(owner) if owner.ui_frame_backpressured())
        });
        if !backpressured {
            self.0.backpressure_since.set(None);
            return false;
        }
        let started = self.0.backpressure_since.get().unwrap_or_else(|| {
            let now = Instant::now();
            self.0.backpressure_since.set(Some(now));
            now
        });
        started.elapsed() < UI_FRAME_BACKPRESSURE_STALL_TIMEOUT
    }

    fn claim_ui_frame(&self, display_tick: Option<Instant>, geometry_pending: bool) -> bool {
        if !self.0.vsync_scheduler.uses_display_clock() {
            return true;
        }
        let now = Instant::now();
        let mut cadence = self.0.ui_frame_cadence.get();
        let signal = gpui::platform::FrameSignal {
            source: if display_tick.is_some() {
                gpui::platform::FrameSource::Compositor
            } else {
                gpui::platform::FrameSource::TimerFallback
            },
            at: display_tick.unwrap_or(now),
        };
        if !cadence.claim(now, signal, geometry_pending) {
            return false;
        }
        self.0.ui_frame_cadence.set(cadence);
        true
    }

    /// Consume without holding the GPU mailbox lock across GPUI callbacks.
    pub(crate) fn drain_gpu_reports(&self) {
        let report = self.0.gpu_reports.lock().take();
        if let Some(report) = report {
            self.report_render_owner_frame(report);
        }
    }

    pub(crate) fn report_render_owner_frame(
        &self,
        frame: gpui::platform::render_owner::RenderOwnerFrame,
    ) {
        if frame.submitted {
            self.mark_first_frame_presented();
        }
        if let Some(enqueued_at) = frame.ready_enqueued_at {
            record_backend_ready_wake(
                self.0.handle.window_id().data().as_ffi(),
                enqueued_at,
                Instant::now(),
            );
        }
        for completion in frame.completed_animations {
            self.invoke_presentation_animation_completed(completion);
        }
        if self.is_content_ready() && self.current_visibility() != WindowVisibility::Visible {
            return;
        }
        // Readiness reports release latched producer work even when the submitted
        // scene has no retained animation and therefore no presentation continuation.
        let pending_request = self.0.state.borrow().pending_frame_request.get();
        if !frame.waiting_for_frame_ready
            && pending_request.requires_frame()
            && !frame.ready_enqueued_at.is_some_and(|ready_at| self.dispatch_dxgi_credit_ui_commit(ready_at))
            && !self.request_native_frame_tick()
        {
            self.window().request_redraw();
        }
        if frame.failed {
            self.request_frame(PlatformFrameRequest::ui_commit());
        } else if frame.pending && !frame.waiting_for_frame_ready {
            // If a swapchain-ready notification is armed, another DWM tick
            // cannot make the GPU ready sooner. The callback will wake us.
            self.request_frame(PlatformFrameRequest::presentation());
        }
    }

    fn dispatch_dxgi_credit_ui_commit(&self, ready_at: Instant) -> bool {
        // The graphics owner emits this marker only for a verified DXGI slot.
        // Treat it as a one-shot producer wake, not a fabricated VBlank. Resize,
        // unfocused/hidden windows, background and presentation-only animation
        // retain the original display cadence. A delayed mailbox event can
        // never initiate an immediate draw against a replaced surface.
        if self.0.frame_dispatch_in_progress.get()
            || self.0.pending_resize.get().is_some()
            || self.0.pending_renderer_size.get().is_some()
            || self.0.pending_native_size_retry.get()
            || self.0.size_epoch.get() != self.0.committed_epoch.get()
            || ready_at.elapsed() > Duration::from_millis(4)
            || !self.0.vsync_scheduler.uses_display_clock()
            || !self.window().has_focus()
            || self.current_visibility() != WindowVisibility::Visible
            || self.ui_frame_backpressured()
            || !self.0.state.try_borrow().is_ok_and(|state| {
                state.pending_frame_request.get().ui_commit_required()
            })
        {
            return false;
        }
        self.dispatch_pending_update_with_vsync(None);
        true
    }

    fn submit_render_packet(
        &self,
        mut packet: PresentationPacket,
        framebuffer_only: bool,
    ) -> PlatformFrameResult {
        // A redraw already in transit can outlive minimization. Keep its latest
        // damage latched rather than sending another draw to the GPU owner.
        if self.is_content_ready() && self.current_visibility() != WindowVisibility::Visible {
            return defer_scene_until_native_frame(self, packet, framebuffer_only);
        }
        // The early presentation phase still owns the previous layout. Only
        // a real UI Draw may consume the new native extent; framebuffer replay
        // here would acknowledge a resized surface containing an old-size scene.
        if framebuffer_only && self.0.pending_renderer_size.get().is_some() {
            return PlatformFrameResult::Deferred;
        }
        if let WindowsRendererState::Initializing {
            has_committed_scene,
        } = &mut *self.0.renderer.borrow_mut()
        {
            // The UI owner retains the committed scene and its pending presentation.
            *has_committed_scene |= !framebuffer_only;
            return PlatformFrameResult::Deferred;
        }
        // A native event may overtake layout. Schedule its next generation, but
        // let this immutable Scene submit with its own drawable size. Requiring
        // equality with the moving HWND here can reject every frame in a drag.
        if let Some(native) = self.native_client_extent()
            && !native_extent_matches_layout(packet.layout_extent(), native)
        {
            if gpui::diagnostics::gpu_owner::resize_trace_enabled() {
                log::info!(
                    target: "gpui_resize_trace",
                    "gpui_resize stage=intermediate_scene window_id={} layout_px={:?} native_px={}x{} framebuffer_only={}",
                    self.0.handle.window_id().data().as_ffi(),
                    packet.layout_extent(),
                    native.width,
                    native.height,
                    framebuffer_only,
                );
            }
            self.sync_current_native_size();
            self.request_frame(PlatformFrameRequest::ui_commit());
        }
        if !self.try_apply_queued_renderer_resize(
            packet.layout_extent(),
            packet.layout_epoch(),
        ) {
            return defer_scene_until_native_frame(self, packet, framebuffer_only);
        }
        if !framebuffer_only
            && let Some(stale) = self.0.pending_scene.borrow_mut().take()
        {
            packet.merge_pending_damage_from(&stale.packet);
        }
        let (result, has_submitted_frame, pending_gpu_work) = {
            let renderer_state = self.0.renderer.borrow();
            let WindowsRendererState::Ready(renderer) = &*renderer_state else {
                return defer_scene_until_native_frame(self, packet, framebuffer_only);
            };
            let result = if framebuffer_only {
                renderer.present_framebuffer_only(packet)
            } else {
                renderer.draw(packet)
            };
            (
                result,
                renderer.has_submitted_frame(),
                renderer.has_pending_gpu_work(),
            )
        };
        match result {
            Ok(true) => {
                self.mark_first_frame_presented();
                PlatformFrameResult::Submitted
            }
            Ok(false) if has_submitted_frame || pending_gpu_work => {
                // The GPU report schedules any remaining damage or animation. Requesting a
                // frame here can outlive submission and replay an already idle scene forever.
                PlatformFrameResult::Queued
            }
            Ok(false) => {
                self.request_frame(PlatformFrameRequest::ui_commit());
                PlatformFrameResult::Deferred
            }
            Err(error) => {
                log::error!("failed to submit Windows GPU frame: {error:#}");
                self.request_frame(PlatformFrameRequest::ui_commit());
                PlatformFrameResult::Deferred
            }
        }
    }

    pub(crate) fn new(
        event_loop: &ActiveEventLoop,
        handle: AnyWindowHandle,
        params: WindowParams,
        creation_info: WindowCreationInfo,
        event_loop_proxy: EventLoopProxy<WindowsUserEvent>,
    ) -> Result<Self> {
        let WindowCreationInfo {
            display_ids,
            executor,
            power_event,
            end_session_event,
            disable_direct_composition,
            renderer_backend,
            renderer_options,
            vsync_scheduler,
        } = creation_info;
        let title = params
            .titlebar
            .as_ref()
            .and_then(|titlebar| titlebar.title.as_ref())
            .map(|title| title.to_string())
            .unwrap_or_else(String::new);
        let native_icon = params.window_icons.first().and_then(|icon| {
            ::winit::window::Icon::from_rgba(icon.rgba.as_ref().to_vec(), icon.width, icon.height)
                .log_err()
        });
        let transparent_background = should_use_transparent_background(&params);
        let composed = should_use_no_redirection_bitmap(disable_direct_composition, true, renderer_backend)
            && !prefers_opaque_fifo_hwnd(&renderer_options, renderer_backend, transparent_background);
        let use_native_decorations = should_use_native_decorations(&params);
        let client_corner_preference =
            corner_preference_to_windows(params.window_corner_preference);
        let renderer_backend_candidates = renderer_backend_candidates(
            &renderer_options,
            renderer_backend,
            transparent_background,
        );
        let presentation_state = WindowsWindowPresentationState::new(params.show, params.focus);

        let mut attributes = WinitWindow::default_attributes()
            .with_title(title)
            .with_resizable(params.is_resizable)
            .with_visible(false)
            .with_position(LogicalPosition::new(
                f32::from(params.bounds.origin.x) as f64,
                f32::from(params.bounds.origin.y) as f64,
            ))
            .with_inner_size(LogicalSize::new(
                f32::from(params.bounds.size.width) as f64,
                f32::from(params.bounds.size.height) as f64,
            ))
            .with_active(false)
            .with_transparent(transparent_background)
            .with_no_redirection_bitmap(
                composed
                    || should_use_no_redirection_bitmap(
                        disable_direct_composition,
                        transparent_background,
                        renderer_backend,
                    ),
            );
        if !use_native_decorations {
            // Do not enable winit's undecorated-shadow workaround here. On Windows it shifts the
            // client rectangle by one physical pixel in WM_NCCALCSIZE; the resulting DWM/client
            // mismatch softens the whole surface and makes live resize visibly lag behind it.
            if let Some(corner_preference) = client_corner_preference {
                attributes = attributes.with_corner_preference(corner_preference);
            }
        }
        attributes = attributes.with_window_icon(native_icon);
        if let Some(min_size) = params.window_min_size {
            attributes = attributes.with_min_inner_size(LogicalSize::new(
                f32::from(min_size.width) as f64,
                f32::from(min_size.height) as f64,
            ));
        }
        attributes = attributes.with_decorations(use_native_decorations);

        let winit_window = event_loop
            .create_window(attributes)
            .context("creating winit window")?;
        // Register this custom-drawn window as a native IME text target. With
        // IME disabled, RDP/virtual Unicode text and composition commits can be
        // dropped before they reach GPUI's focused InputHandler.
        winit_window.set_ime_allowed(true);
        let hwnd = Self::native_hwnd_from_winit_window(&winit_window);
        if let Some(hwnd) = hwnd {
            install_size_move_loop_subclass(hwnd);
            apply_window_background_appearance(hwnd, params.window_background);
        }
        let scale_factor = winit_window.scale_factor() as f32;
        let actual_inner_size = winit_window.inner_size();
        let actual_logical_size = Size {
            width: px(actual_inner_size.width as f32 / scale_factor),
            height: px(actual_inner_size.height as f32 / scale_factor),
        };
        let fallback_corner_radius = if use_native_decorations {
            None
        } else {
            hwnd.and_then(|hwnd| fallback_corner_radius(hwnd, params.window_corner_preference))
        };
        if let (Some(hwnd), Some(radius)) = (hwnd, fallback_corner_radius) {
            apply_fallback_corner_region(
                hwnd,
                Size {
                    width: DevicePixels(actual_inner_size.width as i32),
                    height: DevicePixels(actual_inner_size.height as i32),
                },
                scale_factor,
                radius,
                winit_window.is_maximized(),
            );
        }
        if params.window_icons.is_empty()
            && let Some(hwnd) = hwnd
        {
            Self::apply_process_default_window_icon(hwnd);
        }
        if !use_native_decorations {
            if let Some(corner_preference) = client_corner_preference {
                winit_window.set_corner_preference(corner_preference);
            }
        }
        let winit_window = Arc::new(winit_window);
        let renderer_atlas = NovaRendererAtlas::new();
        let no_redirection_bitmap_for_transparency = Arc::new(AtomicBool::new(false));
        let composed = Arc::new(AtomicBool::new(composed));
        let renderer_initialization = WindowsRendererInitialization {
            window: WindowsRendererWindowHandle::new(winit_window.clone())?,
            logical_size: actual_logical_size,
            scale_factor,
            disable_direct_composition,
            renderer_backend_candidates,
            renderer_options,
            window_id: handle.window_id(),
            transparent: transparent_background,
            atlas: renderer_atlas.clone(),
            no_redirection_bitmap_for_transparency: no_redirection_bitmap_for_transparency.clone(),
            composed: composed.clone(),
        };
        let cell = OnceCell::new();
        cell.set(winit_window)
            .map_err(|_| anyhow::anyhow!("Windows winit window was initialized twice"))?;
        let window = Self(Rc::new(WindowsWindowInner {
            use_native_decorations,
            pressed_button: Cell::new(None),
            native_mouse_position: NativeMousePosition::default(),
            state: RefCell::new(WindowsWindowState {
                callbacks: Callbacks::default(),
                mouse_position: Cell::new(Point::default()),
                modifiers: Cell::new(Modifiers::default()),
                capslock: Cell::new(Capslock::default()),
                hovered: Cell::new(false),
                last_visibility: Cell::new(None),
                logical_size: Cell::new(actual_logical_size),
                scale_factor: Cell::new(scale_factor),
                background_appearance: Cell::new(params.window_background),
                pending_frame_request: Cell::new(PlatformFrameRequest::default()),
                click_state: RefCell::new(ClickState::new()),
            }),
            input_handler: RefCell::new(None),
            ime_cursor_area: Cell::new(None),
            display_ids,
            handle,
            executor,
            power_event,
            end_session_event,
            renderer: RefCell::new(WindowsRendererState::Initializing {
                has_committed_scene: false,
            }),
            no_redirection_bitmap_for_transparency,
            renderer_atlas,
            startup_background: RefCell::new(None),
            content_ready: Arc::new(AtomicBool::new(false)),
            presentation_state: Cell::new(presentation_state),
            pending_resize: Cell::new(None),
            size_epoch: Cell::new(0),
            // Before the first frame the native geometry is the input geometry.
            committed_epoch: Cell::new(0),
            committed_logical_size: Cell::new(actual_logical_size),
            committed_scale_factor: Cell::new(scale_factor),
            pending_native_size_retry: Cell::new(false),
            frame_dispatch_in_progress: Cell::new(false),
            backpressure_since: Cell::new(None),
            ui_frame_cadence: Cell::default(),

            last_native_vsync_frame_at: Cell::new(None),
            last_unpaced_frame_at: Cell::new(None),
            visibility_report_scheduled: Cell::new(false),
            dwm_cloaked: Cell::new(hwnd.and_then(dwm_cloaked).unwrap_or(false)),
            size_move_active: Cell::new(false),
            size_move_has_resized: Cell::new(false),
            pending_live_resize_active: Cell::new(None),
            vsync_scheduler,
            pending_renderer_size: Cell::new(None),
            composed,
            fallback_corner_radius,
            winit_window: cell,
            pending_scene: RefCell::new(None),
            gpu_reports: Arc::new(ParkingMutex::new(GpuReportMailbox::default())),
            event_loop_proxy,
        }));
        if let Some(hwnd) = hwnd {
            register_native_window(hwnd, &window);
        }
        window.start_renderer_initialization(renderer_initialization);
        if let Some(hwnd) = hwnd {
            let background = StartupBackground::prepare(
                hwnd,
                params.window_background,
                params.initial_background,
            )
            .unwrap_or_else(|error| {
                log::warn!("failed to prepare Windows startup background: {error:#}");
                None
            });
            let ready = background.is_some();
            *window.0.startup_background.borrow_mut() = background;
            if ready {
                window.update_presentation_state(WindowsWindowPresentationState::background_ready);
            }
        }
        Ok(window)
    }

    fn start_renderer_initialization(&self, initialization: WindowsRendererInitialization) {
        let (sender, receiver) = oneshot::channel();
        let window = self
            .0
            .winit_window
            .get()
            .expect("native window is initialized")
            .clone();
        let events = self.0.event_loop_proxy.clone();
        let window_id = window.id();
        let mailbox = self.0.gpu_reports.clone();
        let scheduler = self.0.vsync_scheduler.clone();
        let report = Arc::new(
            move |frame: gpui::platform::render_owner::RenderOwnerFrame| {
                let needs_wake = mailbox.lock().push(frame);
                // The nested Win32 drag loop cannot service winit UserEvent until the
                // mouse is released. Its HWND directly consumes this one coalesced report.
                // Do not also fill the paused outer event queue with frame notifications.
                if scheduler.wake_modal_ui_tasks() {
                    return;
                }
                if needs_wake
                    && events
                        .send_event(WindowsUserEvent::RenderOwnerFrame { window_id })
                        .is_err()
                {
                    log::trace!("Windows GPU frame receiver closed");
                }
            },
        );
        if let Err(error) = RenderOwner::initialize(
            move || create_windows_renderer(initialization),
            Box::new(window),
            report,
            sender,
        ) {
            self.finish_renderer_initialization(Err(error));
            return;
        }
        let weak_window = Rc::downgrade(&self.0);
        self.0
            .executor
            .spawn(async move {
                let renderer = receiver.await.unwrap_or_else(|error| {
                    Err(anyhow::anyhow!(
                        "Windows GPU owner initialization was cancelled: {error}"
                    ))
                });
                if let Some(window) = weak_window.upgrade() {
                    WindowsWindow(window).finish_renderer_initialization(renderer);
                }
            })
            .detach();
    }
    fn finish_renderer_initialization(&self, renderer: Result<RenderOwner>) {
        match renderer {
            Ok(renderer) => {
                let transparent = self.0.state.borrow().background_appearance.get()
                    != WindowBackgroundAppearance::Opaque;
                // A composed opaque window still uses the premultiplied composition
                // surface; its fully opaque root makes the output visually identical.
                let composition = transparent || self.0.composed.load(Ordering::Acquire);
                if let Err(error) = self.configure_renderer_transparency_style(composition) {
                    self.finish_renderer_initialization(Err(error));
                    return;
                }
                renderer.update_transparency(composition);
                renderer.set_live_resize_active(
                    self.0.pending_live_resize_active.take().unwrap_or(
                        self.0.size_move_active.get() && self.0.size_move_has_resized.get(),
                    ),
                );
                renderer.set_frame_interval(self.0.ui_frame_cadence.get().interval());
                let previous = self
                    .0
                    .renderer
                    .replace(WindowsRendererState::Ready(renderer));
                self.request_first_presentable_frame(matches!(
                    previous,
                    WindowsRendererState::Initializing {
                        has_committed_scene: true
                    }
                ));
            }
            Err(error) => {
                *self.0.renderer.borrow_mut() = WindowsRendererState::Failed;
                log::error!("failed to initialize Windows renderer: {error:#}");
                self.window().set_visible(false);
                self.invoke_close();
            }
        }
    }

    fn configure_renderer_transparency_style(&self, transparent: bool) -> Result<()> {
        configure_renderer_window_style(
            self.window(),
            transparent
                && self
                    .0
                    .no_redirection_bitmap_for_transparency
                    .load(Ordering::Acquire),
        )
    }

    fn update_presentation_state(
        &self,
        update: impl FnOnce(&mut WindowsWindowPresentationState) -> NativeWindowVisibilityAction,
    ) {
        let mut state = self.0.presentation_state.get();
        let action = update(&mut state);
        self.0.presentation_state.set(state);
        self.apply_native_visibility_action(action);
    }

    fn apply_native_visibility_action(&self, action: NativeWindowVisibilityAction) {
        match action {
            NativeWindowVisibilityAction::None => {}
            NativeWindowVisibilityAction::Show { focus } => {
                log::debug!(
                    "showing Windows window: window={} content_ready={}",
                    self.0.handle.window_id().data().as_ffi(),
                    self.is_content_ready(),
                );
                self.window().set_visible(true);
                let has_startup_background = self.0.startup_background.borrow().is_some();
                if has_startup_background
                    && let Some(hwnd) = self.native_hwnd()
                    && !unsafe {
                        RedrawWindow(
                            Some(hwnd),
                            None,
                            None,
                            RDW_INVALIDATE | RDW_ERASE | RDW_UPDATENOW,
                        )
                    }
                    .as_bool()
                {
                    log::warn!("failed to redraw Windows startup background");
                }
                self.restore_minimized_window();
                if focus {
                    self.window().focus_window();
                    self.bring_to_foreground();
                }
            }
            NativeWindowVisibilityAction::Hide => self.window().set_visible(false),
            NativeWindowVisibilityAction::Focus => {
                self.restore_minimized_window();
                self.window().focus_window();
                self.bring_to_foreground();
            }
        }
    }

    fn mark_first_frame_presented(&self) {
        if self.0.presentation_state.get().first_frame_presented {
            return;
        }
        self.0.content_ready.store(true, Ordering::Release);
        self.0.startup_background.borrow_mut().take();
        self.update_presentation_state(WindowsWindowPresentationState::first_frame_presented);
    }

    fn native_hwnd_from_winit_window(window: &WinitWindow) -> Option<HWND> {
        let raw_handle = window.window_handle().ok()?.as_raw();
        match raw_handle {
            raw_window_handle::RawWindowHandle::Win32(handle) => {
                Some(HWND(handle.hwnd.get() as *mut _))
            }
            _ => None,
        }
    }

    fn set_live_resize_active(&self, active: bool) {
        // Win32 modal callbacks may reenter a renderer borrow. Keep the newest
        // transition for the next matching scene, including the final exact settle.
        self.0.pending_live_resize_active.set(Some(active));
        if let Ok(renderer_state) = self.0.renderer.try_borrow()
            && let WindowsRendererState::Ready(renderer) = &*renderer_state
        {
            renderer.set_live_resize_active(active);
            self.0.pending_live_resize_active.set(None);
        }
    }

    pub(crate) fn queue_resize(&self, resize: PendingWindowsResize) {
        if self.0.size_move_active.get() && !self.0.size_move_has_resized.replace(true) {
            // Enable conservative damage only after an actual client-size
            // transition. This control is enqueued once, not per WM_SIZE.
            self.set_live_resize_active(true);
        }
        // Redraw and idle dispatch consume this slot, so an event burst keeps only its latest size
        // without imposing a separate timer cadence on interactive resizing.
        self.0.pending_resize.set(Some(resize));
        // Cover the strip the native client just exposed before the matching Scene
        // exists. The GPU owner coalesces it latest-wins; composition-backed windows
        // keep their old pixels instead. The UI thread never waits on this GPU job.
        self.request_native_resize_cover(resize.drawable_size);
        if let (Some(hwnd), Some(radius)) = (self.native_hwnd(), self.0.fallback_corner_radius) {
            apply_fallback_corner_region(
                hwnd,
                resize.drawable_size,
                resize.scale_factor,
                radius,
                self.native_is_maximized().unwrap_or(false),
            );
        }
        // Never present the previous Scene at the new client extent: only a Scene
        // laid out for that extent may cover it, and the GPU owner decides when the
        // swapchain may be replaced. Composited windows leave the exposed margin
        // transparent until matching pixels arrive, without rescaling old controls.
        // Keep the previous scene paired with its own geometry until the matching
        // new layout arrives; a native size event alone does not update scene layout.
        // Do not rely on WM_PAINT to wake a DirectComposition/no-redirection window.
        // The VSync scheduler already owns the queued commit. Do not post
        // another immediate modal UI wake on every WM_SIZE: those unpaced
        // commits contend with Win32's native edge-drag message processing.
        // The modal timer remains a fallback if DWM stops delivering frames.
        self.request_frame(PlatformFrameRequest::ui_commit());
    }

    /// Asks the GPU owner to re-present the retained frame over a client area that grew
    /// ahead of its next Scene. Never mutates the renderer on this stack.
    fn request_native_resize_cover(&self, size: Size<DevicePixels>) {
        // Composition keeps the old pixels at 1:1 while the exposed margin waits
        // for its matching Scene. Do not queue whole-window stretch/reset work.
        if self.0.composed.load(Ordering::Acquire)
            && self
                .0
                .no_redirection_bitmap_for_transparency
                .load(Ordering::Acquire)
        {
            return;
        }
        if let Ok(renderer_state) = self.0.renderer.try_borrow()
            && let WindowsRendererState::Ready(renderer) = &*renderer_state
        {
            renderer.cover_native_resize(size);
        }
    }

    /// Current per-window DPI resolved from the native HWND.
    fn native_scale_factor(&self) -> Option<f32> {
        let hwnd = self.native_hwnd()?;
        // SAFETY: hwnd belongs to this live top-level window and is valid for the call.
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        (dpi > 0).then(|| resolved_scale_factor(dpi, self.window().scale_factor() as f32))
    }

    /// Read the *current* Win32 client extent. Winit Resized events can be
    /// delivered after the native modal loop already processed a newer WM_SIZE.
    /// Event payloads are notifications, not authoritative layout generations.
    fn native_client_extent(&self) -> Option<::winit::dpi::PhysicalSize<u32>> {
        let hwnd = self.native_hwnd()?;
        let mut rect = RECT::default();
        unsafe { GetClientRect(hwnd, &mut rect) }.ok()?;
        Some(::winit::dpi::PhysicalSize::new(
            (rect.right - rect.left).max(0) as u32,
            (rect.bottom - rect.top).max(0) as u32,
        ))
    }

    pub(crate) fn sync_size(
        &self,
        reported_size: ::winit::dpi::PhysicalSize<u32>,
        scale_factor: f32,
    ) {
        // WM_SIZE (subclass) and delayed winit Resized/ScaleFactorChanged must
        // converge to the same HWND generation. Never let an older event replace
        // the latest pending renderer size with stale geometry. The DPI must be
        // read from Win32 for the same reason: a resize can overtake the
        // ScaleFactorChanged notification while the window crosses monitors.
        let physical_size = self.native_client_extent().unwrap_or(reported_size);
        if physical_size.width == 0 || physical_size.height == 0 {
            return;
        }
        let scale_factor = self
            .native_scale_factor()
            .unwrap_or_else(|| resolved_scale_factor(0, scale_factor));

        let logical_size = Size {
            width: px(physical_size.width as f32 / scale_factor),
            height: px(physical_size.height as f32 / scale_factor),
        };
        let Ok(state) = self.try_borrow_state() else {
            // WM_SIZE can arrive reentrantly from the OS resize loop while input/visibility
            // handling still owns the window state. Never discard the new physical extent.
            // Keep a per-window retry bit so global DWM dispatch will not skip this HWND.
            self.0.pending_native_size_retry.set(true);
            if !self.request_native_frame_tick() {
                self.window().request_redraw();
            }
            return;
        };
        self.0.pending_native_size_retry.set(false);
        if state.logical_size.get() == logical_size && state.scale_factor.get() == scale_factor {
            return;
        }
        state.logical_size.set(logical_size);
        state.scale_factor.set(scale_factor);
        drop(state);
        let epoch = self.advance_size_epoch();

        if gpui::diagnostics::gpu_owner::resize_trace_enabled() {
            // Query the real Win32 client rectangle, not just winit's event payload:
            // an out-of-date WM_SIZE is otherwise indistinguishable from a lost GPUI commit.
            let mut native_rect = RECT::default();
            let actual_client = self.native_hwnd().and_then(|hwnd| {
                unsafe { GetClientRect(hwnd, &mut native_rect) }
                    .ok()
                    .map(|_| {
                        (
                            (native_rect.right - native_rect.left).max(0) as u32,
                            (native_rect.bottom - native_rect.top).max(0) as u32,
                        )
                    })
            });
            let (native_width, native_height) =
                actual_client.unwrap_or((physical_size.width, physical_size.height));
            log::info!(
                target: "gpui_resize_trace",
                "gpui_resize stage=native window_id={} physical_px={}x{} event_px={}x{} logical_px={:.3}x{:.3} scale={:.5} epoch={}",
                self.0.handle.window_id().data().as_ffi(),
                native_width,
                native_height,
                physical_size.width,
                physical_size.height,
                f32::from(logical_size.width),
                f32::from(logical_size.height),
                scale_factor,
                epoch
            );
        }
        self.queue_resize(PendingWindowsResize {
            epoch,
            logical_size,
            drawable_size: Size {
                width: DevicePixels(physical_size.width as i32),
                height: DevicePixels(physical_size.height as i32),
            },
            scale_factor,
        });
    }

    /// Publishes the next Win32 client-geometry generation.
    fn advance_size_epoch(&self) -> u64 {
        let epoch = self.0.size_epoch.get().wrapping_add(1).max(1);
        self.0.size_epoch.set(epoch);
        epoch
    }

    pub(crate) fn sync_current_native_size(&self) {
        // sync_size() always resolves the latest HWND client rectangle, even if
        // winit's cached inner_size still belongs to a previous modal resize.
        self.sync_size(
            self.window().inner_size(),
            self.window().scale_factor() as f32,
        );
    }

    pub(crate) fn dispatch_pending_update(&self) {
        // WM_PAINT, modal UI-task wakes and the fallback timer may all arrive
        // between DWM ticks. Only the native VSync callback consumes pending
        // resize generations while DWM is healthy; otherwise these wakes can
        // repeatedly rebuild the layout before Windows handles the next drag.
        let now = Instant::now();
        if !allow_unpaced_native_frame(
            self.0.vsync_scheduler.is_active(),
            now,
            self.0.last_native_vsync_frame_at.get(),
            self.0.last_unpaced_frame_at.get(),
        ) {
            if self.has_pending_native_frame() {
                self.request_native_frame_tick();
            }
            return;
        }
        if self.0.vsync_scheduler.is_active() {
            self.0.last_unpaced_frame_at.set(Some(now));
        }
        self.dispatch_pending_update_with_vsync(None);
    }

    pub(crate) fn dispatch_pending_update_from_vsync(
        &self,
        timing: crate::vsync::VSyncEventTiming,
        event_received_at: Instant,
    ) {
        record_native_vsync_wake(
            self.0.handle.window_id().data().as_ffi(),
            timing.reported_refresh_period,
            timing.reported_composition_period,
            event_received_at,
        );
        self.0
            .last_native_vsync_frame_at
            .set(Some(event_received_at));
        self.dispatch_pending_update_with_vsync(Some((timing, event_received_at)));
    }

    fn dispatch_pending_update_with_vsync(
        &self,
        vsync_timing: Option<(crate::vsync::VSyncEventTiming, Instant)>,
    ) {
        if self.is_content_ready() && self.current_visibility() != WindowVisibility::Visible {
            return;
        }
        // A frame callback may synchronously pump another native message. Leave any newly queued
        // resize/frame request in its latest-wins slot for the next timer or redraw instead of
        // taking it while the callback is temporarily removed from `Callbacks`.
        if self.0.frame_dispatch_in_progress.replace(true) {
            return;
        }
        if self.0.pending_native_size_retry.replace(false) {
            // A nested WM_SIZE could not borrow the native window. Resolve the
            // current HWND client rectangle before the UI cadence gate: even
            // when this tick is throttled, the latest geometry generation must
            // be published so the next permitted UI commit does not rebuild a
            // stale size. This does not invoke Layout/Prepaint or queue a GPU
            // swapchain change ahead of its matching Scene.
            self.sync_current_native_size();
        }
        self.dispatch_pending_resize();
        let options = self.take_pending_frame_request();
        if options.requires_frame() {
            let display_tick_at = vsync_timing.and_then(|(timing, _)| timing.display_tick_at);
            if !options.ui_commit_required() {
                self.recover_stale_pending_renderer_resize();
            }
            let had_active_presentation = self.has_active_presentation_animations();
            // WM_ENTERSIZEMOVE may remain active long after the user stops
            // moving the border. Block animation-only submission for actual
            // uncommitted geometry, not for the entire held mouse gesture.
            // This also protects an epoch advanced before dispatch_pending_resize.
            let resize_pending = self.0.pending_renderer_size.get().is_some();
            let matching_scene_pending = native_resize_needs_matching_scene(
                self.0.pending_resize.get().is_some(),
                self.0.pending_native_size_retry.get(),
                self.0.size_epoch.get(),
                self.0.committed_epoch.get(),
            );
            // Do not enter Layout/Paint while a previous scene is held by native
            // backpressure. Dirty state stays latched; the owner report resumes it.
            // Geometry transactions bypass this gate to keep live resize progressing.
            if !matching_scene_pending && !resize_pending && self.ui_frame_backpressured() {
                self.0.queue_frame_request(options);
                self.0.frame_dispatch_in_progress.set(false);
                return;
            }
            let ui_requested = options.ui_commit_required();
            let ui_claimed = ui_requested
                && self.claim_ui_frame(display_tick_at, matching_scene_pending);
            // A fresh UI scene supersedes a retained-animation tick on this slot.
            // Do not submit both the old and new scene against the same refresh.
            let try_animation_present = !ui_claimed && should_attempt_animation_present(
                had_active_presentation,
                matching_scene_pending,
                resize_pending,
            );
            let presented = if try_animation_present {
                let window_id = self.0.handle.window_id().data().as_ffi();
                record_present_attempt(window_id);
                let frame_started_at = Instant::now();
                // Ready/redraw wakes also need renderer/backend timings. Their
                // VSync-specific durations are zero, not an absent timing sample.
                let presentation_timing = Some(
                    ActivePresentationTiming::from_frame_start(frame_started_at).with_native_timing(
                        display_tick_at,
                        vsync_timing.map_or(Duration::ZERO, |(timing, _)| timing.pacing_wait),
                        vsync_timing.map_or(Duration::ZERO, |(timing, event_received_at)| {
                            event_received_at.saturating_duration_since(timing.enqueued_at)
                        }),
                        vsync_timing.map_or(Duration::ZERO, |(_, event_received_at)| {
                            frame_started_at.saturating_duration_since(event_received_at)
                        }),
                    ),
                );
                match PlatformWindow::present_active_frame(
                    self,
                    frame_started_at,
                    presentation_timing,
                ) {
                    Ok(Some(frame)) => {
                        if frame.continues {
                            self.request_frame(PlatformFrameRequest::presentation());
                        }
                        for completion in frame.completed_animations {
                            self.invoke_presentation_animation_completed(completion);
                        }
                        true
                    }
                    Ok(None) => false,
                    Err(error) => {
                        log::error!("failed to present active Windows scene: {error:#}");
                        false
                    }
                }
            } else {
                false
            };
            if try_animation_present
                && !presented
                && matches!(self.current_visibility(), WindowVisibility::Visible)
            {
                record_active_presentation_retry(self.0.handle.window_id().data().as_ffi());
                // A saturated DXGI frame-latency queue is transient. Retry on the native
                // cadence without waiting for a UI commit to unblock the compositor.
                self.request_frame(PlatformFrameRequest::presentation());
            }
            if options.ui_commit_required() || (!presented && !had_active_presentation) {
                // Build the newest size on this native tick even while an older
                // GPU packet waits for readiness. The owner replaces queued
                // Resize/Draw pairs; waiting here would force the old layout to
                // present first and postpone its replacement to another tick.
                if ui_claimed
                    || (!ui_requested && self.claim_ui_frame(display_tick_at, matching_scene_pending))
                {
                    self.invoke_request_frame(options);
                } else {
                    // Keep both work domains pending until a usable native tick.
                    self.0.queue_frame_request(options);
                }
            }
        }
        self.0.frame_dispatch_in_progress.set(false);
        // A native message loop can dispatch the scheduled redraw reentrantly while the
        // callback above is still running. Re-arm requests left behind by that callback.
        let pending = self.0.state.borrow().pending_frame_request.get();
        if pending.requires_frame()
            && (!self.ui_frame_backpressured() || self.0.pending_renderer_size.get().is_some())
            && !self.request_native_frame_tick()
        {
            self.window().request_redraw();
        }
    }

    /// Whether a native cadence event has any work for this particular window.
    /// This avoids O(windows × refresh_rate) empty callbacks and per-window telemetry.
    pub(crate) fn has_pending_native_frame(&self) -> bool {
        if self.is_content_ready() && self.current_visibility() != WindowVisibility::Visible {
            return false;
        }
        // Native Win32 messages may be delivered reentrantly while a callback owns
        // the state RefCell. Never dispatch a frame through that outstanding borrow.
        let Ok(state) = self.0.state.try_borrow() else {
            self.request_native_frame_tick();
            return false;
        };
        self.0.pending_resize.get().is_some()
            || self.0.pending_native_size_retry.get()
            || (state.pending_frame_request.get().requires_frame()
                && (!self.ui_frame_backpressured() || self.0.pending_renderer_size.get().is_some()))
    }

    pub(crate) fn dispatch_pending_resize(&self) {
        let Some(resize) = self.0.pending_resize.take() else {
            return;
        };
        self.0.pending_renderer_size.set(Some(resize));
        // The resize callback can invalidate layout/prepaint. Measure it on
        // the scheduled frame consumer, never on the native WM_SIZE stack.
        let callback_started_at = Instant::now();
        self.invoke_resize(resize.logical_size, resize.scale_factor);
        let callback_elapsed = callback_started_at.elapsed();
        if callback_elapsed >= Duration::from_millis(16) {
            log::debug!(
                target: "gpui_gpu_resize",
                "resize_callback window_id={} epoch={} logical={:?} callback_us={}",
                self.0.handle.window_id().data().as_ffi(),
                resize.epoch,
                resize.logical_size,
                callback_elapsed.as_micros(),
            );
        }
        self.request_frame(PlatformFrameRequest::ui_commit());
    }

    /// Retarget a stale pending native resize to the committed Scene when no
    /// Scene generation is in flight. Returns true when the request was resolved.
    fn recover_stale_pending_renderer_resize(&self) -> bool {
        let Some(pending) = self.0.pending_renderer_size.get() else {
            return false;
        };
        let committed_epoch = self.0.committed_epoch.get();
        let committed_scale = self.0.committed_scale_factor.get();
        let committed_size = self.0.committed_logical_size.get();
        let committed_extent = (committed_scale > 0.0).then(|| {
            (
                (f32::from(committed_size.width) * committed_scale).round().max(0.0) as u32,
                (f32::from(committed_size.height) * committed_scale).round().max(0.0) as u32,
            )
        });
        let native_extent = self
            .native_client_extent()
            .map(|extent| (extent.width, extent.height));
        let pending_request = (
            pending.epoch,
            (
                pending.drawable_size.width.0.max(0) as u32,
                pending.drawable_size.height.0.max(0) as u32,
            ),
        );
        // If a Scene generation is queued in the window state, let it produce its
        // own matching geometry. Reentrant borrows are treated as "queued" so a
        // presentation callback never steals a generation that is being built.
        let ui_commit_pending = match self.0.state.try_borrow() {
            Ok(state) => state.pending_frame_request.get().ui_commit_required(),
            Err(_) => true,
        };
        let Some((width, height, epoch)) = stale_pending_resize_recovery(
            Some(pending_request),
            committed_epoch,
            committed_extent,
            native_extent,
            ui_commit_pending,
        ) else {
            return false;
        };

        let Ok(mut renderer_state) = self.0.renderer.try_borrow_mut() else {
            return false;
        };
        let WindowsRendererState::Ready(renderer) = &mut *renderer_state else {
            return false;
        };
        renderer.update_drawable_size(
            gpui::size(DevicePixels(width as i32), DevicePixels(height as i32)),
            epoch,
        );
        self.0.pending_renderer_size.set(None);
        if gpui::diagnostics::gpu_owner::resize_trace_enabled() {
            log::info!(
                target: "gpui_resize_trace",
                "gpui_resize stage=stale_pending_recovered window_id={} pending_epoch={} committed_epoch={} pending_px={}x{} committed_px={}x{}",
                self.0.handle.window_id().data().as_ffi(),
                pending.epoch,
                epoch,
                pending.drawable_size.width.0,
                pending.drawable_size.height.0,
                width,
                height,
            );
        }
        true
    }

    fn try_apply_queued_renderer_resize(
        &self,
        scene_extent: Option<(u32, u32)>,
        scene_epoch: u64,
    ) -> bool {
        let mut renderer_state = self.0.renderer.borrow_mut();
        let WindowsRendererState::Ready(renderer) = &mut *renderer_state else {
            return false;
        };
        if let Some(active) = self.0.pending_live_resize_active.take() {
            renderer.set_live_resize_active(active);
        }
        if let Some(resize) = self.0.pending_renderer_size.take() {
            let pending_extent = (
                resize.drawable_size.width.0.max(0) as u32,
                resize.drawable_size.height.0.max(0) as u32,
            );
            if resize.epoch != scene_epoch
                || scene_extent.is_some_and(|layout| layout != pending_extent)
            {
                // Keep the future native request for its own UI commit. The
                // current packet still needs a drawable in its coordinate space.
                self.0.pending_renderer_size.set(Some(resize));
                if let Some((width, height)) = scene_extent {
                    renderer.update_drawable_size(
                        gpui::size(DevicePixels(width as i32), DevicePixels(height as i32)),
                        scene_epoch,
                    );
                }
            } else {
                renderer.update_drawable_size(resize.drawable_size, resize.epoch);
            }
        }
        true
    }
}

impl raw_window_handle::HasWindowHandle for WindowsWindow {
    fn window_handle(
        &self,
    ) -> std::result::Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError>
    {
        self.window().window_handle()
    }
}

impl raw_window_handle::HasDisplayHandle for WindowsWindow {
    fn display_handle(
        &self,
    ) -> std::result::Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError>
    {
        Ok(raw_window_handle::DisplayHandle::windows())
    }
}

impl Drop for WindowsWindow {
    fn drop(&mut self) {
        // A stale child-window override must never raise the cadence of
        // unrelated, later-created windows after the child closes.
        if Rc::strong_count(&self.0) == 1 {
            self.0
                .vsync_scheduler
                .set_window_background_interval(self.0.handle.window_id().as_u64(), None);
        }
    }
}

impl PlatformWindow for WindowsWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        let state = self.0.state.borrow();
        let scale_factor = state.scale_factor.get();
        let logical_size = state.logical_size.get();
        let origin = self
            .window()
            .outer_position()
            .map(|position| Point {
                x: px(position.x as f32 / scale_factor),
                y: px(position.y as f32 / scale_factor),
            })
            .unwrap_or_default();

        Bounds {
            origin,
            size: logical_size,
        }
    }

    fn is_maximized(&self) -> bool {
        self.native_is_maximized()
            .unwrap_or_else(|| self.window().is_maximized())
    }

    fn is_minimized(&self) -> bool {
        self.window().is_minimized().unwrap_or(false)
    }

    fn window_bounds(&self) -> WindowBounds {
        let bounds = self.bounds();
        if self.window().fullscreen().is_some() {
            WindowBounds::Fullscreen(bounds)
        } else if self.is_maximized() {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }
    }

    /// get the logical size of the app's drawable area.
    ///
    /// Currently, GPUI uses the logical size of the app to handle mouse interactions (such as
    /// whether the mouse collides with other elements of GPUI).
    fn content_size(&self) -> Size<Pixels> {
        self.0.state.borrow().logical_size.get()
    }

    fn content_epoch(&self) -> u64 {
        self.0.size_epoch.get()
    }

    fn set_committed_geometry(&self, epoch: u64, size: Size<Pixels>, scale_factor: f32) {
        self.0.committed_epoch.set(epoch);
        self.0.committed_logical_size.set(size);
        self.0.committed_scale_factor.set(scale_factor);
    }

    /// Win32 resize messages can run far ahead of the last committed Scene.
    /// Pointer input is matched against that Scene's hitboxes, so it must be
    /// converted with the committed scale instead of the newest native DPI.
    fn committed_scale_factor(&self) -> f32 {
        self.0.committed_scale_factor.get()
    }

    fn is_content_ready(&self) -> bool {
        self.0.content_ready.load(Ordering::Acquire)
    }

    fn resize(&mut self, size: Size<Pixels>) {
        request_window_inner_size(self.window(), size);
    }

    fn set_window_origin(&mut self, origin: Point<Pixels>) -> bool {
        let scale_factor = f64::from(self.0.state.borrow().scale_factor.get());
        self.window()
            .set_outer_position(::winit::dpi::PhysicalPosition::new(
                f64::from(f32::from(origin.x)) * scale_factor,
                f64::from(f32::from(origin.y)) * scale_factor,
            ));
        true
    }

    fn scale_factor(&self) -> f32 {
        self.0.state.borrow().scale_factor.get()
    }

    fn appearance(&self) -> WindowAppearance {
        match self.window().theme() {
            Some(::winit::window::Theme::Light) => WindowAppearance::Light,
            Some(::winit::window::Theme::Dark) => WindowAppearance::Dark,
            None => WindowAppearance::default(),
        }
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        WindowsDisplay::from_window_monitor(self.window(), &mut self.0.display_ids.borrow_mut())
            .map(|display| Rc::new(display) as Rc<dyn PlatformDisplay>)
    }

    fn display_id(&self) -> Option<gpui::DisplayId> {
        WindowsDisplay::id_from_window(self.window(), &mut self.0.display_ids.borrow_mut())
    }

    fn mouse_position(&self) -> Point<Pixels> {
        self.0.state.borrow().mouse_position.get()
    }

    fn modifiers(&self) -> Modifiers {
        self.0.state.borrow().modifiers.get()
    }

    fn capslock(&self) -> Capslock {
        self.0.state.borrow().capslock.get()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        if let Ok(mut slot) = self.0.input_handler.try_borrow_mut() {
            *slot = Some(input_handler);
        } else {
            log::warn!("input handler is already borrowed while setting a new handler");
        }
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        match self.0.input_handler.try_borrow_mut() {
            Ok(mut slot) => slot.take(),
            Err(_) => {
                log::warn!("input handler is already borrowed while taking the handler");
                None
            }
        }
    }

    fn prompt(
        &self,
        level: PromptLevel,
        msg: &str,
        detail: Option<&str>,
        answers: &[PromptButton],
    ) -> Option<Receiver<usize>> {
        let (done_tx, done_rx) = oneshot::channel();
        let msg = msg.to_string();
        let detail_string = detail.map(|detail| detail.to_string());
        let prompt_text = msg.clone();
        let handle = self.native_hwnd().unwrap_or_default();
        let answers = answers.to_vec();
        self.0
            .executor
            .spawn(async move {
                let mut config = TASKDIALOGCONFIG::default();
                config.cbSize = std::mem::size_of::<TASKDIALOGCONFIG>() as _;
                config.hwndParent = handle;
                let title;
                let main_icon;
                match level {
                    gpui::PromptLevel::Info => {
                        title = windows::core::w!("Info");
                        main_icon = TD_INFORMATION_ICON;
                    }
                    gpui::PromptLevel::Warning => {
                        title = windows::core::w!("Warning");
                        main_icon = TD_WARNING_ICON;
                    }
                    gpui::PromptLevel::Critical => {
                        title = windows::core::w!("Critical");
                        main_icon = TD_ERROR_ICON;
                    }
                };
                config.pszWindowTitle = title;
                config.Anonymous1.pszMainIcon = main_icon;
                let instruction = HSTRING::from(msg);
                config.pszMainInstruction = PCWSTR::from_raw(instruction.as_ptr());
                let hints_encoded;
                if let Some(ref hints) = detail_string {
                    hints_encoded = HSTRING::from(hints);
                    config.pszContent = PCWSTR::from_raw(hints_encoded.as_ptr());
                };
                let mut button_id_map = Vec::with_capacity(answers.len());
                let mut buttons = Vec::new();
                let mut btn_encoded = Vec::new();
                for (index, btn) in answers.iter().enumerate() {
                    let encoded = HSTRING::from(btn.label().as_ref());
                    let button_id = match btn {
                        PromptButton::Ok(_) => IDOK.0,
                        PromptButton::Cancel(_) => IDCANCEL.0,
                        // the first few low integer values are reserved for known buttons
                        // so for simplicity we just go backwards from -1
                        PromptButton::Other(_) => -(index as i32) - 1,
                    };
                    button_id_map.push(button_id);
                    buttons.push(TASKDIALOG_BUTTON {
                        nButtonID: button_id,
                        pszButtonText: PCWSTR::from_raw(encoded.as_ptr()),
                    });
                    btn_encoded.push(encoded);
                }
                config.cButtons = buttons.len() as _;
                config.pButtons = buttons.as_ptr();

                config.pfCallback = None;
                let fallback_content = detail_string
                    .as_deref()
                    .map(|detail| format!("{prompt_text}\n\n{detail}"))
                    .unwrap_or_else(|| prompt_text.clone());
                // SAFETY: The button array and its strings, instruction and hints
                // stay live until the synchronous dialog returns.
                let res = unsafe {
                    crate::dialogs::show_task_dialog_or_message_box(
                        &config,
                        "Prompt",
                        &fallback_content,
                    )
                }
                .unwrap_or_default();

                if let Some(clicked) = button_id_map.iter().position(|&button_id| button_id == res)
                {
                    let _ = done_tx.send(clicked);
                }
            })
            .detach();

        Some(done_rx)
    }

    fn activate(&self) {
        self.update_presentation_state(WindowsWindowPresentationState::request_activation);
        self.request_frame(PlatformFrameRequest::ui_commit_and_presentation());
    }

    fn is_active(&self) -> bool {
        self.0.window().has_focus()
    }

    fn visibility(&self) -> WindowVisibility {
        self.current_visibility()
    }

    fn is_hovered(&self) -> bool {
        self.0.state.borrow().hovered.get()
    }

    fn set_title(&mut self, title: &str) {
        self.window().set_title(title);
    }

    fn set_background_appearance(&self, background_appearance: WindowBackgroundAppearance) {
        let transparent = background_appearance != WindowBackgroundAppearance::Opaque;
        let old_transparent = self.background_appearance() != WindowBackgroundAppearance::Opaque;
        // Keep a working opaque DirectComposition fallback on repeated opaque
        // appearance updates; an actual transparency change still switches paths.
        let composition = transparent
            || (!old_transparent && self.0.composed.load(Ordering::Acquire));
        let renderer_ready = matches!(&*self.0.renderer.borrow(), WindowsRendererState::Ready(_));
        self.window().set_transparent(transparent);
        if renderer_ready
            && let Err(error) = self.configure_renderer_transparency_style(composition)
        {
            self.window().set_transparent(old_transparent);
            if let Err(restore_error) = self.configure_renderer_transparency_style(
                old_transparent || self.0.composed.load(Ordering::Acquire),
            )
            {
                log::warn!("failed to restore Windows renderer style: {restore_error:#}");
            }
            log::warn!("failed to update Windows renderer transparency style: {error:#}");
            return;
        }
        if transparent {
            let had_startup_background = self.0.startup_background.borrow_mut().take().is_some();
            if had_startup_background {
                self.update_presentation_state(WindowsWindowPresentationState::revoke_background);
            }
        }
        self.0
            .state
            .borrow()
            .background_appearance
            .set(background_appearance);
        if let Some(hwnd) = self.native_hwnd() {
            apply_window_background_appearance(hwnd, background_appearance);
        }
        if let WindowsRendererState::Ready(renderer) = &mut *self.0.renderer.borrow_mut() {
            self.0.composed.store(
                composition && self.0.no_redirection_bitmap_for_transparency.load(Ordering::Acquire),
                Ordering::Release,
            );
            renderer.update_transparency(composition);
        }
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        self.0.state.borrow().background_appearance.get()
    }

    fn background_capabilities(&self) -> WindowBackgroundCapabilities {
        let supported = self
            .native_hwnd()
            .is_some_and(|hwnd| native_system_backdrop(hwnd).is_ok());
        WindowBackgroundCapabilities {
            blurred: supported,
            mica: supported,
            mica_alt: supported,
        }
    }

    fn effective_background_appearance(&self) -> WindowBackgroundAppearance {
        let requested = self.background_appearance();
        if requested == WindowBackgroundAppearance::Opaque {
            return requested;
        }
        match self
            .native_hwnd()
            .and_then(|hwnd| native_system_backdrop(hwnd).ok())
        {
            Some(DWMSBT_MAINWINDOW) => WindowBackgroundAppearance::Mica,
            Some(DWMSBT_TABBEDWINDOW) => WindowBackgroundAppearance::MicaAlt,
            Some(DWMSBT_TRANSIENTWINDOW) => WindowBackgroundAppearance::Blurred,
            _ => WindowBackgroundAppearance::Transparent,
        }
    }

    fn show(&self) {
        self.update_presentation_state(WindowsWindowPresentationState::request_show);
        self.request_frame(PlatformFrameRequest::ui_commit_and_presentation());
    }

    fn hide_window(&self) {
        self.update_presentation_state(WindowsWindowPresentationState::request_hide);
    }

    fn request_native_close(&self) {
        // Native CloseRequested has already taken its one-shot on_close
        // callback, and owns HWND deregistration. Do not queue it again.
        if self.0.state.borrow().callbacks.close.is_none() {
            return;
        }
        // Programmatic GPUI close bypasses winit CloseRequested. Dispatch
        // native deregistration after the current UI callback unwinds.
        if self
            .0
            .event_loop_proxy
            .send_event(WindowsUserEvent::RemoveNativeWindow {
                window_id: self.window().id(),
            })
            .is_err()
        {
            log::trace!("native event loop already exited while closing GPUI window");
        }
    }

    fn minimize(&self) {
        minimize_window(self.window());
    }

    fn maximize(&self) {
        maximize_window(self.window());
    }

    fn restore(&self) {
        restore_winit_window(self.window());
        self.restore_minimized_window();
        self.window().request_redraw();
    }

    fn zoom(&self) {
        toggle_window_maximized(self.window());
    }

    fn toggle_fullscreen(&self) {
        toggle_window_fullscreen(self.window());
    }

    fn is_fullscreen(&self) -> bool {
        self.window().fullscreen().is_some()
    }

    fn request_frame(&self, options: PlatformFrameRequest) {
        WindowsWindow::request_frame(self, options);
    }

    fn frame_request_timed_out(&self, options: PlatformFrameRequest) {
        self.clear_timed_out_frame_request(options);
    }

    fn start_window_move(&self) {
        self.queue_native_drag(None);
    }

    fn start_window_resize(&self, edge: ResizeEdge) {
        self.queue_native_drag(Some(edge));
    }

    fn window_decorations(&self) -> Decorations {
        if self.0.use_native_decorations {
            Decorations::Server
        } else {
            Decorations::Client {
                tiling: Tiling::default(),
            }
        }
    }

    fn is_live_resizing(&self) -> bool {
        self.0.size_move_active.get() && self.0.size_move_has_resized.get()
    }

    fn default_client_inset(&self) -> Option<Pixels> {
        (!self.0.use_native_decorations).then(Self::default_resize_inset)
    }

    fn set_frame_request_sender(&self, sender: gpui::platform::frame::PlatformFrameRequestSender) {
        self.0.state.borrow_mut().callbacks.request_frame = Some(sender);
    }

    fn set_frame_interval(&self, interval: Option<std::time::Duration>) {
        WindowsWindow::set_frame_interval(self, interval);
    }

    fn set_inactive_frame_interval(&self, interval: Option<Duration>) {
        self.0
            .vsync_scheduler
            .set_window_background_interval(self.0.handle.window_id().as_u64(), interval);
    }

    fn native_inactive_frame_clock_interval(&self) -> Option<Duration> {
        self.0.vsync_scheduler.raised_background_interval()
    }

    fn native_frame_clock_interval(&self) -> Option<Duration> {
        if self.0.vsync_scheduler.uses_display_clock() {
            self.0.ui_frame_cadence.get().interval()
        } else {
            self.0.vsync_scheduler.native_unpaced_interval()
        }
    }

    fn on_live_resize_frame(&self, callback: Box<dyn FnMut(PlatformFrameRequest) -> bool>) {
        self.0.state.borrow_mut().callbacks.live_resize_frame = Some(callback);
    }

    fn set_animation_completion_sender(
        &self,
        sender: gpui::platform::frame::SceneAnimationCompletionSender,
    ) {
        self.0
            .state
            .borrow_mut()
            .callbacks
            .presentation_animation_completed = Some(sender);
    }

    fn present_active_frame(
        &self,
        now: Instant,
        timing: Option<gpui::platform::frame::ActivePresentationTiming>,
    ) -> Result<Option<gpui::platform::frame::ActivePresentationFrame>> {
        if !matches!(self.current_visibility(), WindowVisibility::Visible) {
            return Ok(None);
        }

        if self.0.pending_renderer_size.get().is_some()
            && !self.recover_stale_pending_renderer_resize()
        {
            return Ok(None);
        }

        // A retained tick still describes the last committed layout. Leave the new
        // drawable size pending until submit_render_packet supplies its matching
        // scene. Submitting an old-size tick can also trigger Vulkan OUT_OF_DATE
        // recovery before that commit and recreate the swapchain twice.

        // Release the pending slot before submission can re-enter its state queries.
        let pending_scene = self.0.pending_scene.borrow_mut().take();
        if let Some(mut scene) = pending_scene {
            scene.prepare_for_native_frame(now);
            let result = if scene.framebuffer_only {
                PlatformWindow::present_framebuffer_only(self, scene.packet)
            } else {
                PlatformWindow::draw(self, scene.packet)
            };
            return match result {
                PlatformFrameResult::Submitted | PlatformFrameResult::Queued => {
                    Ok(Some(gpui::platform::frame::ActivePresentationFrame {
                        continues: self.has_active_presentation_animations(),
                        completed_animations: smallvec::SmallVec::new(),
                    }))
                }
                PlatformFrameResult::Deferred => Ok(None),
            };
        }

        let mut renderer_state = self.0.renderer.borrow_mut();
        let WindowsRendererState::Ready(renderer) = &mut *renderer_state else {
            return Ok(None);
        };
        renderer.present_active_frame(now, timing)
    }

    fn supports_deferred_scroll(&self) -> bool { true }

    fn owns_scene_animations(&self) -> bool {
        // The GPU owner retains queued/deferred timelines even when presentation is
        // waiting for frame readiness. UI sampling must not take over in that gap.
        true
    }

    fn has_active_presentation_animations(&self) -> bool {
        if self.0.pending_scene.borrow().is_some() {
            return true;
        }
        let renderer_state = self.0.renderer.borrow();
        let WindowsRendererState::Ready(renderer) = &*renderer_state else {
            return false;
        };
        renderer.has_active_presentation_animations()
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.0.state.borrow_mut().callbacks.input = Some(callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.state.borrow_mut().callbacks.active_status_change = Some(callback);
    }

    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        let visibility = self.current_visibility();
        let mut state = self.0.state.borrow_mut();
        state.last_visibility.set(Some(visibility));
        state.callbacks.visibility_change = Some(callback);
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.state.borrow_mut().callbacks.hovered_status_change = Some(callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.0.state.borrow_mut().callbacks.resize = Some(callback);
    }

    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.0.state.borrow_mut().callbacks.moved = Some(callback);
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.0.state.borrow_mut().callbacks.should_close = Some(callback);
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.0.state.borrow_mut().callbacks.close = Some(callback);
    }

    fn on_hit_test_window_control(&self, callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
        self.0.state.borrow_mut().callbacks.hit_test_window_control = Some(callback);
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.state.borrow_mut().callbacks.appearance_changed = Some(callback);
    }

    fn draw(&self, packet: PresentationPacket) -> PlatformFrameResult {
        self.submit_render_packet(packet, false)
    }

    fn present_framebuffer_only(&self, packet: PresentationPacket) -> PlatformFrameResult {
        if !self.is_content_ready()
            && matches!(*self.0.renderer.borrow(), WindowsRendererState::Ready(_))
        {
            // A retained UI scene can seed the first full draw only while it still
            // describes the current HWND geometry. Refresh DPI and size first.
            self.sync_current_native_size();
            if packet.layout_epoch() == self.0.size_epoch.get()
                && self.native_client_extent().is_some_and(|extent| {
                    extent.width != 0
                        && extent.height != 0
                        && packet.layout_extent() == Some((extent.width, extent.height))
                })
            {
                return self.submit_render_packet(packet, false);
            }
            self.request_first_presentable_frame(false);
            return PlatformFrameResult::Deferred;
        }
        self.submit_render_packet(packet, true)
    }
    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.0.renderer_atlas.platform_atlas()
    }

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        let renderer = self.0.renderer.borrow();
        let WindowsRendererState::Ready(renderer) = &*renderer else {
            return None;
        };
        Some(renderer.gpu_specs())
    }

    fn trim_gpui_memory(&self, level: GpuiMemoryTrimLevel) {
        let mut renderer = self.0.renderer.borrow_mut();
        let WindowsRendererState::Ready(renderer) = &mut *renderer else {
            return;
        };
        renderer.trim_gpui_memory(level);
    }

    fn tracks_ime_geometry(&self) -> bool {
        true
    }

    fn clear_ime_position(&self) {
        self.0.ime_cursor_area.set(None);
    }

    fn update_ime_position(&self, bounds: Bounds<Pixels>) {
        let area = ImeCursorArea::from_bounds(
            bounds,
            self.0.committed_scale_factor.get(),
            self.0.committed_logical_size.get(),
        );
        if self.0.ime_cursor_area.replace(area) != area {
            self.resend_ime_position();
        }
    }

    fn map_window(&mut self) -> anyhow::Result<()> {
        self.update_presentation_state(WindowsWindowPresentationState::map);
        self.request_frame(PlatformFrameRequest::ui_commit_and_presentation());
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ClickState {
    button: MouseButton,
    last_click: Instant,
    last_position: Point<DevicePixels>,
    double_click_spatial_tolerance_width: i32,
    double_click_spatial_tolerance_height: i32,
    double_click_interval: Duration,
    pub(crate) current_count: usize,
}

impl ClickState {
    pub fn new() -> Self {
        ClickState {
            button: MouseButton::Left,
            last_click: Instant::now(),
            last_position: Point::default(),
            double_click_spatial_tolerance_width: 6,
            double_click_spatial_tolerance_height: 6,
            double_click_interval: Duration::from_millis(500),
            current_count: 0,
        }
    }

    /// update self and return the needed click count
    pub fn update(&mut self, button: MouseButton, new_position: Point<DevicePixels>) -> usize {
        if self.button == button && self.is_double_click(new_position) {
            self.current_count += 1;
        } else {
            self.current_count = 1;
        }
        self.last_click = Instant::now();
        self.last_position = new_position;
        self.button = button;

        self.current_count
    }

    #[inline]
    fn is_double_click(&self, new_position: Point<DevicePixels>) -> bool {
        let diff = self.last_position - new_position;

        self.last_click.elapsed() < self.double_click_interval
            && diff.x.0.abs() <= self.double_click_spatial_tolerance_width
            && diff.y.0.abs() <= self.double_click_spatial_tolerance_height
    }
}

#[cfg(test)]
mod tests {
    use super::rotate_modal_window_dispatch;

    #[test]
    fn native_mouse_message_coordinates_and_scope_are_exact() {
        use super::*;
        use ::winit::event::{ElementState, MouseButton as WinitButton};
        let button = NativeMouseKind::Button(WinitButton::Left, ElementState::Pressed);
        let wheel = NativeMouseKind::Wheel(-0.25, 0.0);
        assert!(NativeMouseKind::from_message(WM_MOUSEHWHEEL, WPARAM(30 << 16)) == Some(wheel));
        assert!(NativeMouseKind::from_message(WM_MOUSEWHEEL, WPARAM(((-15i16 as u16) as usize) << 16)) == Some(NativeMouseKind::Wheel(0.0, -0.125)));
        let coordinates = native_mouse_point(LPARAM(((-18i16 as u16) as isize) | (((-11i16 as u16) as isize) << 16)));
        assert_eq!((coordinates.x, coordinates.y), (-18, -11));
        let state = NativeMousePosition::default();
        {
            let _first = state.enter(button, Some(coordinates));
            assert!(state.take(wheel, 1.5).is_none());
            assert_eq!(state.take(button, 1.5), Some(point(px(-12.), px(-11. / 1.5))));
            assert!(state.take(button, 1.5).is_none());
        }
        assert!(state.take(button, 1.5).is_none());
        {
            let _outer = state.enter(button, Some(coordinates));
            {
                let _nested = state.enter(button, Some(POINT { x: 40, y: 50 }));
                assert!(state.take(button, 1.5).is_none());
            }
            assert!(state.take(button, 1.5).is_none());
        }
        {
            let _next = state.enter(wheel, Some(POINT { x: 40, y: 50 }));
            assert_eq!(state.take(wheel, 2.), Some(point(px(20.), px(25.))));
        }
    }

    #[test]
    fn stale_pending_resize_retargets_only_to_a_committed_native_size() {
        use super::stale_pending_resize_recovery;

        assert_eq!(
            stale_pending_resize_recovery(
                Some((9, (100, 100))),
                8,
                Some((100, 100)),
                Some((100, 100)),
                false,
            ),
            Some((100, 100, 8))
        );
        // Matching generation/extent is not stale; the normal apply path owns it.
        assert_eq!(
            stale_pending_resize_recovery(
                Some((8, (100, 100))),
                8,
                Some((100, 100)),
                Some((100, 100)),
                false,
            ),
            None
        );
        // A committed Scene that does not cover the native client needs a new UI draw.
        assert_eq!(
            stale_pending_resize_recovery(
                Some((8, (120, 120))),
                8,
                Some((120, 120)),
                Some((100, 100)),
                false,
            ),
            None
        );
        // Never retarget while a UI commit can still produce the matching Scene.
        assert_eq!(
            stale_pending_resize_recovery(
                Some((9, (100, 100))),
                8,
                Some((100, 100)),
                Some((100, 100)),
                true,
            ),
            None
        );
        assert_eq!(
            stale_pending_resize_recovery(None, 8, Some((100, 100)), Some((100, 100)), false),
            None
        );
    }

    #[test]
    fn native_dpi_is_authoritative_over_queued_event_scale() {
        assert_eq!(super::resolved_scale_factor(120, 1.0), 1.25);
        assert_eq!(super::resolved_scale_factor(96, 1.5), 1.0);
        assert_eq!(super::resolved_scale_factor(0, 1.25), 1.25);
        assert_eq!(super::resolved_scale_factor(0, f32::NAN), 1.0);
    }

    #[test]
    fn modal_dispatch_rotates_main_and_child_windows_without_starvation() {
        let mut windows = [10, 20, 30];
        rotate_modal_window_dispatch(&mut windows, 0, None);
        assert_eq!(windows, [10, 20, 30]);
        windows = [10, 20, 30];
        rotate_modal_window_dispatch(&mut windows, 1, None);
        assert_eq!(windows, [20, 30, 10]);
        windows = [10, 20, 30];
        rotate_modal_window_dispatch(&mut windows, 2, None);
        assert_eq!(windows, [30, 10, 20]);
        let mut none: [u8; 0] = [];
        rotate_modal_window_dispatch(&mut none, usize::MAX, None);
    }

    #[test]
    fn modal_resize_precedes_slow_peers_without_skipping_them() {
        for index in 0..3 {
            let original = [10, 20, 30];
            let peers: Vec<_> = original
                .iter()
                .copied()
                .filter(|id| *id != original[index])
                .collect();
            for cursor in 0..4 {
                let mut windows = original;
                rotate_modal_window_dispatch(&mut windows, cursor, Some(index));
                assert_eq!(windows[0], original[index]);
                assert_eq!(windows[1], peers[cursor % 2]);
                assert_eq!(windows[2], peers[(cursor + 1) % 2]);
            }
        }
        let mut only = [10];
        rotate_modal_window_dispatch(&mut only, usize::MAX, Some(0));
        assert_eq!(only, [10]);
    }

    #[test]
    fn native_material_requests_use_distinct_dwm_backdrops() {
        use super::system_backdrop;
        use windows::Win32::Graphics::Dwm::{
            DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TABBEDWINDOW, DWMSBT_TRANSIENTWINDOW,
        };
        assert_eq!(
            system_backdrop(WindowBackgroundAppearance::Opaque),
            DWMSBT_NONE
        );
        assert_eq!(
            system_backdrop(WindowBackgroundAppearance::Transparent),
            DWMSBT_NONE
        );
        assert_eq!(
            system_backdrop(WindowBackgroundAppearance::Blurred),
            DWMSBT_TRANSIENTWINDOW
        );
        assert_eq!(
            system_backdrop(WindowBackgroundAppearance::Mica),
            DWMSBT_MAINWINDOW
        );
        assert_eq!(
            system_backdrop(WindowBackgroundAppearance::MicaAlt),
            DWMSBT_TABBEDWINDOW
        );
    }
    use super::{
        ClickState, NativeWindowVisibilityAction, SIZE_MOVE_LOOP_TIMER_ID, SizeMoveLoopAction,
        WindowsWindowPresentationState, merge_frame_request, modal_size_move_watchdog_period,
        renderer_backend_candidates, should_use_native_decorations,
        should_use_no_redirection_bitmap, size_move_loop_action,
    };
    use gpui::{
        DevicePixels, MouseButton, PlatformFrameRequest, RendererBackend, RendererFallback,
        RendererOptions, TitlebarOptions, WindowBackgroundAppearance, WindowCornerPreference,
        WindowKind, WindowParams, point,
    };
    use std::time::Duration;
    use windows::Win32::UI::WindowsAndMessaging::{
        USER_TIMER_MINIMUM, WM_ENTERSIZEMOVE, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_NCDESTROY,
        WM_SIZE, WM_TIMER, WM_WINDOWPOSCHANGED,
    };

    #[test]
    fn ime_cursor_area_uses_client_pixels_once_at_multiple_dpi_scales() {
        use super::{ImeCursorArea, PhysicalPosition, PhysicalSize};
        use gpui::{Bounds, px, size};
        let client = size(px(1069.), px(660.));
        let caret = Bounds::new(point(px(76.), px(180.)), size(px(0.), px(20.)));
        for (scale, x, y, height) in [
            (1., 76, 180, 20), (1.25, 95, 225, 25),
            (1.5, 114, 270, 30), (2., 152, 360, 40),
        ] {
            let actual = ImeCursorArea::from_bounds(caret, scale, client).unwrap();
            assert_eq!(actual.origin, PhysicalPosition::new(x, y));
            assert_eq!(actual.extent, PhysicalSize::new(1, height));
        }
    }

    #[test]
    fn ime_cursor_area_is_bounded_when_scrolled_or_window_is_too_small() {
        use super::{ImeCursorArea, PhysicalPosition, PhysicalSize};
        use gpui::{Bounds, px, size};
        let client = size(px(50.), px(30.));
        let caret = Bounds::new(point(px(49.8), px(-4.)), size(px(0.), px(13.)));
        let actual = ImeCursorArea::from_bounds(caret, 2., client).unwrap();
        assert_eq!(actual.origin, PhysicalPosition::new(99, 0));
        assert_eq!(actual.extent, PhysicalSize::new(1, 18));
        assert!(ImeCursorArea::from_bounds(caret, 1., size(px(0.), px(30.))).is_none());
        assert!(ImeCursorArea::from_bounds(caret, f32::NAN, client).is_none());
    }

    #[test]
    fn gpu_report_mailbox_coalesces_status_without_losing_first_present() {
        use super::GpuReportMailbox;
        use gpui::platform::render_owner::RenderOwnerFrame;
        use std::time::Instant;

        let mut mailbox = GpuReportMailbox::default();
        let ready_at = Instant::now();
        assert!(mailbox.push(RenderOwnerFrame {
            submitted: true,
            pending: true,
            waiting_for_frame_ready: true,
            failed: false,
            ready_enqueued_at: Some(ready_at),
            completed_animations: smallvec::SmallVec::new(),
        }));
        // The GPU can complete multiple frames while the Win32 outer user-event
        // loop is suspended. Status remains one slot, not an unbounded event queue.
        assert!(!mailbox.push(RenderOwnerFrame {
            submitted: false,
            pending: false,
            waiting_for_frame_ready: false,
            failed: true,
            ready_enqueued_at: None,
            completed_animations: smallvec::SmallVec::new(),
        }));
        let report = mailbox.take().expect("coalesced GPU report");
        assert!(report.submitted, "first-frame visibility must be preserved");
        assert!(!report.pending, "latest continuation state wins");
        assert!(
            !report.waiting_for_frame_ready,
            "latest readiness state wins"
        );
        assert!(report.failed, "a GPU error must not disappear");
        assert_eq!(report.ready_enqueued_at, None, "a failure invalidates the previous credit");
        assert!(mailbox.take().is_none());
    }

    #[test]
    fn gpu_report_mailbox_preserves_a_new_credit_after_a_stale_one() {
        use gpui::platform::render_owner::RenderOwnerFrame;
        let mut mailbox = super::GpuReportMailbox::default();
        let ready_at = std::time::Instant::now();
        let next_ready_at = ready_at + Duration::from_millis(1);
        let credit = |at| RenderOwnerFrame {
            submitted: false,
            pending: false,
            waiting_for_frame_ready: false,
            failed: false,
            ready_enqueued_at: Some(at),
            completed_animations: smallvec::SmallVec::new(),
        };
        assert!(mailbox.push(credit(ready_at)));
        assert!(!mailbox.push(credit(next_ready_at)));
        let report = mailbox.take().expect("coalesced credit");
        assert_eq!(report.ready_enqueued_at, Some(next_ready_at));
    }

    #[test]
    fn scene_layout_extent_must_match_current_hwnd_client() {
        use super::native_extent_matches_layout;
        use ::winit::dpi::PhysicalSize;

        let current = PhysicalSize::new(1400, 900);
        assert!(native_extent_matches_layout(Some((1400, 900)), current));
        assert!(!native_extent_matches_layout(Some((1200, 900)), current));
        assert!(!native_extent_matches_layout(Some((1400, 800)), current));
        assert!(native_extent_matches_layout(None, current));
        assert!(native_extent_matches_layout(
            Some((1400, 900)),
            PhysicalSize::new(0, 0),
        ));
    }

    #[test]
    fn test_double_click_interval() {
        let mut state = ClickState::new();
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(0))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Right, point(DevicePixels(0), DevicePixels(0))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(0))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(0))),
            2
        );
        state.last_click -= Duration::from_millis(700);
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(0))),
            1
        );
    }

    #[test]
    fn test_double_click_spatial_tolerance() {
        let mut state = ClickState::new();
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(-3), DevicePixels(0))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Left, point(DevicePixels(0), DevicePixels(3))),
            2
        );
        assert_eq!(
            state.update(MouseButton::Right, point(DevicePixels(3), DevicePixels(2))),
            1
        );
        assert_eq!(
            state.update(MouseButton::Right, point(DevicePixels(10), DevicePixels(0))),
            1
        );
    }

    #[test]
    fn transparent_titlebar_disables_native_decorations() {
        let params = WindowParams {
            bounds: Default::default(),
            titlebar: Some(TitlebarOptions {
                title: None,
                appears_transparent: true,
                traffic_light_position: None,
                transparent_caption_height: None,
            }),
            window_icons: std::sync::Arc::from([]),
            kind: WindowKind::Normal,
            is_movable: true,
            is_resizable: true,
            is_minimizable: true,
            focus: true,
            show: true,
            display_id: None,
            window_background: WindowBackgroundAppearance::Transparent,
            initial_background: None,
            window_min_size: None,
            window_corner_preference: WindowCornerPreference::SystemDefault,
        };

        assert!(!should_use_native_decorations(&params));
    }

    #[test]
    fn no_redirection_bitmap_is_enabled_only_for_resolved_dx12_transparent_windows() {
        assert!(should_use_no_redirection_bitmap(
            false,
            true,
            RendererBackend::NovaDx12,
        ));
        assert!(!should_use_no_redirection_bitmap(
            true,
            true,
            RendererBackend::NovaDx12,
        ));
        assert!(!should_use_no_redirection_bitmap(
            false,
            false,
            RendererBackend::NovaDx12,
        ));
        assert!(!should_use_no_redirection_bitmap(
            false,
            true,
            RendererBackend::NovaVulkan,
        ));
    }

    #[test]
    fn os_redraw_does_not_race_healthy_dwm_vsync() {
        use super::{UNPACED_FRAME_WATCHDOG_INTERVAL, allow_unpaced_native_frame};
        use std::time::Instant;

        let now = Instant::now();
        let fresh_native = now - Duration::from_millis(4);
        assert!(!allow_unpaced_native_frame(
            true,
            now,
            Some(fresh_native),
            None
        ));
        assert!(!allow_unpaced_native_frame(
            true,
            now,
            Some(now - Duration::from_millis(32)),
            None,
        ));
        assert!(allow_unpaced_native_frame(
            true,
            now,
            Some(now - UNPACED_FRAME_WATCHDOG_INTERVAL),
            None,
        ));
        assert!(allow_unpaced_native_frame(
            false,
            now,
            Some(fresh_native),
            None
        ));
    }

    #[test]
    fn native_resize_does_not_bypass_healthy_dwm_vsync_coalescing() {
        use super::allow_unpaced_native_frame;
        use std::time::Instant;

        let now = Instant::now();
        let fresh_native = now - Duration::from_millis(4);
        // A pending WM_SIZE no longer makes a modal UI wake a second clock.
        assert!(!allow_unpaced_native_frame(
            true,
            now,
            Some(fresh_native),
            None,
        ));
    }

    #[test]
    fn stalled_dwm_path_limits_unpaced_frames_to_watchdog_cadence() {
        use super::allow_unpaced_native_frame;
        use std::time::Instant;

        let now = Instant::now();
        assert!(allow_unpaced_native_frame(true, now, None, None));
        assert!(!allow_unpaced_native_frame(true, now, None, Some(now)));
        assert!(!allow_unpaced_native_frame(
            true,
            now + Duration::from_millis(32),
            None,
            Some(now),
        ));
        assert!(allow_unpaced_native_frame(
            true,
            now + Duration::from_millis(33),
            None,
            Some(now),
        ));
        assert!(allow_unpaced_native_frame(false, now, None, Some(now)));
    }

    #[test]
    fn inline_resize_commit_requires_an_uncommitted_geometry_generation() {
        use super::inline_resize_commit_required;

        // A held WM_ENTERSIZEMOVE gesture with already-matched Scene geometry
        // must NOT synchronously invoke unrelated UI StateNotify work.
        assert!(!inline_resize_commit_required(
            true, true, false, false, false, 12, 12
        ));
        assert!(!inline_resize_commit_required(
            true, false, false, false, false, 12, 12
        ));

        // A newly queued Win32 size or a size newer than the committed Scene
        // must still use the prompt geometry path while live resizing.
        assert!(inline_resize_commit_required(
            true, true, false, true, false, 13, 12
        ));
        assert!(inline_resize_commit_required(
            true, true, false, false, true, 13, 12
        ));
        assert!(inline_resize_commit_required(
            true, true, false, false, false, 13, 12
        ));

        // The renderer may still have to consume the resize even if the native
        // gesture ended before the corresponding UI Scene was published.
        assert!(inline_resize_commit_required(
            true, false, true, false, false, 13, 13
        ));

        // Presentation-only animation frames must never invoke the UI callback.
        assert!(!inline_resize_commit_required(
            false, true, true, true, true, 13, 12
        ));
    }

    #[test]
    fn native_resize_prioritizes_latest_geometry_over_animation_only_presents() {
        use super::{native_resize_needs_matching_scene, should_attempt_animation_present};
        assert!(should_attempt_animation_present(true, false, false));
        assert!(!should_attempt_animation_present(true, true, false));
        assert!(!should_attempt_animation_present(true, false, true));
        assert!(!should_attempt_animation_present(true, true, true));
        assert!(!should_attempt_animation_present(false, false, false));

        // WM_SIZE enqueued but the Resize callback has not run yet.
        assert!(native_resize_needs_matching_scene(true, false, 8, 8));
        // Reentrant WM_SIZE could not access the native window state.
        assert!(native_resize_needs_matching_scene(false, true, 8, 8));
        // The native client has advanced but GPUI still owns an older Scene.
        assert!(native_resize_needs_matching_scene(false, false, 9, 8));
    }

    #[test]
    fn held_native_resize_allows_animation_after_geometry_settles() {
        use super::{native_resize_needs_matching_scene, should_attempt_animation_present};

        // The Win32 modal size/move gesture remains held, but a matching UI
        // Scene has reached the committed geometry epoch: animations must
        // continue without waiting for WM_EXITSIZEMOVE.
        let modal_resize_still_held = true;
        assert!(modal_resize_still_held);
        let blocked = native_resize_needs_matching_scene(false, false, 9, 9);
        assert!(!blocked);
        assert!(should_attempt_animation_present(true, blocked, false));
        // A later WM_SIZE must immediately close the presentation gate again.
        assert!(!should_attempt_animation_present(
            true,
            native_resize_needs_matching_scene(true, false, 10, 9),
            false,
        ));
    }

    #[test]
    fn native_size_move_messages_drive_one_timer_and_a_final_flush() {
        assert_eq!(modal_size_move_watchdog_period(true), 33);
        assert_eq!(modal_size_move_watchdog_period(false), USER_TIMER_MINIMUM);
        assert_eq!(
            size_move_loop_action(WM_ENTERSIZEMOVE, 0),
            SizeMoveLoopAction::Start
        );
        assert_eq!(
            size_move_loop_action(WM_TIMER, SIZE_MOVE_LOOP_TIMER_ID),
            SizeMoveLoopAction::Tick
        );
        assert_eq!(
            size_move_loop_action(WM_TIMER, SIZE_MOVE_LOOP_TIMER_ID + 1),
            SizeMoveLoopAction::Forward
        );
        assert_eq!(
            size_move_loop_action(crate::vsync::WM_MODAL_VSYNC, 0),
            SizeMoveLoopAction::VSync
        );
        assert_eq!(
            size_move_loop_action(crate::vsync::WM_MODAL_UI_TASKS, 0),
            SizeMoveLoopAction::UiTasks
        );
        assert_eq!(
            size_move_loop_action(WM_EXITSIZEMOVE, 0),
            SizeMoveLoopAction::Finish
        );
        assert_eq!(
            size_move_loop_action(WM_SIZE, 0),
            SizeMoveLoopAction::SyncExtent
        );
        assert_eq!(
            size_move_loop_action(WM_WINDOWPOSCHANGED, 0),
            SizeMoveLoopAction::SyncExtent
        );
        assert_eq!(
            size_move_loop_action(WM_ERASEBKGND, 0),
            SizeMoveLoopAction::SuppressErase
        );
        assert_eq!(
            size_move_loop_action(WM_NCDESTROY, 0),
            SizeMoveLoopAction::Destroy
        );
    }

    #[test]
    fn disabled_dx12_fallback_has_one_candidate() {
        let options = RendererOptions {
            fallback: RendererFallback::Disabled,
            ..RendererOptions::with_backend(RendererBackend::NovaDx12)
        };

        assert_eq!(
            renderer_backend_candidates(&options, RendererBackend::NovaDx12, false),
            vec![RendererBackend::NovaDx12]
        );
    }

    #[test]
    fn explicit_dx12_transparent_renderer_candidates_try_vulkan_when_available() {
        let options = RendererOptions::with_backend(RendererBackend::NovaDx12);
        let candidates = renderer_backend_candidates(&options, RendererBackend::NovaDx12, true);

        assert_eq!(candidates.first().copied(), Some(RendererBackend::NovaDx12));
        assert_eq!(
            candidates.contains(&RendererBackend::NovaVulkan),
            RendererBackend::available_backends().contains(&RendererBackend::NovaVulkan),
        );
    }

    #[test]
    fn explicit_vulkan_transparent_renderer_candidates_try_dx12_when_available() {
        let options = RendererOptions::with_backend(RendererBackend::NovaVulkan);
        let candidates = renderer_backend_candidates(&options, RendererBackend::NovaVulkan, true);

        assert_eq!(
            candidates.first().copied(),
            Some(RendererBackend::NovaVulkan)
        );
        assert_eq!(
            candidates.contains(&RendererBackend::NovaDx12),
            RendererBackend::available_backends().contains(&RendererBackend::NovaDx12),
        );
    }

    #[test]
    fn explicit_adapter_does_not_fallback_to_another_backend() {
        let options = RendererOptions {
            adapter_name: Some("AMD Radeon 780M".to_string()),
            ..RendererOptions::with_backend(RendererBackend::NovaVulkan)
        };

        assert_eq!(
            renderer_backend_candidates(&options, RendererBackend::NovaVulkan, true),
            vec![RendererBackend::NovaVulkan]
        );
    }

    #[test]
    fn auto_renderer_candidates_try_vulkan_after_dx12_when_available() {
        let options = RendererOptions::with_backend(RendererBackend::Auto);
        let candidates = renderer_backend_candidates(&options, RendererBackend::NovaDx12, true);

        assert_eq!(candidates.first().copied(), Some(RendererBackend::NovaDx12));
        assert_eq!(
            candidates.contains(&RendererBackend::NovaVulkan),
            RendererBackend::available_backends().contains(&RendererBackend::NovaVulkan),
        );
    }

    #[test]
    fn default_pending_request_is_empty() {
        assert_eq!(
            PlatformFrameRequest::default(),
            PlatformFrameRequest::default()
        );
    }

    #[test]
    fn pending_request_merges_ui_commit_and_presentation() {
        let first = PlatformFrameRequest::presentation();
        let second = PlatformFrameRequest::ui_commit();

        let (merged, should_schedule_frame) = merge_frame_request(first, second);

        assert_eq!(merged, PlatformFrameRequest::ui_commit_and_presentation());
        assert!(!should_schedule_frame);
    }

    #[test]
    fn resize_refresh_request_adds_ui_commit_when_presentation_is_pending() {
        let pending = PlatformFrameRequest::presentation();
        let resize_refresh = PlatformFrameRequest::ui_commit();

        let (merged, should_schedule_frame) = merge_frame_request(pending, resize_refresh);

        assert_eq!(merged, PlatformFrameRequest::ui_commit_and_presentation());
        assert!(!should_schedule_frame);
    }

    #[test]
    fn first_pending_request_requests_redraw() {
        let (merged, should_request_redraw) = merge_frame_request(
            PlatformFrameRequest::default(),
            PlatformFrameRequest::ui_commit(),
        );

        assert_eq!(merged, PlatformFrameRequest::ui_commit());
        assert!(should_request_redraw);
    }

    #[test]
    fn watchdog_retry_does_not_discard_newer_native_frame_flags() {
        let timed_out = PlatformFrameRequest::ui_commit();
        let merged_native = timed_out.merge(PlatformFrameRequest::presentation());

        // A new native frame may already be waiting when the UI watchdog fires.
        // It must remain in the latest-wins slot; the retry path explicitly
        // wakes the scheduler instead of clearing these flags.
        let (pending, requires_explicit_native_wake) =
            merge_frame_request(merged_native, timed_out);
        assert_eq!(pending, PlatformFrameRequest::ui_commit_and_presentation());
        assert!(!requires_explicit_native_wake);
    }

    #[test]
    fn mapped_window_waits_for_first_presented_frame() {
        let mut state = WindowsWindowPresentationState::new(true, true);

        assert_eq!(state.map(), NativeWindowVisibilityAction::None);
        assert!(!state.native_visible);
    }

    #[test]
    fn bootstrap_background_reveals_before_first_frame() {
        let mut state = WindowsWindowPresentationState::new(true, true);
        assert_eq!(state.background_ready(), NativeWindowVisibilityAction::None);
        assert_eq!(
            state.map(),
            NativeWindowVisibilityAction::Show { focus: true }
        );
        assert!(!state.first_frame_presented);
        assert_eq!(
            state.first_frame_presented(),
            NativeWindowVisibilityAction::None
        );
    }

    #[test]
    fn hidden_bootstrap_stays_hidden_and_can_be_shown_then_hidden() {
        let mut state = WindowsWindowPresentationState::new(false, false);
        state.background_ready();
        assert_eq!(state.map(), NativeWindowVisibilityAction::None);
        assert_eq!(
            state.request_show(),
            NativeWindowVisibilityAction::Show { focus: false }
        );
        assert_eq!(state.request_hide(), NativeWindowVisibilityAction::Hide);
        assert_eq!(
            state.first_frame_presented(),
            NativeWindowVisibilityAction::None
        );
    }

    #[test]
    fn revoked_background_restores_first_frame_visibility_barrier() {
        let mut state = WindowsWindowPresentationState::new(true, true);
        state.background_ready();
        assert_eq!(
            state.map(),
            NativeWindowVisibilityAction::Show { focus: true }
        );
        assert_eq!(
            state.revoke_background(),
            NativeWindowVisibilityAction::Hide
        );
        assert_eq!(state.request_show(), NativeWindowVisibilityAction::None);
        assert_eq!(
            state.first_frame_presented(),
            NativeWindowVisibilityAction::Show { focus: false }
        );
    }

    #[test]
    fn first_presented_frame_reveals_and_focuses_requested_window() {
        let mut state = WindowsWindowPresentationState::new(true, true);
        assert_eq!(state.map(), NativeWindowVisibilityAction::None);

        assert_eq!(
            state.first_frame_presented(),
            NativeWindowVisibilityAction::Show { focus: true }
        );
        assert!(state.native_visible);
        assert!(!state.focus_requested);
    }

    #[test]
    fn hidden_window_stays_hidden_after_first_presented_frame() {
        let mut state = WindowsWindowPresentationState::new(false, false);
        assert_eq!(state.map(), NativeWindowVisibilityAction::None);

        assert_eq!(
            state.first_frame_presented(),
            NativeWindowVisibilityAction::None
        );
        assert!(!state.native_visible);
    }

    #[test]
    fn pre_rendered_hidden_window_reveals_immediately_when_shown() {
        let mut state = WindowsWindowPresentationState::new(false, false);
        assert_eq!(state.map(), NativeWindowVisibilityAction::None);
        assert_eq!(
            state.first_frame_presented(),
            NativeWindowVisibilityAction::None
        );

        assert_eq!(
            state.request_show(),
            NativeWindowVisibilityAction::Show { focus: false }
        );
    }

    #[test]
    fn activation_before_first_frame_defers_focus_until_reveal() {
        let mut state = WindowsWindowPresentationState::new(false, false);
        assert_eq!(state.map(), NativeWindowVisibilityAction::None);
        assert_eq!(
            state.request_activation(),
            NativeWindowVisibilityAction::None
        );

        assert_eq!(
            state.first_frame_presented(),
            NativeWindowVisibilityAction::Show { focus: true }
        );
    }
}
