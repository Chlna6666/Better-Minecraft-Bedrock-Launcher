use crate::ui::animation::ease_out_cubic;
use crate::ui::components::icon::themed_icon;
use crate::ui::theme::ThemeColors;
use gpui::AnimationExt as _;
use gpui::*;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

// Deferred popup menus use GPUI's default priority. Window notifications are
// the final foreground surface, even above a deferred popup inside a modal.
const TOAST_LAYER_PRIORITY: usize = 100;

pub(crate) fn top_layer(content: impl IntoElement) -> AnyElement {
    deferred(content)
        .with_priority(TOAST_LAYER_PRIORITY)
        .into_any_element()
}

const MAX_TOASTS: usize = 3;
const DEFAULT_DURATION: Duration = Duration::from_secs(3);
const ERROR_DURATION: Duration = Duration::from_secs(30);
const PENDING_DURATION: Duration = Duration::from_secs(60);
const FADE_IN: Duration = Duration::from_millis(180);
const FADE_OUT: Duration = Duration::from_millis(135);
const GAP: f32 = 8.;
const ICON: f32 = 17.;
const CLOSE: f32 = 26.;
const TEXT_SIZE: f32 = 13.;
const LINE_HEIGHT: f32 = 18.;
const DETAILS_HEIGHT: f32 = 19.;
const MAX_LINES: usize = 3;
const MAX_WIDTH: f32 = 420.;
const LEADING: f32 = 14.;
const TRAILING: f32 = 8.;
const CHROME_WIDTH: f32 = LEADING + ICON + GAP + GAP + CLOSE + TRAILING;

fn slide_translation(direction: ToastSlideDirection, distance: f32) -> Point<Pixels> {
    match direction {
        ToastSlideDirection::FromTop => point(px(0.), px(-distance)),
        ToastSlideDirection::FromBottom => point(px(0.), px(distance)),
        ToastSlideDirection::FromLeft => point(px(-distance), px(0.)),
        ToastSlideDirection::FromRight => point(px(distance), px(0.)),
    }
}

/// One timeline for the card, its glyphs and the space it occupies in the stack.
#[derive(Debug, Clone, Copy)]
struct Motion {
    opacity: f32,
    travel: f32,
    occupancy: f32,
    animating: bool,
}

