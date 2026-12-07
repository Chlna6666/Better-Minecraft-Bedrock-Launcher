use crate::ui::animation::{ease_in_cubic, ease_out_back, ease_out_cubic};
#[cfg(not(target_os = "android"))]
use crate::ui::components::page_shell::card_shadow;
use crate::ui::theme::ThemeColors;
use gpui::AnimationExt as _;
use gpui::*;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const MAX_TOASTS: usize = 4;
const DEFAULT_DURATION: Duration = Duration::from_secs(3);
const ERROR_DURATION: Duration = Duration::from_secs(30);
const TOAST_WAKE_EPSILON: Duration = Duration::from_millis(8);
// --- 动效参数（建议集中放这里，方便调参）---
// Web 参考：`.upstream_bmbl_1/src/components/Toast.css`（`--toast-anim-duration`）
const FADE_IN: Duration = Duration::from_millis(280); // 进入动画时长
const FADE_OUT: Duration = Duration::from_millis(280); // 退出 + 回收（折叠）动画时长

// 多个 Toast 连续弹出时，后续 Toast 的入场延迟。
// 0 = 同时入场；多个 Toast 连续触发时可避免排队造成的层叠抖动感。
const STAGGER_IN_MS: u64 = 0;

// 外观几何参数。
const TOAST_RADIUS_PX: f32 = crate::ui::theme::tokens::radius::MD; // 圆角半径（紧凑浮层统一 12）
const TOAST_SPACING_PX: f32 = 6.0; // Toast 堆叠间距（垂直）
const TOAST_MIN_WIDTH_PX: f32 = 180.0;
const TOAST_MAX_WIDTH_PX: f32 = 400.0;
const TOAST_SIDE_PADDING_PX: f32 = 24.0;
const TOAST_CONTENT_GAP_PX: f32 = 8.0;
const TOAST_ICON_PX: f32 = 16.0;
const TOAST_CLOSE_HIT_SIZE_PX: f32 = 24.0;
const TOAST_BODY_H_PX: f32 = 32.0;
const TOAST_SLOT_H_PX: f32 = 40.0;
const ERROR_TOAST_SLOT_H_PX: f32 = 80.0;

// 进入/退出滑动距离（像素）。
const ENTER_SLIDE_PX: f32 = 56.0; // 入场时从屏外滑入的距离
const EXIT_SLIDE_PX: f32 = 24.0; // 退场时滑走的距离

fn width_for_message(message: &str) -> Pixels {
    let mut body_width = 0.0;
    for character in message.chars() {
        body_width += if character.is_ascii() {
            match character {
                ' ' => 4.5,
                'i' | 'l' | 'I' | '1' | '!' | ':' | ';' | '.' | ',' => 4.5,
                'm' | 'w' | 'M' | 'W' => 9.5,
                _ => 7.0,
            }
        } else {
            12.0
        };
    }

    let estimated_width = TOAST_SIDE_PADDING_PX
        + TOAST_ICON_PX
        + TOAST_CONTENT_GAP_PX
        + body_width
        + TOAST_CONTENT_GAP_PX
        + TOAST_CLOSE_HIT_SIZE_PX
        + TOAST_SIDE_PADDING_PX;

    px(estimated_width.clamp(TOAST_MIN_WIDTH_PX, TOAST_MAX_WIDTH_PX))
}

fn slide_translation(direction: ToastSlideDirection, distance: f32) -> Point<Pixels> {
    match direction {
        ToastSlideDirection::FromTop => point(px(0.0), px(-distance)),
        ToastSlideDirection::FromBottom => point(px(0.0), px(distance)),
        ToastSlideDirection::FromLeft => point(px(-distance), px(0.0)),
        ToastSlideDirection::FromRight => point(px(distance), px(0.0)),
    }
}

