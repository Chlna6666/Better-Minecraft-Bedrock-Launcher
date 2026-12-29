use gpui::diagnostics::inspector::InspectorElementId;
use gpui::*;
use std::{
    cell::Cell,
    panic::Location,
    rc::Rc,
    time::{Duration, Instant},
};

mod motion;

#[cfg(test)]
mod close_tests;

const MIN_SCALE: f32 = 0.965;
const OPEN_DURATION: Duration = Duration::from_millis(270);
const CLOSE_DURATION: Duration = Duration::from_millis(140);
const SHEET_OPEN_DURATION: Duration = Duration::from_millis(420);
const SHEET_CLOSE_DURATION: Duration = Duration::from_millis(240);
const SHEET_ENTRY_EASING: Easing = Easing::CubicBezier {
    x1: 0.2,
    y1: 0.8,
    x2: 0.2,
    y2: 1.,
};

pub(crate) fn backdrop_surface(background: Hsla) -> Div {
    const MODAL_BLUR: Pixels = px(4.);
    // Paint a separate optical layer behind the dialog. A softer neutral mask
    // keeps the page recognizable once blur has taken out the busy detail.
    div()
        .absolute()
        .inset_0()
        .background_blur(BackdropBlurStyle::new(MODAL_BLUR).auto_quality())
        .bg(Hsla::from(rgb(0x111820)).alpha(background.a.clamp(0., 54. / 255.)))
}

fn content_scale(progress: f32) -> f32 {
    MIN_SCALE + (1.0 - MIN_SCALE) * progress.clamp(0.0, 1.0)
}

fn dim(background: Hsla, progress: f32) -> Div {
    backdrop_surface(background)
        .occlude()
        .opacity(progress.clamp(0., 1.))
}

/// Fullscreen backdrop that intercepts mouse interaction "outside" a modal.
pub fn backdrop(background: Hsla) -> Div {
    intercepting_backdrop(dim(background, 1.))
}

/// Animated fullscreen backdrop for modal open/close transitions.
pub fn animated_backdrop(background: Hsla, progress: f32) -> Div {
    intercepting_backdrop(dim(background, progress))
}

fn default_content_offset(progress: f32, visible: bool) -> Pixels {
    if visible {
        px((1.0 - progress) * 8.0)
    } else {
        px((1.0 - progress) * 10.0)
    }
}

fn intercepting_backdrop(backdrop: Div) -> Div {
    // `occlude()` already removes all hitboxes behind this fullscreen backdrop from hover testing.
    // Keep click propagation guards for explicit window/global handlers, but do not register a
    // continuous MouseMove callback: underlying element move handlers require their own hitbox to
    // be hovered, so they are already suppressed by the occluding hitbox.
    backdrop
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
}