impl Motion {
    fn sample(item: &ToastItem, now: Instant, reduced: bool) -> Self {
        let fade = item.fade_from();
        if reduced {
            let visible = if fade.is_some_and(|time| now >= time) {
                0.
            } else {
                1.
            };
            return Self {
                opacity: visible,
                travel: 0.,
                occupancy: visible,
                animating: false,
            };
        }
        // Dismissing during entry must start at the actual presentation value,
        // not briefly brighten a partially shown toast or make it jump.
        let entry_time = fade.map_or(now, |at| at.min(now));
        let enter = ease_out_cubic(
            (entry_time
                .saturating_duration_since(item.entered_at)
                .as_secs_f32()
                / FADE_IN.as_secs_f32())
            .min(1.),
        );
        let exit = fade.filter(|at| now >= *at).map_or(0., |at| {
            ease_out_cubic((now.duration_since(at).as_secs_f32() / FADE_OUT.as_secs_f32()).min(1.))
        });
        Self {
            opacity: enter * (1. - exit),
            travel: (1. - enter) * 10. * (1. - exit) + exit * 6.,
            // Give a new card room early; reclaim the slot as its ink disappears.
            occupancy: (enter * 1.6).min(1.) * (1. - exit * exit),
            animating: !item.expired(now) && (enter < 1. || fade.is_some_and(|at| now >= at)),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToastPlacement {
    BottomRight,
    BottomLeft,
    TopRight,
    TopLeft,
    TopCenter,
    BottomCenter,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToastStackDirection {
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToastSlideDirection {
    FromTop,
    FromBottom,
    FromLeft,
    FromRight,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToastInsets {
    pub top: Pixels,
    pub right: Pixels,
    pub bottom: Pixels,
    pub left: Pixels,
}

impl ToastInsets {
    pub fn all(value: Pixels) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }

    pub fn with_bottom(mut self, bottom: Pixels) -> Self {
        self.bottom = bottom;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToastOverlayOptions {
    pub placement: ToastPlacement,
    pub stack_direction: ToastStackDirection,
    pub slide_direction: ToastSlideDirection,
    pub insets: ToastInsets,
}

impl ToastOverlayOptions {
    pub fn new(placement: ToastPlacement) -> Self {
        Self {
            placement,
            ..Self::default()
        }
    }

    pub fn with_insets(mut self, insets: ToastInsets) -> Self {
        self.insets = insets;
        self
    }

    pub fn with_bottom_inset(mut self, bottom: Pixels) -> Self {
        self.insets.bottom = bottom;
        self
    }

    pub fn with_stack_direction(mut self, direction: ToastStackDirection) -> Self {
        self.stack_direction = direction;
        self
    }

    pub fn with_slide_direction(mut self, direction: ToastSlideDirection) -> Self {
        self.slide_direction = direction;
        self
    }
}

impl Default for ToastOverlayOptions {
    fn default() -> Self {
        Self {
            placement: ToastPlacement::BottomCenter,
            stack_direction: ToastStackDirection::Up,
            slide_direction: ToastSlideDirection::FromBottom,
            insets: ToastInsets::all(px(16.)).with_bottom(px(28.)),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct ToastId(u64);

#[derive(Clone)]
struct ToastItem {
    id: ToastId,
    target_window: Option<WindowId>,
    kind: ToastKind,
    message: SharedString,
    // A progress update changes the deadline, not the entrance animation.
    entered_at: Instant,
    refreshed_at: Instant,
    duration: Duration,
    pending: bool,
    paused_at: Option<Instant>,
    dismissed_at: Option<Instant>,
    diagnostic_report_id: Option<String>,
}

impl ToastItem {
    fn new(
        id: ToastId,
        target_window: Option<WindowId>,
        kind: ToastKind,
        message: SharedString,
        duration: Duration,
        now: Instant,
    ) -> Self {
        Self {
            id,
            target_window,
            kind,
            message,
            entered_at: now,
            refreshed_at: now,
            duration: if kind == ToastKind::Error {
                duration.max(ERROR_DURATION)
            } else {
                duration
            },
            pending: false,
            paused_at: None,
            dismissed_at: None,
            diagnostic_report_id: None,
        }
    }

    fn fade_from(&self) -> Option<Instant> {
        self.dismissed_at.or_else(|| {
            self.paused_at
                .is_none()
                .then(|| self.refreshed_at.checked_add(self.duration))
                .flatten()
        })
    }

    fn active(&self, now: Instant) -> bool {
        self.fade_from().is_none_or(|fade| now < fade)
    }

    fn expired(&self, now: Instant) -> bool {
        self.fade_from()
            .is_some_and(|fade| now.saturating_duration_since(fade) >= FADE_OUT)
    }

    fn dismiss(&mut self, now: Instant) {
        if self.active(now) {
            self.dismissed_at = Some(now);
            self.paused_at = None;
        }
    }

    fn hover(&mut self, over: bool, now: Instant) {
        if !self.active(now) {
            return;
        }
        if over {
            self.paused_at.get_or_insert(now);
        } else if let Some(start) = self.paused_at.take() {
            self.refreshed_at += now.saturating_duration_since(start);
        }
    }

    fn refresh(&mut self, now: Instant) {
        self.refreshed_at = now;
        if self.paused_at.is_some() {
            self.paused_at = Some(now);
        }
    }
}

pub struct ToastState {
    next_id: u64,
    items: VecDeque<ToastItem>,
    breadcrumb: Option<ToastItem>,
    options: ToastOverlayOptions,
}

impl Default for ToastState {
    fn default() -> Self {
        Self {
            next_id: 1,
            items: VecDeque::new(),
            breadcrumb: None,
            options: ToastOverlayOptions::default(),
        }
    }
}

impl Global for ToastState {}

impl ToastState {
    fn allocate_id(&mut self) -> ToastId {
        let id = ToastId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn push(
        &mut self,
        target_window: Option<WindowId>,
        kind: ToastKind,
        message: SharedString,
        duration: Duration,
        now: Instant,
    ) -> ToastId {
        if message.trim().is_empty() {
            return ToastId(0);
        }
        // Repeated feedback is one piece of information. Never share an id
        // between unresolved tasks, even if they use the same status label.
        if duration == DEFAULT_DURATION
            && let Some(item) = self.items.iter_mut().rev().find(|item| {
                !item.pending
                    && item.active(now)
                    && item.target_window == target_window
                    && item.kind == kind
                    && item.message == message
                    && item.duration
                        == if kind == ToastKind::Error {
                            ERROR_DURATION
                        } else {
                            duration
                        }
            })
        {
            item.refresh(now);
            return item.id;
        }
        let id = self.allocate_id();
        self.items.push_back(ToastItem::new(
            id,
            target_window,
            kind,
            message,
            duration,
            now,
        ));

        // The import window must not evict the main window's notifications.
        // One transient exit slot per window bounds layout work during bursts.
        let mut count = 0;
        for item in self
            .items
            .iter_mut()
            .rev()
            .filter(|item| item.target_window == target_window)
        {
            if item.active(now) {
                count += 1;
                if count > MAX_TOASTS {
                    item.dismiss(now);
                }
            }
        }
        while self
            .items
            .iter()
            .filter(|item| item.target_window == target_window)
            .count()
            > MAX_TOASTS + 1
        {
            let Some(index) = self
                .items
                .iter()
                .position(|item| item.target_window == target_window && !item.active(now))
            else {
                break;
            };
            self.items.remove(index);
        }
        // A retired window can no longer send a pointer-leave notification.
        while self.items.len() > 32 {
            self.items.pop_front();
        }
        id
    }

    fn push_pending(
        &mut self,
        target: Option<WindowId>,
        message: SharedString,
        now: Instant,
    ) -> ToastId {
        let id = self.push(target, ToastKind::Info, message, PENDING_DURATION, now);
        if let Some(item) = self.items.back_mut().filter(|item| item.id == id) {
            item.pending = true;
        }
        id
    }

    fn push_breadcrumb(
        &mut self,
        target_window: Option<WindowId>,
        message: SharedString,
        now: Instant,
    ) -> ToastId {
        if message.trim().is_empty() {
            return ToastId(0);
        }
        if let Some(item) = self
            .breadcrumb
            .as_mut()
            .filter(|item| item.target_window == target_window && item.active(now))
        {
            item.message = message;
            item.refresh(now);
            return item.id;
        }
        let id = self.allocate_id();
        self.breadcrumb = Some(ToastItem::new(
            id,
            target_window,
            ToastKind::Info,
            message,
            DEFAULT_DURATION,
            now,
        ));
        id
    }

    fn get_mut(&mut self, id: ToastId) -> Option<&mut ToastItem> {
        self.items
            .iter_mut()
            .chain(self.breadcrumb.iter_mut())
            .find(|item| item.id == id)
    }

    fn attach_diagnostic(&mut self, toast_id: ToastId, report_id: String) {
        if let Some(item) = self.get_mut(toast_id) {
            item.diagnostic_report_id = Some(report_id);
        }
    }

    fn prune_expired(&mut self, now: Instant) {
        // A 30 s diagnostic or a paused toast can outlive later entries.
        self.items.retain(|item| !item.expired(now));
        if self
            .breadcrumb
            .as_ref()
            .is_some_and(|item| item.expired(now))
        {
            self.breadcrumb = None;
        }
    }

    fn next_static_deadline(&self, window_id: WindowId, now: Instant) -> Option<Instant> {
        self.items
            .iter()
            .chain(self.breadcrumb.iter())
            .filter(|item| item.target_window == Some(window_id))
            .filter_map(ToastItem::fade_from)
            .filter(|fade| *fade > now)
            .min()
    }

    fn dismiss(&mut self, id: ToastId, now: Instant) {
        if let Some(item) = self.get_mut(id) {
            item.dismiss(now);
        }
    }

    fn resolve(&mut self, id: ToastId, kind: ToastKind, message: SharedString, now: Instant) {
        if let Some(item) = self.get_mut(id) {
            if item.active(now) {
                item.refresh(now);
            } else if item.dismissed_at.is_none() {
                // An already fading timeout must not be pushed back by resolution.
                item.dismissed_at = item.fade_from();
            }
            item.kind = kind;
            item.pending = false;
            item.diagnostic_report_id = None;
            item.message = message;
            item.duration = if kind == ToastKind::Error {
                ERROR_DURATION
            } else {
                DEFAULT_DURATION
            };
        }
    }
}

fn target_window(cx: &App) -> Option<WindowId> {
    cx.active_window()
        .or_else(|| {
            cx.window_stack()
                .and_then(|windows| windows.first().copied())
        })
        .or_else(|| cx.windows().first().copied())
        .map(|window| window.window_id())
}

pub fn set_placement(cx: &mut App, placement: ToastPlacement) {
    cx.update_global(|state: &mut ToastState, _cx| {
        state.options.placement = placement;
    });
}

pub fn set_stack_direction(cx: &mut App, direction: ToastStackDirection) {
    cx.update_global(|state: &mut ToastState, _cx| {
        state.options.stack_direction = direction;
    });
}

pub fn set_slide_direction(cx: &mut App, direction: ToastSlideDirection) {
    cx.update_global(|state: &mut ToastState, _cx| {
        state.options.slide_direction = direction;
    });
}

pub fn set_margin(cx: &mut App, margin: Pixels) {
    set_insets(cx, ToastInsets::all(margin));
}

pub fn set_insets(cx: &mut App, insets: ToastInsets) {
    cx.update_global(|state: &mut ToastState, _cx| {
        state.options.insets = insets;
    });
}

pub fn push(cx: &mut App, message: SharedString) -> ToastId {
    push_kind(cx, ToastKind::Info, message)
}

pub fn success(cx: &mut App, message: SharedString) -> ToastId {
    push_kind(cx, ToastKind::Success, message)
}

pub fn error(cx: &mut App, message: SharedString) -> ToastId {
    push_kind(cx, ToastKind::Error, message)
}

pub fn pending(cx: &mut App, message: SharedString) -> ToastId {
    let now = Instant::now();
    let target = target_window(cx);
    cx.update_global(|state: &mut ToastState, _| {
        state.prune_expired(now);
        state.push_pending(target, message, now)
    })
}

pub fn push_kind(cx: &mut App, kind: ToastKind, message: SharedString) -> ToastId {
    push_kind_duration(cx, kind, message, DEFAULT_DURATION)
}

pub fn push_kind_duration(
    cx: &mut App,
    kind: ToastKind,
    message: SharedString,
    duration: Duration,
) -> ToastId {
    let now = Instant::now();
    let target_window = target_window(cx);
    let diagnostic_id = if kind == ToastKind::Error {
        let safe = crate::utils::log_privacy::redact_log_text(message.as_ref());
        tracing::error!(target: "bmcbl::operation", reason = %safe, "错误通知");
        Some(cx.update_global(
            |state: &mut crate::ui::state::diagnostics::DiagnosticsState, _cx| {
                state.record_operation_error("notification", message.as_ref())
            },
        ))
    } else {
        None
    };
    cx.update_global(|state: &mut ToastState, _cx| {
        state.prune_expired(now);
        let id = state.push(target_window, kind, message, duration, now);
        if let Some(report_id) = diagnostic_id {
            state.attach_diagnostic(id, report_id);
        }
        id
    })
}

pub fn resolve(cx: &mut App, id: ToastId, kind: ToastKind, message: SharedString) {
    let now = Instant::now();
    let diagnostic_id = if kind == ToastKind::Error {
        let safe = crate::utils::log_privacy::redact_log_text(message.as_ref());
        tracing::error!(target: "bmcbl::operation", reason = %safe, "任务错误通知");
        Some(cx.update_global(
            |state: &mut crate::ui::state::diagnostics::DiagnosticsState, _cx| {
                state.record_operation_error("notification", message.as_ref())
            },
        ))
    } else {
        None
    };
    cx.update_global(|state: &mut ToastState, _cx| {
        state.prune_expired(now);
        state.resolve(id, kind, message, now);
        if let Some(report_id) = diagnostic_id {
            state.attach_diagnostic(id, report_id);
        }
    });
}

pub fn dismiss(cx: &mut App, id: ToastId) {
    let now = Instant::now();
    cx.update_global(|state: &mut ToastState, _cx| {
        state.prune_expired(now);
        state.dismiss(id, now);
    });
}

pub fn push_breadcrumb(cx: &mut App, parts: &[SharedString]) -> ToastId {
    let mut message = String::new();
    for part in parts {
        let trimmed = part.as_ref().trim();
        if trimmed.is_empty() {
            continue;
        }
        if !message.is_empty() {
            message.push_str(" / ");
        }
        message.push_str(trimmed);
        if message.len() >= 220 {
            break;
        }
    }

    let now = Instant::now();
    let target_window = target_window(cx);
    cx.update_global(|state: &mut ToastState, _cx| {
        state.prune_expired(now);
        let id = state.push_breadcrumb(target_window, SharedString::from(message), now);
        id
    })
}

pub mod async_app {
    use super::*;

    pub fn push(cx: &mut AsyncApp, kind: ToastKind, message: SharedString) -> ToastId {
        let now = Instant::now();
        let diagnostic_id = if kind == ToastKind::Error {
            let safe = crate::utils::log_privacy::redact_log_text(message.as_ref());
            tracing::error!(target: "bmcbl::operation", reason = %safe, "异步错误通知");
            cx.update_global(
                |state: &mut crate::ui::state::diagnostics::DiagnosticsState, _cx| {
                    state.record_operation_error("notification", message.as_ref())
                },
            )
            .ok()
        } else {
            None
        };
        let target_window = cx
            .read_global::<ToastState, _>(|_, cx| target_window(cx))
            .ok()
            .flatten();
        match cx.update_global(|state: &mut ToastState, _cx| {
            state.prune_expired(now);
            let id = state.push(target_window, kind, message, DEFAULT_DURATION, now);
            if let Some(report_id) = diagnostic_id {
                state.attach_diagnostic(id, report_id);
            }
            id
        }) {
            Ok(id) => id,
            Err(err) => {
                tracing::warn!("toast async_app::push: update_global failed: {err:?}");
                ToastId(0)
            }
        }
    }

    pub fn pending(cx: &mut AsyncApp, message: SharedString) -> ToastId {
        let now = Instant::now();
        let target_window = cx
            .read_global::<ToastState, _>(|_, cx| target_window(cx))
            .ok()
            .flatten();
        match cx.update_global(|state: &mut ToastState, _cx| {
            state.prune_expired(now);
            state.push_pending(target_window, message, now)
        }) {
            Ok(id) => id,
            Err(err) => {
                tracing::warn!("toast async_app::pending: update_global failed: {err:?}");
                ToastId(0)
            }
        }
    }

    pub fn resolve(cx: &mut AsyncApp, id: ToastId, kind: ToastKind, message: SharedString) {
        let now = Instant::now();
        let diagnostic_id = if kind == ToastKind::Error {
            let safe = crate::utils::log_privacy::redact_log_text(message.as_ref());
            tracing::error!(target: "bmcbl::operation", reason = %safe, "异步任务错误通知");
            cx.update_global(
                |state: &mut crate::ui::state::diagnostics::DiagnosticsState, _cx| {
                    state.record_operation_error("notification", message.as_ref())
                },
            )
            .ok()
        } else {
            None
        };
        if let Err(err) = cx.update_global(|state: &mut ToastState, _cx| {
            state.prune_expired(now);
            state.resolve(id, kind, message, now);
            if let Some(report_id) = diagnostic_id {
                state.attach_diagnostic(id, report_id);
            }
        }) {
            tracing::warn!("toast async_app::resolve: update_global failed: {err:?}");
        }
    }

    pub fn push_breadcrumb(cx: &mut AsyncApp, parts: &[SharedString]) -> ToastId {
        let mut message = String::new();
        for part in parts {
            let trimmed = part.as_ref().trim();
            if trimmed.is_empty() {
                continue;
            }
            if !message.is_empty() {
                message.push_str(" / ");
            }
            message.push_str(trimmed);
            if message.len() >= 220 {
                break;
            }
        }
        let now = Instant::now();
        let target_window = cx
            .read_global::<ToastState, _>(|_, cx| target_window(cx))
            .ok()
            .flatten();
        match cx.update_global(|state: &mut ToastState, _cx| {
            state.prune_expired(now);
            let id = state.push_breadcrumb(target_window, SharedString::from(message), now);
            id
        }) {
            Ok(id) => id,
            Err(err) => {
                tracing::warn!("toast async_app::push_breadcrumb: update_global failed: {err:?}");
                ToastId(0)
            }
        }
    }
}

struct Metrics {
    width: Pixels,
    height: Pixels,
}

impl Metrics {
    fn measure(window: &Window, item: &ToastItem, available_width: Pixels) -> Self {
        let max_width = available_width.min(px(MAX_WIDTH));
        let body_limit = (max_width - px(CHROME_WIDTH)).max(px(1.));
        let style = window.text_style();
        let message = &item.message;
        let mut width = px(0.);
        let mut lines = 0;
        if let Ok(shaped) = window.text_system().shape_text(
            message.clone(),
            px(TEXT_SIZE),
            &[style.to_run(message.len())],
            Some(body_limit),
            Some(MAX_LINES),
        ) {
            for line in &shaped {
                width = width.max(line.width().ceil());
                lines += 1 + line.wrap_boundaries().len();
            }
        }
        let details = item.diagnostic_report_id.is_some();
        let lines = lines.clamp(1, MAX_LINES);
        // Once a message wraps, use the complete available measure, avoiding a
        // second, narrower reflow after line breaking. Keep the link readable.
        if lines > 1 || width == px(0.) {
            width = body_limit;
        } else if details {
            let link = t!("Diagnostics.toast.open_details");
            width = width.max(
                window
                    .text_system()
                    .shape_line(link.clone(), px(12.), &[style.to_run(link.len())], None)
                    .width
                    .ceil()
                    + px(12.),
            );
        }
        Self {
            width: (width + px(CHROME_WIDTH + 1.)).max(px(140.)).min(max_width),
            height: px((LINE_HEIGHT * lines as f32
                + if details { DETAILS_HEIGHT } else { 0. }
                + 16.)
                .max(44.)),
        }
    }
}

pub fn render_overlay(
    window: &mut Window,
    cx: &App,
    colors: &ThemeColors,
    now: Instant,
    state: &ToastState,
    options: ToastOverlayOptions,
) -> AnyElement {
    render_lane(window, cx, colors, now, state, options, false)
}

pub fn render_breadcrumb_overlay(
    window: &mut Window,
    cx: &App,
    colors: &ThemeColors,
    now: Instant,
    state: &ToastState,
) -> AnyElement {
    let mut options = ToastOverlayOptions::new(ToastPlacement::TopCenter)
        .with_slide_direction(ToastSlideDirection::FromTop);
    options.insets.top = crate::ui::components::page_shell::PAGE_INSET_TOP
        + crate::ui::components::page_shell::compact_chrome_extra(window.viewport_size().width);
    render_lane(window, cx, colors, now, state, options, true)
}

fn render_lane(
    window: &mut Window,
    cx: &App,
    colors: &ThemeColors,
    now: Instant,
    state: &ToastState,
    options: ToastOverlayOptions,
    breadcrumb: bool,
) -> AnyElement {
    let window_id = window.window_handle().window_id();
    let reduced = crate::core::ui_prefs::reduced_motion();
    let insets = options.insets;
    let size = window.viewport_size();
    let width = (size.width - insets.left - insets.right).max(px(0.));
    let height = (size.height - insets.top - insets.bottom).max(px(0.));
    let bottom = matches!(
        options.placement,
        ToastPlacement::BottomCenter | ToastPlacement::BottomRight | ToastPlacement::BottomLeft
    );
    let newest_first = bottom == (options.stack_direction == ToastStackDirection::Up);
    let mut lane = div()
        .absolute()
        .top(insets.top)
        .left(insets.left)
        .right(insets.right)
        .bottom(insets.bottom);

    let mut offset = px(0.);
    let mut cards = Vec::with_capacity(MAX_TOASTS + 1);
    let mut append = |item: &ToastItem| {
        if item.target_window != Some(window_id)
            || item.expired(now)
            || (reduced && !item.active(now))
        {
            return;
        }
        let metrics = Metrics::measure(window, item, width);
        let motion = Motion::sample(item, now, reduced);
        if !cards.is_empty() && offset + metrics.height > height {
            return;
        }
        let left = match options.placement {
            ToastPlacement::TopLeft | ToastPlacement::BottomLeft => px(0.),
            ToastPlacement::TopRight | ToastPlacement::BottomRight => width - metrics.width,
            ToastPlacement::TopCenter | ToastPlacement::BottomCenter => {
                ((width - metrics.width) * 0.5).round()
            }
        };
        let position = div()
            .absolute()
            .left(left)
            .w(metrics.width)
            .h(metrics.height);
        let position = if bottom {
            position.bottom(offset)
        } else {
            position.top(offset)
        };
        let offset_delta = (metrics.height + px(GAP)) * motion.occupancy;
        offset += offset_delta;
        let translation = slide_translation(options.slide_direction, motion.travel);
        let card = position
            .child(shell(colors, item))
            .composite_layer()
            .with_stable_sampled_animation(
                ("toast-motion", item.id.0),
                AnimationProperty::translation_opacity(
                    Point::default(),
                    translation,
                    1.,
                    motion.opacity,
                ),
                1.,
                motion.animating,
            );
        cards.push(card);
    };
    if breadcrumb {
        if let Some(item) = state.breadcrumb.as_ref() {
            append(item);
        }
    } else if newest_first {
        for item in state.items.iter().rev() {
            append(item);
        }
    } else {
        for item in &state.items {
            append(item);
        }
    }
    // Newest renders above the older siblings while their slots move.
    if newest_first {
        cards.reverse();
    }
    for card in cards {
        lane = lane.child(card);
    }
    if let Some(deadline) = state.next_static_deadline(window_id, now) {
        // A single coalesced wake at the actual deadline; no idle frame loop.
        window.request_invalidation_at(deadline, cx);
    }
    // Defer both paint and hitboxes: a later normal modal or a deferred
    // dropdown must not blur, clip or cover the notification. The transparent
    // lane itself is not occluding; only each actual card takes pointer input.
    top_layer(lane)
}

impl ToastState {
    pub fn overlay_options(&self) -> ToastOverlayOptions {
        self.options
    }

    pub fn has_content(&self) -> bool {
        !self.items.is_empty() || self.breadcrumb.is_some()
    }
}

pub fn has_visible_toasts(window_id: WindowId, now: Instant, state: &ToastState) -> bool {
    state
        .items
        .iter()
        .any(|item| item.target_window == Some(window_id) && !item.expired(now))
}

pub fn has_visible_breadcrumb(window_id: WindowId, now: Instant, state: &ToastState) -> bool {
    state
        .breadcrumb
        .as_ref()
        .is_some_and(|item| item.target_window == Some(window_id) && !item.expired(now))
}

pub(crate) fn window_content_revision(window_id: WindowId, state: &ToastState) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut has_content = false;
    for item in state
        .items
        .iter()
        .chain(state.breadcrumb.iter())
        .filter(|item| item.target_window == Some(window_id))
    {
        has_content = true;
        item.id.hash(&mut hasher);
        (item.kind as u8).hash(&mut hasher);
        item.message.hash(&mut hasher);
        item.refreshed_at.hash(&mut hasher);
        item.paused_at.hash(&mut hasher);
        item.dismissed_at.hash(&mut hasher);
        item.diagnostic_report_id.hash(&mut hasher);
        item.pending.hash(&mut hasher);
    }
    if has_content {
        let options = state.options;
        (options.placement as u8).hash(&mut hasher);
        (options.stack_direction as u8).hash(&mut hasher);
        (options.slide_direction as u8).hash(&mut hasher);
        options.insets.top.hash(&mut hasher);
        options.insets.right.hash(&mut hasher);
        options.insets.bottom.hash(&mut hasher);
        options.insets.left.hash(&mut hasher);
    }
    hasher.finish()
}

/// Independent windows use the same root notification lane. Keep the
/// per-window subscription in a keyed state, but compose the lane directly
/// at the root (not inside a retained child whose deferred draw can outlive it).
struct WindowToastSubscription {
    window_id: WindowId,
    revision: u64,
    _subscription: Subscription,
}

pub(crate) fn window_layer<T: 'static>(window: &mut Window, cx: &mut Context<T>) -> AnyElement {
    cx.default_global::<ToastState>();
    let owner = cx.entity().downgrade();
    let window_id = window.window_handle().window_id();
    let _subscription = window.use_keyed_state("window-toast-host", cx, |_, cx| {
        let revision = window_content_revision(window_id, cx.global::<ToastState>());
        let subscription =
            cx.observe_global::<ToastState>(move |this: &mut WindowToastSubscription, cx| {
                let next = window_content_revision(this.window_id, cx.global::<ToastState>());
                if this.revision != next {
                    this.revision = next;
                    let _ = owner.update(cx, |_, cx| cx.notify());
                }
            });
        WindowToastSubscription {
            window_id,
            revision,
            _subscription: subscription,
        }
    });
    let now = window.animation_time();
    let state = cx.global::<ToastState>();
    let visible = has_visible_toasts(window_id, now, state);
    let breadcrumb = has_visible_breadcrumb(window_id, now, state);
    let mut layer = div().absolute().inset_0();
    if visible || breadcrumb {
        let colors = cx
            .global::<crate::ui::state::theme::ThemeState>()
            .colors(now);
        if visible {
            layer = layer.child(render_overlay(
                window,
                cx,
                &colors,
                now,
                state,
                state.overlay_options(),
            ));
        }
        if breadcrumb {
            layer = layer.child(render_breadcrumb_overlay(window, cx, &colors, now, state));
        }
    }
    layer.into_any_element()
}

fn shell(colors: &ThemeColors, item: &ToastItem) -> impl IntoElement {
    // Use the same inverse surface in both themes; distinguish outcomes by
    // shape, not just hue. No green independent of the selected accent.
    let ink = colors.bg;
    let glyph = if item.pending {
        lucide_gpui::icon!(clock_3)
    } else {
        match item.kind {
            ToastKind::Info => lucide_gpui::icon!(info),
            ToastKind::Success => lucide_gpui::icon!(check),
            ToastKind::Error => lucide_gpui::icon!(circle_x),
        }
    };
    let id = item.id;
    let mut body = v_stack().min_w(px(0.)).flex_1().child(
        div()
            .text_size(px(TEXT_SIZE))
            .line_height(px(LINE_HEIGHT))
            .line_clamp(MAX_LINES)
            .max_h(px(LINE_HEIGHT * MAX_LINES as f32))
            .whitespace_normal()
            .text_ellipsis()
            .text_color(ink)
            .child(item.message.clone()),
    );
    if item.diagnostic_report_id.is_some() {
        body = body.child(
            div()
                .h(px(DETAILS_HEIGHT))
                .text_size(px(12.))
                .line_height(px(DETAILS_HEIGHT))
                .text_color(ink)
                .underline()
                .truncate()
                .child(t!("Diagnostics.toast.open_details")),
        );
    }
    let close_button = div()
        .id(("toast-close", id.0))
        .debug_selector(|| "window-toast-close".to_string())
        .tab_index(0)
        .flex_none()
        .size(px(CLOSE))
        .rounded_full()
        .border_1()
        .border_color(transparent_black())
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |button| button.bg(ink.alpha(0.13)))
        .active(move |button| button.bg(ink.alpha(0.22)))
        .focus_visible(move |button| button.border_color(ink))
        .child(themed_icon(lucide_gpui::icon!(x), 14., ink))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |event, _, cx| {
            if event.standard_click() {
                cx.stop_propagation();
                dismiss(cx, id);
            }
        });
    let content = h_stack()
        .id(("toast-body", id.0))
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .items_center()
        .gap(px(GAP))
        .child(themed_icon(glyph, ICON, ink))
        .child(body)
        .when_some(item.diagnostic_report_id.clone(), |body, report| {
            body.tab_index(0)
                .cursor_pointer()
                .focus_visible(|s| s.underline())
                .on_click(move |event, _, cx| {
                    if event.standard_click() {
                        cx.stop_propagation();
                        cx.update_global(
                            |state: &mut crate::ui::state::diagnostics::DiagnosticsState, _| {
                                state.show_operation_report(&report);
                            },
                        );
                        dismiss(cx, id);
                    }
                })
        });

    h_stack()
        .id(("toast", id.0))
        .debug_selector(|| "window-toast-card".to_string())
        .occlude()
        // Mouse actions on a notification must not pull keyboard focus out of
        // an open dialog. Tab navigation and keyboard activation still work.
        // Capture is hit-tested on this card, never on its transparent lane.
        .capture_any_mouse_down(|_, window, _| window.prevent_default())
        .size_full()
        .items_center()
        .gap(px(GAP))
        .pl(px(LEADING))
        .pr(px(TRAILING))
        .rounded(px(16.))
        .bg(colors.text_primary)
        .shadow(vec![BoxShadow {
            color: Hsla::black().alpha(0.15),
            blur_radius: px(24.),
            spread_radius: px(-2.),
            offset: point(px(0.), px(5.)),
        }])
        .on_hover(move |over, _, cx| {
            let now = Instant::now();
            let state = cx.global::<ToastState>();
            // Deferred hitboxes can be replayed when a modal animates. Do not
            // emit another global notification for the same hover state or
            // for an already dismissed card being retired from the scene.
            let changed = state
                .items
                .iter()
                .chain(state.breadcrumb.iter())
                .any(|item| item.id == id && item.active(now) && item.paused_at.is_some() != *over);
            if changed {
                cx.update_global(|state: &mut ToastState, _| {
                    if let Some(item) = state.get_mut(id) {
                        item.hover(*over, now);
                    }
                });
            }
        })
        .child(content)
        .child(close_button)
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_DURATION, FADE_IN, FADE_OUT, Motion, ToastKind, ToastState, has_visible_toasts,
    };
    use gpui::{SharedString, WindowId};
    use std::time::{Duration, Instant};

    /// A settled virtual frame only: notification state/timers have their own
    /// tests below. This isolates the deferred paint and hitbox ordering.
    struct LayerProbe {
        focus: gpui::FocusHandle,
        modal_clicks: std::rc::Rc<std::cell::Cell<usize>>,
        popup_clicks: std::rc::Rc<std::cell::Cell<usize>>,
        toast_clicks: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl gpui::Render for LayerProbe {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::*;
            let modal_clicks = self.modal_clicks.clone();
            let popup_clicks = self.popup_clicks.clone();
            let toast_clicks = self.toast_clicks.clone();
            let modal = div().absolute().inset_0().occlude().bg(rgb(0xaaaaaa)).child(
                div().id("probe-modal").debug_selector(|| "probe-modal".into())
                    .absolute().top(px(28.)).left(px(45.)).w(px(150.)).h(px(36.))
                    .track_focus(&self.focus).tab_stop(true).bg(rgb(0xeeeeee))
                    .on_click(move |_, _, _| modal_clicks.set(modal_clicks.get() + 1)),
            );
            let popup = deferred(
                div().id("probe-popup").absolute().left_0().right_0().bottom_0()
                    .h(px(120.)).bg(rgb(0x999999)).occlude()
                    .on_click(move |_, _, _| popup_clicks.set(popup_clicks.get() + 1)),
            ).with_priority(10);
            let toast = super::top_layer(
                div().absolute().inset_0().child(
                    div().id("probe-toast").debug_selector(|| "probe-toast".into())
                        .absolute().bottom(px(25.)).left(px(200.)).w(px(176.)).h(px(44.))
                        .bg(rgb(0x222222)).occlude()
                        .capture_any_mouse_down(|_, window, _| window.prevent_default())
                        .on_click(move |_, _, _| toast_clicks.set(toast_clicks.get() + 1)),
                ),
            );
            // Higher priority must win even when a lower-priority popup was
            // created later. The lane itself is deliberately not occluding.
            div().size_full().relative().child(toast).child(modal).child(popup)
        }
    }

    #[gpui::test]
    fn window_toast_over_modal_and_deferred_popup_keeps_hitboxes_and_focus(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::*;
        let (view, visual) = cx.add_window_view(|_, cx| LayerProbe {
            focus: cx.focus_handle(),
            modal_clicks: Default::default(),
            popup_clicks: Default::default(),
            toast_clicks: Default::default(),
        });
        let mut visual = visual.clone();
        visual.simulate_resize(size(px(800.), px(500.)));
        visual.run_until_parked();
        let focus = visual.update(|window, cx| {
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
            focus
        });
        visual.run_until_parked();
        let modal = visual.debug_bounds("probe-modal").expect("modal control");
        let toast = visual.debug_bounds("probe-toast").expect("foreground toast");
        visual.simulate_click(modal.center(), Modifiers::default());
        visual.simulate_click(point(px(25.), px(465.)), Modifiers::default());
        visual.update(|window, cx| window.focus(&focus, cx));
        visual.run_until_parked();
        visual.simulate_click(toast.center(), Modifiers::default());
        visual.update(|window, cx| {
            let probe = view.read(cx);
            assert_eq!(probe.modal_clicks.get(), 1);
            assert_eq!(probe.popup_clicks.get(), 1, "toast intercepted the covered popup only");
            assert_eq!(probe.toast_clicks.get(), 1);
            assert!(focus.is_focused(window));
        });
    }

    #[test]
    fn static_toast_wake_deadline_is_fade_start() {
        let mut state = ToastState::default();
        let now = Instant::now();
        let window_id = WindowId::from(1);

        state.push(
            Some(window_id),
            ToastKind::Info,
            SharedString::from("ready"),
            DEFAULT_DURATION,
            now,
        );
        let steady = now + FADE_IN + Duration::from_millis(1);

        assert_eq!(
            state.next_static_deadline(window_id, steady),
            Some(now + DEFAULT_DURATION)
        );
    }

    #[test]
    fn error_toast_duration_is_longer_and_has_diagnostic_link() {
        let mut state = ToastState::default();
        let now = Instant::now();
        let id = state.push(
            Some(WindowId::from(1)),
            ToastKind::Error,
            SharedString::from("download failed"),
            DEFAULT_DURATION,
            now,
        );
        state.attach_diagnostic(id, "test-report".to_owned());
        let toast = state.items.back().unwrap();
        assert!(toast.duration >= super::ERROR_DURATION);
        assert_eq!(toast.diagnostic_report_id.as_deref(), Some("test-report"));
    }

    #[test]
    fn steady_toast_does_not_request_animation_frames() {
        let now = Instant::now();
        let mut state = ToastState::default();
        state.push(
            Some(WindowId::from(1)),
            ToastKind::Info,
            "ready".into(),
            DEFAULT_DURATION,
            now,
        );
        assert!(!Motion::sample(&state.items[0], now + FADE_IN, false).animating);
    }

    #[test]
    fn prune_expired_removes_toast_after_fade_out() {
        let mut state = ToastState::default();
        let now = Instant::now();

        state.push(
            Some(WindowId::from(1)),
            ToastKind::Info,
            SharedString::from("done"),
            Duration::ZERO,
            now,
        );
        state.prune_expired(now + FADE_OUT + Duration::from_millis(1));

        assert!(state.items.is_empty());
    }

    #[test]
    fn dismissed_pending_toast_stays_dismissed_after_resolve() {
        let mut state = ToastState::default();
        let start = Instant::now();
        let id = state.push(
            Some(WindowId::from(1)),
            ToastKind::Info,
            SharedString::from("installing"),
            Duration::from_secs(60),
            start,
        );
        let dismissed = start + Duration::from_millis(400);
        state.dismiss(id, dismissed);
        state.resolve(
            id,
            ToastKind::Success,
            SharedString::from("installed"),
            dismissed,
        );
        let toast = state.items.back().expect("toast remains during exit");
        assert_eq!(toast.dismissed_at, Some(dismissed));
        assert_eq!(toast.kind, ToastKind::Success);
        state.prune_expired(dismissed + FADE_OUT + Duration::from_millis(1));
        assert!(state.items.is_empty());
    }

    #[test]
    fn dismiss_one_toast_does_not_dismiss_its_siblings() {
        let mut state = ToastState::default();
        let now = Instant::now();
        let first = state.push(
            Some(WindowId::from(1)),
            ToastKind::Info,
            SharedString::from("first"),
            DEFAULT_DURATION,
            now,
        );
        let second = state.push(
            Some(WindowId::from(1)),
            ToastKind::Info,
            SharedString::from("second"),
            DEFAULT_DURATION,
            now,
        );
        state.dismiss(first, now);
        assert!(
            state
                .items
                .iter()
                .find(|item| item.id == first)
                .unwrap()
                .dismissed_at
                .is_some()
        );
        assert!(
            state
                .items
                .iter()
                .find(|item| item.id == second)
                .unwrap()
                .dismissed_at
                .is_none()
        );
    }

    #[test]
    fn toast_is_visible_only_in_its_target_window() {
        let mut state = ToastState::default();
        let now = Instant::now();
        let target = WindowId::from(1);

        state.push(
            Some(target),
            ToastKind::Info,
            SharedString::from("targeted"),
            DEFAULT_DURATION,
            now,
        );

        assert!(has_visible_toasts(target, now, &state));
        assert!(!has_visible_toasts(WindowId::from(2), now, &state));
    }

    #[test]
    fn duplicate_feedback_extends_the_deadline_without_replaying_the_entrance() {
        let mut state = ToastState::default();
        let now = Instant::now();
        let target = WindowId::from(1);
        let id = state.push(
            Some(target),
            ToastKind::Success,
            "saved".into(),
            DEFAULT_DURATION,
            now,
        );
        let revision = super::window_content_revision(target, &state);
        let later = now + Duration::from_secs(1);
        assert_eq!(
            id,
            state.push(
                Some(target),
                ToastKind::Success,
                "saved".into(),
                DEFAULT_DURATION,
                later
            )
        );
        assert_eq!(state.items.len(), 1);
        assert_ne!(revision, super::window_content_revision(target, &state));
        assert!(!Motion::sample(&state.items[0], later, false).animating);
        assert_eq!(
            state.next_static_deadline(target, later),
            Some(later + DEFAULT_DURATION)
        );
    }

    #[test]
    fn pending_tasks_keep_distinct_ids_and_late_resolution_does_not_flash() {
        let mut state = ToastState::default();
        let now = Instant::now();
        let target = Some(WindowId::from(1));
        let first = state.push_pending(target, "saving".into(), now);
        let second = state.push_pending(target, "saving".into(), now);
        assert_ne!(first, second);
        let resolved_at = now + Duration::from_secs(12);
        state.resolve(first, ToastKind::Success, "saved".into(), resolved_at);
        assert!(!state.items[0].pending);
        assert!(state.items[1].pending);
        assert_eq!(
            state.items[0].fade_from(),
            Some(resolved_at + DEFAULT_DURATION)
        );
        assert_eq!(
            Motion::sample(&state.items[0], resolved_at, false).opacity,
            1.
        );
    }

    #[test]
    fn paused_time_is_not_charged_to_the_reader() {
        let mut state = ToastState::default();
        let start = Instant::now();
        let target = WindowId::from(1);
        let id = state.push(
            Some(target),
            ToastKind::Info,
            "ready".into(),
            DEFAULT_DURATION,
            start,
        );
        state
            .get_mut(id)
            .unwrap()
            .hover(true, start + Duration::from_secs(1));
        let later = start + Duration::from_secs(15);
        assert!(has_visible_toasts(target, later, &state));
        assert_eq!(state.next_static_deadline(target, later), None);
        state.get_mut(id).unwrap().hover(false, later);
        assert_eq!(
            state.next_static_deadline(target, later),
            Some(later + Duration::from_secs(2))
        );
    }

    #[test]
    fn stacks_are_bounded_per_window_and_expire_out_of_order() {
        let mut state = ToastState::default();
        let now = Instant::now();
        let target = WindowId::from(1);
        let import = WindowId::from(2);
        let id = state.push(
            Some(import),
            ToastKind::Error,
            "failure".into(),
            DEFAULT_DURATION,
            now,
        );
        for i in 0..100 {
            state.push(
                Some(target),
                ToastKind::Info,
                format!("event {i}").into(),
                DEFAULT_DURATION,
                now,
            );
        }
        assert_eq!(
            state
                .items
                .iter()
                .filter(|item| item.target_window == Some(target) && item.active(now))
                .count(),
            super::MAX_TOASTS
        );
        assert!(state.items.len() <= super::MAX_TOASTS + 2);
        state.prune_expired(now + DEFAULT_DURATION + FADE_OUT);
        assert_eq!(state.items.len(), 1);
        assert_eq!(state.items[0].id, id);
    }

    #[test]
    fn interruption_continues_at_the_current_opacity_and_reduce_motion_is_static() {
        let mut state = ToastState::default();
        let start = Instant::now();
        let id = state.push(
            Some(WindowId::from(1)),
            ToastKind::Info,
            "ready".into(),
            DEFAULT_DURATION,
            start,
        );
        let now = start + Duration::from_millis(30);
        let enter = Motion::sample(&state.items[0], now, false);
        assert!(enter.opacity > 0. && enter.opacity < 1.);
        let reduced = Motion::sample(&state.items[0], now, true);
        assert_eq!(
            (reduced.opacity, reduced.travel, reduced.animating),
            (1., 0., false)
        );
        state.dismiss(id, now);
        let exit = Motion::sample(&state.items[0], now, false);
        assert_eq!(enter.opacity, exit.opacity);
        assert_eq!(enter.travel, exit.travel);
        assert!(
            Motion::sample(&state.items[0], now + Duration::from_millis(15), false).opacity
                < enter.opacity
        );
        assert_eq!(Motion::sample(&state.items[0], now, true).opacity, 0.);
        assert!(!Motion::sample(&state.items[0], now + FADE_OUT, false).animating);
    }
}