fn visual_animating(
    now: Instant,
    visible_from: Instant,
    appear_t: f32,
    fade_from: Instant,
    disappear_t: f32,
) -> bool {
    now < visible_from || appear_t < 1.0 || (now >= fade_from && disappear_t < 1.0)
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
            placement: ToastPlacement::BottomRight,
            stack_direction: ToastStackDirection::Up,
            slide_direction: ToastSlideDirection::FromRight,
            insets: ToastInsets::all(px(22.0)),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct ToastId(u64);

#[derive(Clone)]
struct ToastItem {
    id: ToastId,
    target_window: Option<WindowId>,
    replacement_key: Option<&'static str>,
    kind: ToastKind,
    message: SharedString,
    created_at: Instant,
    anim_delay: Duration,
    duration: Duration,
    dismissed_at: Option<Instant>,
    diagnostic_report_id: Option<String>,
}

pub struct ToastState {
    next_id: u64,
    items: VecDeque<ToastItem>,
    breadcrumb: Option<ToastItem>,

    placement: ToastPlacement,
    stack_direction: ToastStackDirection,
    slide_direction: ToastSlideDirection,
    insets: ToastInsets,
}

impl Default for ToastState {
    fn default() -> Self {
        Self {
            next_id: 1,
            items: VecDeque::new(),
            breadcrumb: None,
            placement: ToastPlacement::BottomRight,
            stack_direction: ToastStackDirection::Up,
            slide_direction: ToastSlideDirection::FromRight,
            insets: ToastInsets::all(px(22.0)),
        }
    }
}

impl Global for ToastState {}

impl ToastState {
    fn push(
        &mut self,
        target_window: Option<WindowId>,
        kind: ToastKind,
        message: SharedString,
        duration: Duration,
        now: Instant,
    ) -> ToastId {
        if message.as_ref().trim().is_empty() {
            return ToastId(0);
        }

        let id = ToastId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let queue_index = self.items.len().min(MAX_TOASTS.saturating_sub(1)) as u64;
        let anim_delay = Duration::from_millis(STAGGER_IN_MS.saturating_mul(queue_index));

        self.items.push_back(ToastItem {
            id,
            target_window,
            replacement_key: None,
            kind,
            message,
            created_at: now,
            anim_delay,
            duration: if kind == ToastKind::Error {
                duration.max(ERROR_DURATION)
            } else {
                duration
            },
            dismissed_at: None,
            diagnostic_report_id: None,
        });

        // If we exceed the visible limit, start an exit animation for the oldest toast instead of
        // removing it immediately. Immediate removal causes visible stack "jitter".
        let mut active_count = self
            .items
            .iter()
            .filter(|item| item.dismissed_at.is_none())
            .count();
        while active_count > MAX_TOASTS {
            if let Some(oldest) = self
                .items
                .iter_mut()
                .find(|item| item.dismissed_at.is_none())
            {
                oldest.dismissed_at.get_or_insert(now);
            } else {
                break;
            }
            active_count = self
                .items
                .iter()
                .filter(|item| item.dismissed_at.is_none())
                .count();
        }

        // Hard cap to prevent unbounded growth if pushes happen faster than we can animate out.
        while self.items.len() > MAX_TOASTS.saturating_add(6) {
            self.items.pop_front();
        }

        id
    }

    fn push_breadcrumb(
        &mut self,
        target_window: Option<WindowId>,
        message: SharedString,
        now: Instant,
    ) -> ToastId {
        if message.as_ref().trim().is_empty() {
            return ToastId(0);
        }

        let id = if let Some(item) = self.breadcrumb.as_mut() {
            item.target_window = target_window;
            item.message = message;
            item.created_at = now;
            item.anim_delay = Duration::ZERO;
            item.duration = DEFAULT_DURATION;
            item.dismissed_at = None;
            item.id
        } else {
            let id = ToastId(self.next_id);
            self.next_id = self.next_id.saturating_add(1);
            self.breadcrumb = Some(ToastItem {
                id,
                target_window,
                replacement_key: None,
                kind: ToastKind::Info,
                message,
                created_at: now,
                anim_delay: Duration::ZERO,
                duration: DEFAULT_DURATION,
                dismissed_at: None,
                diagnostic_report_id: None,
            });
            id
        };

        id
    }

    fn push_pending_replacing(
        &mut self,
        target_window: Option<WindowId>,
        key: &'static str,
        message: SharedString,
        now: Instant,
    ) -> ToastId {
        if message.as_ref().trim().is_empty() {
            return ToastId(0);
        }
        // A replaced operation's status is no longer meaningful, even during fade-out.
        self.items.retain(|item| {
            item.target_window != target_window || item.replacement_key != Some(key)
        });
        let id = self.push(target_window, ToastKind::Info, message, Duration::from_secs(60), now);
        if let Some(item) = self.items.back_mut().filter(|item| item.id == id) {
            item.replacement_key = Some(key);
        }
        id
    }

    fn attach_diagnostic(&mut self, toast_id: ToastId, report_id: String) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == toast_id) {
            item.diagnostic_report_id = Some(report_id);
        }
    }

    fn fade_from(item: &ToastItem) -> Instant {
        item.dismissed_at
            .unwrap_or_else(|| item.created_at + item.anim_delay + item.duration)
    }

    fn is_expired(item: &ToastItem, now: Instant) -> bool {
        now.saturating_duration_since(Self::fade_from(item)) >= FADE_OUT
    }

    fn prune_expired(&mut self, now: Instant) {
        while let Some(front) = self.items.front() {
            if !Self::is_expired(front, now) {
                break;
            }
            self.items.pop_front();
        }

        let breadcrumb_expired = self
            .breadcrumb
            .as_ref()
            .is_some_and(|item| Self::is_expired(item, now));
        if breadcrumb_expired {
            self.breadcrumb = None;
        }
    }

    fn next_static_deadline(&self, window_id: WindowId, now: Instant) -> Option<Instant> {
        self.items
            .iter()
            .chain(self.breadcrumb.iter())
            .filter(|item| item.target_window == Some(window_id))
            .filter_map(|item| {
                if Self::is_expired(item, now) {
                    return None;
                }

                let fade_from = Self::fade_from(item);
                if now < fade_from {
                    Some(fade_from)
                } else if now < fade_from + FADE_OUT {
                    None
                } else {
                    Some(now)
                }
            })
            .min()
    }

    fn dismiss(&mut self, id: ToastId, now: Instant) {
        if id.0 == 0 {
            return;
        }
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.dismissed_at.get_or_insert(now);
            return;
        }

        if let Some(item) = self.breadcrumb.as_mut().filter(|item| item.id == id) {
            item.dismissed_at.get_or_insert(now);
        }
    }

    fn resolve(&mut self, id: ToastId, kind: ToastKind, message: SharedString, now: Instant) {
        if id.0 == 0 {
            return;
        }
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.kind = kind;
            if kind != ToastKind::Error {
                item.diagnostic_report_id = None;
            }
            item.message = message;
            item.created_at = now;
            item.anim_delay = Duration::ZERO;
            item.duration = if kind == ToastKind::Error {
                ERROR_DURATION
            } else {
                DEFAULT_DURATION
            };
            // Respect a manually dismissed pending toast when an async job completes.
            return;
        }

        if let Some(item) = self.breadcrumb.as_mut().filter(|item| item.id == id) {
            item.kind = kind;
            if kind != ToastKind::Error {
                item.diagnostic_report_id = None;
            }
            item.message = message;
            item.created_at = now;
            item.anim_delay = Duration::ZERO;
            item.duration = if kind == ToastKind::Error {
                ERROR_DURATION
            } else {
                DEFAULT_DURATION
            };
            // Breadcrumb updates must not silently undo a manual dismissal.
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
        state.placement = placement;
    });
}