/// Places `content` on top of a fullscreen modal layer and animates the backdrop
/// and content with the same progress value.
pub fn animated_layer(
    content: impl IntoElement,
    background: Hsla,
    progress: f32,
    visible: bool,
) -> Div {
    let progress = progress.clamp(0.0, 1.0);
    let content_offset = default_content_offset(progress, visible);
    div()
        .absolute()
        .inset_0()
        .child(animated_backdrop(background, progress))
        .child(
            div()
                .absolute()
                .inset_0()
                .p(px(16.0))
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .child(
                    div()
                        .percentage_passthrough()
                        .w_full()
                        .h_full()
                        .max_w(relative(1.0))
                        .max_h(relative(1.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .mt(content_offset)
                        .scale(content_scale(progress))
                        .opacity(progress)
                        .child(content),
                ),
        )
}

/// Places a modal on a stable layout and gives its backdrop and content retained visual tracks.
pub fn retained_layer(
    content: impl IntoElement,
    background: Hsla,
    visible: bool,
    animation_key: &'static str,
    duration: Duration,
) -> AnyElement {
    let (from, to, from_y, to_y, from_scale, to_scale, easing) = if visible {
        (0.0, 1.0, 8.0, 0.0, MIN_SCALE, 1.0, Easing::OutCubic)
    } else {
        (1.0, 0.0, 0.0, 10.0, 1.0, MIN_SCALE, Easing::InCubic)
    };
    let duration = if crate::core::ui_prefs::reduced_motion() {
        Duration::ZERO
    } else {
        duration
    };
    let base_animation = || {
        Animation::from_spec(
            AnimationSpec::new(duration)
                .ease(easing.clone())
                .fill_mode(FillMode::Forwards),
        )
    };
    let animated_backdrop = backdrop_surface(background)
        .with_visual_animation(
            SharedString::from(format!("{animation_key}-backdrop")),
            base_animation().with_property(AnimationProperty::opacity(from, to)),
        )
        .expect("animation declares backdrop opacity");
    let content = div()
        .absolute()
        .inset_0()
        .p(px(16.0))
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .child(
            div()
                .percentage_passthrough()
                .w_full()
                .h_full()
                .max_w(relative(1.0))
                .max_h(relative(1.0))
                .flex()
                .items_center()
                .justify_center()
                .child(content)
                .with_visual_animation(
                    animation_key,
                    base_animation()
                        .with_property(AnimationProperty::translation(
                            point(px(0.0), px(from_y)),
                            point(px(0.0), px(to_y)),
                        ))
                        .with_property(AnimationProperty::scale_opacity(
                            from_scale,
                            to_scale,
                            from,
                            to,
                            TransformOrigin::new(0.5, 0.5),
                        )),
                )
                .expect("animation declares modal translation, scale, and opacity"),
        );

    let backdrop = intercepting_backdrop(div().absolute().inset_0().child(animated_backdrop));
    div()
        .absolute()
        .inset_0()
        .child(backdrop)
        .child(content)
        .into_any_element()
}

pub fn layer(content: impl IntoElement, background: Hsla) -> AnyElement {
    let animated_inner = div()
        .absolute()
        .inset_0()
        .p(px(16.0))
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .child(
            div()
                .percentage_passthrough()
                .w_full()
                .h_full()
                .max_w(relative(1.0))
                .max_h(relative(1.0))
                .flex()
                .items_center()
                .justify_center()
                .child(content),
        )
        .with_visual_animation(
            "modal-layer-content-zoom",
            (if crate::core::ui_prefs::reduced_motion() {
                crate::ui::animation::settled_animation()
            } else {
                crate::ui::animation::ease_out_cubic_motion(OPEN_DURATION)
            })
            .with_property(AnimationProperty::scale_opacity(
                MIN_SCALE,
                1.0,
                0.0,
                1.0,
                TransformOrigin::new(0.5, 0.5),
            )),
        )
        .expect("animation declares presentation properties");

    div()
        .absolute()
        .inset_0()
        .child(backdrop(background))
        .child(animated_inner)
        .into_any_element()
}

/// Shared modal card shell used inside modal layers.
pub fn surface(
    background: Hsla,
    border: Hsla,
    width: Pixels,
    height: Pixels,
    radius: Pixels,
) -> Div {
    div()
        .w(width)
        .h(height)
        .max_w(relative(1.0))
        .max_h(relative(1.0))
        .rounded(radius)
        .bg(background)
        .border_1()
        .border_color(border)
        .overflow_hidden()
        .flex()
        .flex_col()
}

#[derive(Clone)]
pub struct DismissHandle {
    control: Rc<Cell<AnimationControl>>,
}

impl Default for DismissHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl DismissHandle {
    pub fn new() -> Self {
        Self {
            control: Rc::new(Cell::new(AnimationControl::default())),
        }
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.control.get().closing_started_at.is_some()
    }

    /// Starts the closing transition and invalidates only the mounted modal's owning Entity.
    /// Repeated requests retain the original closing deadline and do not schedule another frame.
    pub fn dismiss(&self, cx: &mut App) {
        let mut control = self.control.get();
        if control.closing_started_at.is_some() {
            return;
        }
        control.begin_close(Instant::now());
        self.control.set(control);
        if let Some(owner) = control.owner {
            cx.notify(owner);
        }
    }

    // Synthetic GPUI tests do not drive compositor presentation ticks.
    #[cfg(test)]
    pub(crate) fn finish_requested_close_for_test(&self, frame_time: Instant) -> bool {
        let mut control = self.control.get();
        if control.closing_started_at.is_none() {
            return false;
        }
        control.closing_started_at = frame_time.checked_sub(control.close_duration());
        self.control.set(control);
        true
    }

    fn control(&self) -> Rc<Cell<AnimationControl>> {
        self.control.clone()
    }
}

#[derive(Clone, Copy, Default)]
enum Placement {
    #[default]
    Centered,
    FullWindow,
    RightSheet(Pixels),
}

type SheetKeyHandler = Rc<dyn Fn(&Keystroke, &mut App) -> bool>;
type SheetScrimGuard = Rc<dyn Fn(&App) -> bool>;

/// Optional controls for a dismissible modal's close lifecycle and placement.
#[derive(Default)]
pub struct DismissOptions {
    placement: Placement,
    explicit_close: bool,
    clear_backdrop: bool,
    sheet_key: Option<SheetKeyHandler>,
    sheet_scrim_guard: Option<SheetScrimGuard>,
    handle: Option<DismissHandle>,
    on_cleanup: Option<Rc<dyn Fn(&mut App)>>,
}

impl DismissOptions {
    /// Keep input interception, but show undimmed content for a live background preview.
    #[must_use]
    pub(crate) fn clear_backdrop(mut self) -> Self {
        self.clear_backdrop = true;
        self
    }

    /// A first-run surface fills the window but shares modal keyboard focus.
    #[must_use]
    pub(crate) fn full_window(mut self) -> Self {
        self.placement = Placement::FullWindow;
        self
    }

    /// Centered and full-window flows may require a visible button to dismiss.
    #[must_use]
    pub(crate) fn explicit_close(mut self) -> Self {
        self.explicit_close = true;
        self
    }

    /// A viewport-height sheet fixed to the right edge. Other modals retain the
    /// original centered layout unless they opt in.
    #[must_use]
    pub fn right_sheet(mut self, max_width: Pixels) -> Self {
        self.placement = Placement::RightSheet(max_width);
        self
    }

    #[must_use]
    pub fn on_sheet_key(mut self, handler: SheetKeyHandler) -> Self {
        self.sheet_key = Some(handler);
        self
    }

    #[must_use]
    pub(crate) fn guard_sheet_scrim(mut self, guard: impl Fn(&App) -> bool + 'static) -> Self {
        self.sheet_scrim_guard = Some(Rc::new(guard));
        self
    }

    #[must_use]
    pub fn with_handle(mut self, handle: DismissHandle) -> Self {
        self.handle = Some(handle);
        self
    }

    #[must_use]
    pub fn on_cleanup(mut self, callback: Rc<dyn Fn(&mut App)>) -> Self {
        self.on_cleanup = Some(callback);
        self
    }
}

/// Places a dismissible modal and configures its optional close lifecycle behavior.
#[track_caller]
pub fn dismissible_layer(
    content: impl IntoElement + 'static,
    background: Hsla,
    on_dismiss: Rc<dyn Fn(&mut App)>,
    options: DismissOptions,
) -> AnyElement {
    let source_location = Location::caller();
    let handle = options.handle.unwrap_or_default();
    let on_cleanup = options
        .on_cleanup
        .unwrap_or_else(|| Rc::new(|_: &mut App| {}));
    Dismissible {
        id: source_location.into(),
        content: Some(content),
        placement: options.placement,
        explicit_close: options.explicit_close,
        clear_backdrop: options.clear_backdrop,
        sheet_key: options.sheet_key,
        sheet_scrim_guard: options.sheet_scrim_guard,
        background,
        on_cleanup,
        on_dismiss,
        control: handle.control(),
        source_location,
    }
    .into_any_element()
}

#[derive(Clone, Copy, Debug, Default)]
struct AnimationControl {
    owner: Option<EntityId>,
    right_sheet: bool,
    opened_at: Option<Instant>,
    progress: f32,
    closing_started_at: Option<Instant>,
    closing_from: f32,
}

impl AnimationControl {
    fn close_duration(&self) -> Duration {
        if self.right_sheet {
            SHEET_CLOSE_DURATION
        } else {
            CLOSE_DURATION
        }
    }

    fn begin_close(&mut self, now: Instant) {
        if self.closing_started_at.is_none() {
            if let Some(opened_at) = self.opened_at {
                self.sample(now, opened_at);
            }
            self.closing_started_at = Some(now);
            self.closing_from = self.progress;
        }
    }

    fn sample(&mut self, now: Instant, opened_at: Instant) -> AnimationSample {
        let (progress, animating) = if let Some(started_at) = self.closing_started_at {
            let raw = crate::ui::animation::raw_progress(now, started_at, self.close_duration());
            (
                self.closing_from * (1.0 - crate::ui::animation::ease_in_cubic(raw)),
                raw < 1.0,
            )
        } else {
            let duration = if self.right_sheet {
                SHEET_OPEN_DURATION
            } else {
                OPEN_DURATION
            };
            let raw = crate::ui::animation::raw_progress(now, opened_at, duration);
            let progress = if self.right_sheet {
                SHEET_ENTRY_EASING.sample(raw)
            } else {
                crate::ui::animation::ease_out_cubic(raw)
            };
            (progress, raw < 1.0)
        };
        self.progress = progress.clamp(0.0, 1.0);
        AnimationSample {
            #[cfg(test)]
            progress: self.progress,
            animating,
            close_completed: self.closing_started_at.is_some() && !animating,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct AnimationSample {
    #[cfg(test)]
    progress: f32,
    animating: bool,
    close_completed: bool,
}

struct DismissibleState {
    opened_at: Instant,
    control: Rc<Cell<AnimationControl>>,
    completion_fired: bool,
}

impl DismissibleState {
    fn take_close_completion(&mut self, close_completed: bool) -> bool {
        if !close_completed || self.completion_fired {
            return false;
        }
        self.completion_fired = true;
        true
    }
}

struct Dismissible<E> {
    id: ElementId,
    content: Option<E>,
    placement: Placement,
    explicit_close: bool,
    clear_backdrop: bool,
    sheet_key: Option<SheetKeyHandler>,
    sheet_scrim_guard: Option<SheetScrimGuard>,
    background: Hsla,
    on_cleanup: Rc<dyn Fn(&mut App)>,
    on_dismiss: Rc<dyn Fn(&mut App)>,
    control: Rc<Cell<AnimationControl>>,
    source_location: &'static Location<'static>,
}

impl<E: IntoElement + 'static> IntoElement for Dismissible<E> {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl<E: IntoElement + 'static> Element for Dismissible<E> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        Some(self.source_location)
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let global_id = global_id.expect("Dismissible always supplies an element id");
        let content = self
            .content
            .take()
            .expect("Dismissible layout is requested once per frame");
        let current_control = self.control.clone();
        let reduced = crate::core::ui_prefs::reduced_motion();

        window.with_element_state(global_id, |state, window| {
            let now = window.animation_time();
            let (mut state, focus) = state.unwrap_or_else(|| {
                (
                    DismissibleState {
                        opened_at: now,
                        control: current_control.clone(),
                        completion_fired: false,
                    },
                    FocusScope::enter(window, cx),
                )
            });
            if state.completion_fired {
                state.opened_at = now;
                state.control.set(AnimationControl::default());
                state.completion_fired = false;
            }

            let mut control = state.control.get();
            control.owner = Some(window.current_view());
            control.right_sheet = matches!(self.placement, Placement::RightSheet(_));
            control.opened_at = Some(state.opened_at);
            let sample = control.sample(now, state.opened_at);
            current_control.set(control);
            state.control = current_control.clone();

            let closing = control.closing_started_at.is_some();
            if !closing {
                focus.recover_removed_child(window, cx);
            }
            let mut element = match self.placement {
                placement @ (Placement::Centered | Placement::FullWindow) => {
                    animated_dismissible_layer(
                        content,
                        (!self.clear_backdrop).then_some(self.background),
                        current_control,
                        &focus,
                        reduced,
                        matches!(placement, Placement::FullWindow),
                        self.explicit_close,
                    )
                }
                Placement::RightSheet(max_width) => {
                    // The position of a right sheet also controls its hitboxes.
                    // Relayout its live rectangle rather than translating paint alone.
                    if sample.animating && !reduced {
                        crate::ui::animation::request_layout_frame(window);
                    }
                    let progress = if reduced {
                        f32::from(!closing)
                    } else {
                        control.progress
                    };
                    right_sheet_layer(
                        content,
                        self.background,
                        current_control,
                        &focus,
                        self.sheet_key.clone(),
                        self.sheet_scrim_guard.clone(),
                        max_width.min(window.viewport_size().width).max(px(0.)),
                        progress,
                    )
                }
            }
            .into_any_element();
            let layout_id = element.request_layout(window, cx);

            if state.take_close_completion(sample.close_completed || (reduced && closing)) {
                focus.restore(window, cx);
                let on_cleanup = self.on_cleanup.clone();
                let on_dismiss = self.on_dismiss.clone();
                // Notifications during layout do not schedule another draw. Remove the modal
                // after this frame so its owner can commit a scene without the modal.
                cx.defer(move |cx| {
                    on_cleanup(cx);
                    on_dismiss(cx);
                });
            }

            ((layout_id, element), (state, focus))
        })
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        element.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        element.paint(window, cx);
    }
}

// The two tab stops keep both navigation directions within the dialog, even if its
// body changes from a loading indicator to an interactive form.
#[derive(Clone)]
struct FocusScope {
    start: FocusHandle,
    end: FocusHandle,
    previous: Option<WeakFocusHandle>,
}

impl FocusScope {
    fn enter(window: &mut Window, cx: &mut App) -> Self {
        let start = cx.focus_handle().tab_stop(true);
        let previous = window.focused(cx).map(|f| f.downgrade());
        let target = start.downgrade();
        window.defer(cx, move |window, cx| {
            // Preserve an input that has requested focus during the opening frame.
            if let Some(target) = target.upgrade()
                && !target.contains_focused(window, cx)
            {
                window.focus(&target, cx);
            }
        });
        Self {
            start,
            end: cx.focus_handle().tab_stop(true),
            previous,
        }
    }

    fn recover_removed_child(&self, window: &mut Window, cx: &mut App) {
        let Some(previous) = window.focused(cx) else {
            return;
        };
        if previous == self.start || !self.start.contains(&previous, window) {
            return;
        }
        let previous = previous.downgrade();
        let start = self.start.downgrade();
        // A retry or result transition can retire the clicked control. Only
        // reclaim that stale focus, never focus moved into another overlay.
        window.defer(cx, move |window, cx| {
            let Some(start) = start.upgrade() else {
                return;
            };
            let current = window.focused(cx);
            let still_retired = current.is_none_or(|current| {
                previous.upgrade().as_ref() == Some(&current) && !start.contains(&current, window)
            });
            if still_retired {
                window.focus(&start, cx);
            }
        });
    }

    fn restore(&self, window: &mut Window, cx: &mut App) {
        if self.start.contains_focused(window, cx) {
            if let Some(previous) = self.previous.as_ref().and_then(WeakFocusHandle::upgrade) {
                window.focus(&previous, cx);
            } else {
                window.blur(cx);
            }
        }
    }

    fn advance(&self, reverse: bool, window: &mut Window, cx: &mut App) {
        if reverse {
            if !self.start.is_focused(window) {
                window.focus_prev(cx);
            }
            if self.start.is_focused(window) {
                window.focus(&self.end, cx);
                window.focus_prev(cx);
            }
        } else {
            window.focus_next(cx);
            if self.end.is_focused(window) {
                window.focus(&self.start, cx);
                window.focus_next(cx);
            }
        }
    }
}

/// Keep keyboard navigation inside a modal whose visibility is owned by its caller.
pub(crate) fn retained_dialog_keyboard(
    layer: impl IntoElement,
    key: &'static str,
    visible: bool,
    on_escape: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    if !visible {
        let scope = window.use_keyed_state(key, cx, |_, _| None::<FocusScope>);
        let old = scope.update(cx, |scope, _| scope.take());
        if let Some(old) = old {
            old.restore(window, cx);
        }
        return layer.into_any_element();
    }
    let scope = window.use_keyed_state(key, cx, |_, _| None::<FocusScope>);
    let focus = if let Some(focus) = scope.read(cx).clone() {
        // A running task can replace the focused Cancel button with its result actions.
        // Restore the scope after layout if that retired control leaves no live focus.
        let start = focus.start.downgrade();
        window.defer(cx, move |window, cx| {
            if window.focused(cx).is_none()
                && let Some(start) = start.upgrade()
            {
                window.focus(&start, cx);
            }
        });
        focus
    } else {
        let focus = FocusScope::enter(window, cx);
        scope.update(cx, |value, _| *value = Some(focus.clone()));
        focus
    };
    let keyboard = focus.clone();
    div()
        .absolute()
        .inset_0()
        .track_focus(&focus.start)
        .tab_group()
        .on_key_down(move |event, window, cx| {
            let key = &event.keystroke;
            match key.key.as_str() {
                "escape" => on_escape(cx),
                "tab"
                    if !key.modifiers.alt && !key.modifiers.control && !key.modifiers.platform =>
                {
                    keyboard.advance(key.modifiers.shift, window, cx);
                }
                "k" if key.modifiers.control || key.modifiers.platform => {}
                _ => return,
            }
            cx.stop_propagation();
        })
        .child(layer)
        .child(div().absolute().track_focus(&focus.end))
        .into_any_element()
}

fn animated_dismissible_layer(
    content: impl IntoElement,
    background: Option<Hsla>,
    control: Rc<Cell<AnimationControl>>,
    scope: &FocusScope,
    reduced: bool,
    full_window: bool,
    explicit_close: bool,
) -> Div {
    let (from, to, animation) = motion::transition(control.get(), reduced);
    let handle = DismissHandle { control };
    let keyboard = handle.clone();
    let panel = Rc::new(Cell::new(None::<Bounds<Pixels>>));
    let bounds = panel.clone();
    let scrim = match background {
        Some(background) => motion::backdrop(background, from, to, animation.clone()),
        None => div().absolute().inset_0().occlude(),
    }
        .on_mouse_down(MouseButton::Left, move |event, _, cx| {
            if !explicit_close
                && !full_window
                && panel
                    .get()
                    .is_some_and(|area| !area.contains(&event.position))
            {
                handle.dismiss(cx);
            }
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation());
    let body = div()
        .percentage_passthrough()
        .size_full()
        .max_w_full()
        .max_h_full()
        .flex()
        .items_center()
        .justify_center()
        .on_children_prepainted(move |areas, _, _| bounds.set(areas.first().copied()))
        .child(content)
        .with_visual_animation(
            "dismissible-modal-content",
            animation
                .with_property(AnimationProperty::translation(
                    point(px(0.), px(if full_window { 0. } else { 12. * (1. - from) })),
                    point(px(0.), px(if full_window { 0. } else { 12. * (1. - to) })),
                ))
                .with_property(AnimationProperty::scale_opacity(
                    if full_window { 1. } else { content_scale(from) },
                    if full_window { 1. } else { content_scale(to) },
                    from,
                    to,
                    TransformOrigin::new(0.5, 0.5),
                )),
        )
        .expect("modal uses translation, scale and opacity");
    modal_focus_shell(scope, keyboard, explicit_close)
        .child(scrim)
        .child(
            div()
                .absolute()
                .inset_0()
                .p(px(if full_window { 0. } else { 16. }))
                .flex()
                .items_center()
                .justify_center()
                .child(body),
        )
        .child(div().absolute().track_focus(&scope.end))
}

fn modal_focus_shell(scope: &FocusScope, handle: DismissHandle, explicit_close: bool) -> Div {
    let focus = scope.clone();
    div()
        .absolute()
        .inset_0()
        .track_focus(&scope.start)
        .tab_group()
        .on_key_down(move |event, window, cx| {
            let key = &event.keystroke;
            match key.key.as_str() {
                "escape" => {
                    if !explicit_close {
                        handle.dismiss(cx);
                    }
                }
                "tab"
                    if !key.modifiers.alt && !key.modifiers.control && !key.modifiers.platform =>
                {
                    focus.advance(key.modifiers.shift, window, cx);
                }
                "k" if key.modifiers.control || key.modifiers.platform => {}
                _ => return,
            }
            cx.stop_propagation();
        })
}

fn sheet_position(width: Pixels, progress: f32) -> Pixels {
    width * (0.9 * (1.0 - progress.clamp(0.0, 1.0)))
}

fn right_sheet_layer(
    content: impl IntoElement,
    background: Hsla,
    control: Rc<Cell<AnimationControl>>,
    scope: &FocusScope,
    key_handler: Option<SheetKeyHandler>,
    scrim_guard: Option<SheetScrimGuard>,
    width: Pixels,
    progress: f32,
) -> Div {
    let handle = DismissHandle { control };
    let close = handle.clone();
    let scrim = dim(background, progress)
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            if scrim_guard.as_ref().is_none_or(|allow| allow(cx)) {
                close.dismiss(cx);
            }
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation());
    let sheet = div()
        .absolute()
        .top_0()
        .bottom_0()
        .right(-sheet_position(width, progress))
        .w(width)
        .min_w(px(0.))
        .min_h(px(0.))
        .occlude()
        .opacity(0.4 + 0.6 * progress)
        .child(content);
    modal_focus_shell(scope, handle, false)
        .when_some(key_handler, |shell, handler| {
            shell.on_key_down(move |event, _, cx| {
                if handler(&event.keystroke, cx) {
                    cx.stop_propagation();
                }
            })
        })
        .overflow_hidden()
        .child(scrim)
        .child(sheet)
        .child(div().absolute().track_focus(&scope.end))
}

#[cfg(test)]
mod tests {
    use super::{
        AnimationControl, CLOSE_DURATION, DismissibleState, OPEN_DURATION, SHEET_CLOSE_DURATION,
        SHEET_OPEN_DURATION, sheet_position,
    };
    use gpui::px;
    use std::{
        cell::Cell,
        rc::Rc,
        time::{Duration, Instant},
    };

    #[test]
    fn modal_opens_from_zero_to_one() {
        let opened_at = Instant::now();
        let mut control = AnimationControl::default();

        assert_eq!(control.sample(opened_at, opened_at).progress, 0.0);
        let finished = control.sample(opened_at + OPEN_DURATION, opened_at);
        assert_eq!(finished.progress, 1.0);
        assert!(!finished.animating);
    }

    #[test]
    fn modal_close_reverses_from_current_progress() {
        let opened_at = Instant::now();
        let mut control = AnimationControl::default();
        let halfway = opened_at + OPEN_DURATION / 2;
        let before_close = control.sample(halfway, opened_at).progress;

        control.begin_close(halfway);
        assert_eq!(control.sample(halfway, opened_at).progress, before_close);
        let finished = control.sample(halfway + CLOSE_DURATION, opened_at);
        assert_eq!(finished.progress, 0.0);
        assert!(finished.close_completed);
    }

    #[test]
    fn right_sheet_reverses_from_live_x_without_a_jump() {
        let now = Instant::now();
        let mut control = AnimationControl {
            right_sheet: true,
            opened_at: Some(now),
            ..Default::default()
        };
        assert_eq!(
            sheet_position(px(530.), control.sample(now, now).progress),
            px(477.)
        );
        let interrupt_at = now + SHEET_OPEN_DURATION / 3;
        let live_x = sheet_position(px(530.), control.sample(interrupt_at, now).progress);
        assert!(live_x > px(0.) && live_x < px(477.));
        control.begin_close(interrupt_at);
        assert_eq!(
            sheet_position(px(530.), control.sample(interrupt_at, now).progress),
            live_x
        );
        assert!(
            control
                .sample(interrupt_at + SHEET_CLOSE_DURATION, now)
                .close_completed
        );
    }

    #[test]
    fn repeated_close_does_not_restart_the_animation() {
        let opened_at = Instant::now();
        let mut control = AnimationControl::default();
        control.sample(opened_at + OPEN_DURATION, opened_at);
        let first_close = opened_at + OPEN_DURATION;
        control.begin_close(first_close);
        control.begin_close(first_close + Duration::from_millis(80));

        assert_eq!(control.closing_started_at, Some(first_close));
        assert_eq!(control.closing_from, 1.0);
    }

    #[test]
    fn close_completion_is_consumed_once() {
        let opened_at = Instant::now();
        let mut state = DismissibleState {
            opened_at,
            control: Rc::new(Cell::new(AnimationControl::default())),
            completion_fired: false,
        };

        assert!(state.take_close_completion(true));
        assert!(!state.take_close_completion(true));
    }
}