pub fn set_stack_direction(cx: &mut App, direction: ToastStackDirection) {
    cx.update_global(|state: &mut ToastState, _cx| {
        state.stack_direction = direction;
    });
}

pub fn set_slide_direction(cx: &mut App, direction: ToastSlideDirection) {
    cx.update_global(|state: &mut ToastState, _cx| {
        state.slide_direction = direction;
    });
}

pub fn set_margin(cx: &mut App, margin: Pixels) {
    set_insets(cx, ToastInsets::all(margin));
}

pub fn set_insets(cx: &mut App, insets: ToastInsets) {
    cx.update_global(|state: &mut ToastState, _cx| {
        state.insets = insets;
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
    push_kind_duration(cx, ToastKind::Info, message, Duration::from_secs(60))
}

pub(crate) fn pending_replacing(cx: &mut App, key: &'static str, message: SharedString) -> ToastId {
    let now = Instant::now();
    let target_window = target_window(cx);
    cx.update_global(|state: &mut ToastState, _cx| {
        state.prune_expired(now);
        state.push_pending_replacing(target_window, key, message, now)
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
            let id = state.push(
                target_window,
                ToastKind::Info,
                message,
                Duration::from_secs(60),
                now,
            );
            id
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

pub fn render_overlay(
    window: &mut Window,
    cx: &App,
    colors: &ThemeColors,
    now: Instant,
    state: &ToastState,
    options: ToastOverlayOptions,
) -> AnyElement {
    let window_id = window.window_handle().window_id();
    if !has_visible_toasts(window_id, now, state) {
        return div().into_any_element();
    }

    let mut any_animating = false;
    let mut outer = div()
        .absolute()
        .inset_0()
        .pt(options.insets.top)
        .pr(options.insets.right)
        .pb(options.insets.bottom)
        .pl(options.insets.left)
        .flex();

    outer = match options.placement {
        ToastPlacement::BottomRight => outer.justify_end().items_end(),
        ToastPlacement::BottomLeft => outer.justify_start().items_end(),
        ToastPlacement::TopRight => outer.justify_end().items_start(),
        ToastPlacement::TopLeft => outer.justify_start().items_start(),
        ToastPlacement::TopCenter => outer.justify_center().items_start(),
        ToastPlacement::BottomCenter => outer.justify_center().items_end(),
    };

    let toast_iter: Box<dyn Iterator<Item = &ToastItem>> = match options.stack_direction {
        ToastStackDirection::Up => Box::new(state.items.iter()),
        ToastStackDirection::Down => Box::new(state.items.iter().rev()),
    };
    let visible_items: Vec<&ToastItem> = toast_iter
        .filter(|item| item.target_window == Some(window_id) && !ToastState::is_expired(item, now))
        .collect();
    let mut layout_items = Vec::with_capacity(visible_items.len());
    for item in visible_items.iter().copied() {
        let visible_from = item.created_at + item.anim_delay;
        let dt = now.saturating_duration_since(visible_from);
        let appear_t = if now < visible_from {
            0.0
        } else {
            (dt.as_secs_f32() / FADE_IN.as_secs_f32()).clamp(0.0, 1.0)
        };

        let fade_from = ToastState::fade_from(item);
        let disappear_t = if now >= fade_from {
            (now.saturating_duration_since(fade_from).as_secs_f32() / FADE_OUT.as_secs_f32())
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        let item_animating =
            visual_animating(now, visible_from, appear_t, fade_from, disappear_t);
        any_animating |= item_animating;
        let disappear_k = ease_out_cubic(disappear_t);

        let opacity = (appear_t * (1.0 - disappear_k)).clamp(0.0, 1.0);
        let enter_slide = (1.0 - ease_out_back(appear_t, 2.35)) * ENTER_SLIDE_PX;
        let exit_slide = ease_in_cubic(disappear_t) * EXIT_SLIDE_PX;

        let toast_id = item.id;
        let diagnostic_report_id = item.diagnostic_report_id.clone();
        let toast_width = width_for_message(item.message.as_ref());
        let shell = shell(colors, item);

        layout_items.push((
            toast_id,
            diagnostic_report_id,
            toast_width,
            shell,
            opacity,
            enter_slide,
            exit_slide,
            item_animating,
            if item.kind == ToastKind::Error {
                ERROR_TOAST_SLOT_H_PX / TOAST_SLOT_H_PX
            } else {
                1.0
            },
        ));
    }

    let occupied_sizes: Vec<f32> = layout_items
        .iter()
        .map(|(_, _, _, _, _, _, _, _, slot_factor)| {
            (TOAST_SLOT_H_PX + TOAST_SPACING_PX) * *slot_factor
        })
        .collect();

    let mut offsets = Vec::with_capacity(layout_items.len());
    match options.placement {
        ToastPlacement::BottomRight | ToastPlacement::BottomLeft | ToastPlacement::BottomCenter => {
            let mut running = 0.0;
            for size in occupied_sizes.iter().rev() {
                offsets.push(running);
                running += *size;
            }
            offsets.reverse();
        }
        ToastPlacement::TopRight | ToastPlacement::TopLeft | ToastPlacement::TopCenter => {
            let mut running = 0.0;
            for size in &occupied_sizes {
                offsets.push(running);
                running += *size;
            }
        }
    }

    let mut lane = div().relative().w(px(TOAST_MAX_WIDTH_PX)).h_full();
    for (index, layout_item) in layout_items.into_iter().enumerate() {
        let (toast_id, diagnostic_report_id, toast_width, shell, opacity, enter_slide, exit_slide, item_animating, _) =
            layout_item;
        let offset = offsets[index];
        let mut toast = div()
            .id(SharedString::from(format!("toast-wrap-{}", toast_id.0)))
            .absolute()
            .w(toast_width)
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |_ev, _window, cx| {
                if let Some(report_id) = diagnostic_report_id.as_deref() {
                    cx.update_global(
                        |state: &mut crate::ui::state::diagnostics::DiagnosticsState, _cx| {
                            state.show_operation_report(report_id);
                        },
                    );
                }
                cx.update_global(|state: &mut ToastState, _cx| {
                    let now = Instant::now();
                    state.prune_expired(now);
                    state.dismiss(toast_id, now);
                });
            });

        toast = match options.placement {
            ToastPlacement::BottomRight => toast.right(px(0.0)).bottom(px(offset)),
            ToastPlacement::BottomLeft => toast.left(px(0.0)).bottom(px(offset)),
            ToastPlacement::TopRight => toast.right(px(0.0)).top(px(offset)),
            ToastPlacement::TopLeft => toast.left(px(0.0)).top(px(offset)),
            ToastPlacement::TopCenter => match options.slide_direction {
                ToastSlideDirection::FromLeft => toast.left(px(0.0)).top(px(offset)),
                ToastSlideDirection::FromRight
                | ToastSlideDirection::FromTop
                | ToastSlideDirection::FromBottom => toast.right(px(0.0)).top(px(offset)),
            },
            ToastPlacement::BottomCenter => match options.slide_direction {
                ToastSlideDirection::FromLeft => toast.left(px(0.0)).bottom(px(offset)),
                ToastSlideDirection::FromRight
                | ToastSlideDirection::FromTop
                | ToastSlideDirection::FromBottom => toast.right(px(0.0)).bottom(px(offset)),
            },
        };

        let translation =
            slide_translation(options.slide_direction, enter_slide + exit_slide);
        let toast = toast
            .child(shell)
            .composite_layer()
            .with_stable_sampled_animation(
                SharedString::from(format!("toast-motion-{}", toast_id.0)),
                AnimationProperty::translation_opacity(Point::default(), translation, 1.0, opacity),
                1.0,
                item_animating,
            );

        lane = lane.child(toast);
    }

    if !any_animating && let Some(deadline) = state.next_static_deadline(window_id, now) {
        window.request_invalidation_at(deadline + TOAST_WAKE_EPSILON, cx);
    }
    outer.child(lane).into_any_element()
}

impl ToastState {
    pub fn overlay_options(&self) -> ToastOverlayOptions {
        ToastOverlayOptions {
            placement: self.placement,
            stack_direction: self.stack_direction,
            slide_direction: self.slide_direction,
            insets: self.insets,
        }
    }

    pub fn has_content(&self) -> bool {
        !self.items.is_empty() || self.breadcrumb.is_some()
    }
}

pub fn has_visible_toasts(window_id: WindowId, now: Instant, state: &ToastState) -> bool {
    state
        .items
        .iter()
        .any(|item| item.target_window == Some(window_id) && !ToastState::is_expired(item, now))
}

pub fn render_breadcrumb_overlay(
    window: &mut Window,
    cx: &App,
    colors: &ThemeColors,
    now: Instant,
    state: &ToastState,
) -> AnyElement {
    let Some(item) = state.breadcrumb.as_ref() else {
        return div().into_any_element();
    };
    let window_id = window.window_handle().window_id();
    if item.target_window != Some(window_id) || ToastState::is_expired(item, now) {
        return div().into_any_element();
    }

    let visible_from = item.created_at + item.anim_delay;
    let dt = now.saturating_duration_since(visible_from);
    let appear_t = if now < visible_from {
        0.0
    } else {
        (dt.as_secs_f32() / FADE_IN.as_secs_f32()).clamp(0.0, 1.0)
    };

    let fade_from = ToastState::fade_from(item);
    let disappear_t = if now >= fade_from {
        (now.saturating_duration_since(fade_from).as_secs_f32() / FADE_OUT.as_secs_f32())
            .clamp(0.0, 1.0)
    } else {
        0.0
    };
    let disappear_k = ease_out_cubic(disappear_t);
    let opacity = (appear_t * (1.0 - disappear_k)).clamp(0.0, 1.0);
    let slide_distance =
        (1.0 - ease_out_back(appear_t, 2.35)) * 16.0 + ease_in_cubic(disappear_t) * 10.0;
    let animating = visual_animating(now, visible_from, appear_t, fade_from, disappear_t);

    let toast = div()
        .absolute()
        .w(width_for_message(item.message.as_ref()))
        .top(px(10.0))
        .child(
            div()
                .max_w(px(TOAST_MAX_WIDTH_PX))
                .min_w(px(TOAST_MIN_WIDTH_PX))
                .child(shell(colors, item)),
        );

    let toast = match state.slide_direction {
        ToastSlideDirection::FromLeft => toast.left(px(0.0)),
        ToastSlideDirection::FromRight
        | ToastSlideDirection::FromTop
        | ToastSlideDirection::FromBottom => toast.right(px(0.0)),
    };
    let translation = slide_translation(state.slide_direction, slide_distance);

    if !animating
        && disappear_t <= 0.0
        && let Some(deadline) = state.next_static_deadline(window_id, now)
    {
        window.request_invalidation_at(deadline + TOAST_WAKE_EPSILON, cx);
    }
    toast
        .composite_layer()
        .with_stable_sampled_animation(
            SharedString::from(format!("toast-breadcrumb-motion-{}", item.id.0)),
            AnimationProperty::translation_opacity(Point::default(), translation, 1.0, opacity),
            1.0,
            animating,
        )
        .into_any_element()
}

pub fn has_visible_breadcrumb(window_id: WindowId, now: Instant, state: &ToastState) -> bool {
    state.breadcrumb.as_ref().is_some_and(|item| {
        item.target_window == Some(window_id) && !ToastState::is_expired(item, now)
    })
}

pub(crate) fn window_content_revision(window_id: WindowId, state: &ToastState) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut has_window_content = false;
    for item in state
        .items
        .iter()
        .filter(|item| item.target_window == Some(window_id))
    {
        has_window_content = true;
        item.id.hash(&mut hasher);
        (item.kind as u8).hash(&mut hasher);
        item.message.hash(&mut hasher);
        item.dismissed_at.hash(&mut hasher);
    }
    if let Some(item) = state
        .breadcrumb
        .as_ref()
        .filter(|item| item.target_window == Some(window_id))
    {
        has_window_content = true;
        item.id.hash(&mut hasher);
        (item.kind as u8).hash(&mut hasher);
        item.message.hash(&mut hasher);
        item.dismissed_at.hash(&mut hasher);
    }
    if has_window_content {
        (state.placement as u8).hash(&mut hasher);
        (state.stack_direction as u8).hash(&mut hasher);
        (state.slide_direction as u8).hash(&mut hasher);
        state.insets.top.hash(&mut hasher);
        state.insets.right.hash(&mut hasher);
        state.insets.bottom.hash(&mut hasher);
        state.insets.left.hash(&mut hasher);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_DURATION, FADE_IN, FADE_OUT, ToastKind, ToastState, has_visible_toasts,
        visual_animating,
    };
    use gpui::{SharedString, WindowId};
    use std::time::{Duration, Instant};

    #[test]
    fn replacement_removes_old_locale_without_touching_other_toasts() {
        let mut state = ToastState::default();
        let now = Instant::now();
        let main = Some(WindowId::from(1));
        let other = Some(WindowId::from(2));
        let key = "language";
        let old = state.push_pending_replacing(main, key, "Saving language".into(), now);
        state.resolve(old, ToastKind::Success, "Language saved".into(), now);
        let unrelated = state.push(main, ToastKind::Info, "Download".into(), DEFAULT_DURATION, now);
        let other_window = state.push_pending_replacing(other, key, "Other window".into(), now);

        let current = state.push_pending_replacing(main, key, "正在保存语言".into(), now);
        state.resolve(old, ToastKind::Success, "Late completion".into(), now);
        state.resolve(current, ToastKind::Success, "语言已保存".into(), now);

        assert_eq!(state.items.len(), 3);
        assert!(state.items.iter().all(|item| item.id != old));
        assert!(state.items.iter().any(|item| item.id == unrelated));
        assert!(state.items.iter().any(|item| item.id == other_window));
        assert!(state.items.iter().any(|item| {
            item.id == current && item.message.as_ref() == "语言已保存"
        }));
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
        let visible_from = now - FADE_IN - Duration::from_millis(1);
        let fade_from = now + Duration::from_secs(2);

        assert!(!visual_animating(
            now,
            visible_from,
            1.0,
            fade_from,
            0.0
        ));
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
            Some(WindowId::from(1)), ToastKind::Info,
            SharedString::from("installing"), Duration::from_secs(60), start,
        );
        let dismissed = start + Duration::from_millis(400);
        state.dismiss(id, dismissed);
        state.resolve(id, ToastKind::Success, SharedString::from("installed"), dismissed);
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
            Some(WindowId::from(1)), ToastKind::Info,
            SharedString::from("first"), DEFAULT_DURATION, now,
        );
        let second = state.push(
            Some(WindowId::from(1)), ToastKind::Info,
            SharedString::from("second"), DEFAULT_DURATION, now,
        );
        state.dismiss(first, now);
        assert!(state.items.iter().find(|item| item.id == first).unwrap().dismissed_at.is_some());
        assert!(state.items.iter().find(|item| item.id == second).unwrap().dismissed_at.is_none());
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
}

fn shell(colors: &ThemeColors, item: &ToastItem) -> impl IntoElement {
    let (accent, icon) = match item.kind {
        ToastKind::Info => (colors.accent, lucide_gpui::icon!(info)),
        ToastKind::Success => (
            hsla(142.0 / 360.0, 0.62, 0.42, 1.0),
            lucide_gpui::icon!(check),
        ),
        ToastKind::Error => (colors.danger, lucide_gpui::icon!(circle_x)),
    };

    let close_id = item.id;
    // Stop propagation: the close click must not open the error diagnostic report.
    let close_button = div()
        .id(SharedString::from(format!("toast-close-{}", close_id.0)))
        .flex_none()
        .w(px(TOAST_CLOSE_HIT_SIZE_PX))
        .h(px(TOAST_CLOSE_HIT_SIZE_PX))
        .rounded(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(colors.text_secondary)
        .hover(|button| {
            button.bg(Hsla { a: 0.16, ..colors.border })
                .text_color(colors.text_primary)
        })
        .child(svg().path(lucide_gpui::icon!(x)).w(px(14.)).h(px(14.)))
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            let now = Instant::now();
            cx.update_global(|state: &mut ToastState, _cx| {
                state.prune_expired(now);
                state.dismiss(close_id, now);
            });
        });

    // Android uses a solid surface and an outline instead of sampling a large shadow region.
    // The desktop overlay retains its existing surface and shadow.
    let android = cfg!(target_os = "android");
    let card = div()
        .id(SharedString::from(format!("toast-{}", item.id.0)))
        .w_full()
        .bg(Hsla {
            a: if android { 1.0 } else { 0.94 },
            ..colors.settings_panel_bg
        })
        .border_1()
        .border_color(Hsla {
            a: if android { 0.52 } else { 0.22 },
            ..colors.border
        });
    #[cfg(not(target_os = "android"))]
    let card = card.shadow(card_shadow());
    card
        .rounded(px(TOAST_RADIUS_PX))
        .px(px(12.))
        .py(px(8.))
        .min_h(px(if item.kind == ToastKind::Error {
            ERROR_TOAST_SLOT_H_PX - 8.0
        } else {
            TOAST_BODY_H_PX
        }))
        .hover(|this| {
            this.bg(Hsla {
                a: if android { 1.0 } else { 0.98 },
                ..colors.settings_panel_bg
            })
        })
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    svg()
                        .path(icon)
                        .w(px(16.))
                        .h(px(16.))
                        .text_color(accent)
                        .opacity(0.92),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(17.))
                                .max_h(px(if item.kind == ToastKind::Error { 42. } else { 20. }))
                                .overflow_hidden()
                                .whitespace_normal()
                                .text_color(colors.text_primary)
                                .child(item.message.clone()),
                        )
                        .when(item.kind == ToastKind::Error, |body| {
                            body.child(
                                div()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors.danger)
                                    .child(t!("Diagnostics.toast.open_details")),
                            )
                        }),
                )
                .child(close_button),
        )
}
