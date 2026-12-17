use super::*;
use std::{
    cell::RefCell,
    rc::Rc,
};

pub(crate) type AnyMouseListener =
    Box<dyn FnMut(&dyn Any, DispatchPhase, &mut Window, &mut App) + 'static>;

/// Mouse listener storage shared only when a retained frame replays the listener into the next
/// frame. Keeping the callback alive in the currently presented frame is essential: a progressive
/// draw may later be abandoned, and destructive `take()` semantics would otherwise leave the old
/// visible frame with a hitbox but no callback.
#[derive(Clone)]
pub(crate) struct MouseListener {
    event_type: TypeId,
    dispatch_on_unchanged_hit_test: bool,
    callback: MouseCallback,
}

#[derive(Clone)]
enum MouseCallback {
    Dynamic(Rc<RefCell<Option<AnyMouseListener>>>),
    HoverStyle(Rc<HoverStyleRoute>),
}

// The paint-time sample belongs to this retained style route, not to the
// preceding mouse event. An owner may not have repainted yet.
struct HoverStyleRoute {
    hitbox: HitboxId,
    was_hovered: bool,
    owner: Option<EntityId>,
    bounds: Bounds<Pixels>,
    track_hitbox_bounds: bool,
}

impl MouseListener {
    pub(crate) fn new<Event: MouseEvent>(listener: AnyMouseListener) -> Self {
        Self {
            event_type: TypeId::of::<Event>(),
            dispatch_on_unchanged_hit_test: true,
            callback: MouseCallback::Dynamic(Rc::new(RefCell::new(Some(listener)))),
        }
    }

    pub(crate) fn new_hit_test_transition<Event: MouseEvent>(listener: AnyMouseListener) -> Self {
        Self {
            event_type: TypeId::of::<Event>(),
            dispatch_on_unchanged_hit_test: false,
            callback: MouseCallback::Dynamic(Rc::new(RefCell::new(Some(listener)))),
        }
    }

    pub(super) fn handles(&self, event_type: TypeId, hit_test_unchanged: bool) -> bool {
        if self.event_type != event_type {
            return false;
        }
        if event_type == TypeId::of::<MouseMoveEvent>() && hit_test_unchanged {
            self.dispatch_on_unchanged_hit_test
        } else {
            true
        }
    }

    /// Returns whether this is a framework-owned hit-test transition listener for the event.
    ///
    /// Input-modality changes reuse these listeners even when pointer geometry is unchanged, so
    /// hover state can be reconciled without dispatching application MouseMove handlers or forcing
    /// every cached view to refresh.
    pub(super) fn handles_input_modality_transition(&self, event_type: TypeId) -> bool {
        self.event_type == event_type && !self.dispatch_on_unchanged_hit_test
    }

    pub(super) fn new_hover_style(
        hitbox: HitboxId,
        was_hovered: bool,
        owner: Option<EntityId>,
        bounds: Bounds<Pixels>,
        track_hitbox_bounds: bool,
    ) -> Self {
        Self {
            event_type: TypeId::of::<MouseMoveEvent>(),
            dispatch_on_unchanged_hit_test: false,
            callback: MouseCallback::HoverStyle(Rc::new(HoverStyleRoute {
                hitbox, was_hovered, owner, bounds, track_hitbox_bounds,
            })),
        }
    }

    /// Only native routes painted unhovered can be excluded by hitbox identity.
    /// Dynamic handlers and painted-hovered routes require conservative admission.
    pub(super) fn inactive_hover_target(&self) -> Option<HitboxId> {
        match &self.callback {
            MouseCallback::HoverStyle(route) if !route.was_hovered => Some(route.hitbox),
            _ => None,
        }
    }

    #[inline]
    pub(super) fn accepts_phase(&self, phase: DispatchPhase) -> bool {
        phase == DispatchPhase::Capture || matches!(&self.callback, MouseCallback::Dynamic(_))
    }

    #[inline]
    pub(super) fn dispatch(
        &self, event: &dyn Any, phase: DispatchPhase, window: &mut Window, cx: &mut App,
    ) -> bool {
        match &self.callback {
            MouseCallback::Dynamic(listener) => {
                let mut listener = listener.borrow_mut();
                let Some(listener) = listener.as_mut() else { return false; };
                listener(event, phase, window, cx);
            }
            MouseCallback::HoverStyle(route) => {
                if phase == DispatchPhase::Capture
                    && route.hitbox.is_hovered(window) != route.was_hovered
                {
                    if let Some(owner) = route.owner {
                        let bounds = if route.track_hitbox_bounds {
                            window.rendered_hitbox_bounds(route.hitbox).unwrap_or(route.bounds)
                        } else {
                            route.bounds
                        };
                        window.notify_interactive_region(owner, bounds, cx);
                    } else {
                        window.refresh();
                    }
                }
            }
        }
        true
    }
}

#[derive(Clone)]
pub(crate) struct CursorStyleRequest {
    pub(crate) hitbox_id: Option<HitboxId>,
    pub(crate) style: CursorStyle,
}

#[derive(Default, Eq, PartialEq)]
pub(crate) struct HitTest {
    pub(crate) ids: SmallVec<[HitboxId; 8]>,
    pub(crate) hover_hitbox_count: usize,
}

/// A type of window control area that corresponds to the platform window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowControlArea {
    /// An interactive client area that overrides a containing drag region.
    Client,
    /// An area that allows dragging of the platform window.
    Drag,
    /// An area that allows closing the platform window.
    Close,
    /// An area that allows maximizing the platform window.
    Max,
    /// An area that allows minimizing the platform window.
    Min,
}

/// An identifier for a [Hitbox] which also includes [HitboxBehavior].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct HitboxId(pub(super) u64);

impl HitboxId {
    #[cfg(test)]
    pub(in crate::window) fn for_test(value: u64) -> Self {
        Self(value)
    }

    /// Checks if the hitbox with this ID is currently hovered. Except when handling
    /// `ScrollWheelEvent`, this is typically what you want when determining whether to handle mouse
    /// events or paint hover styles.
    ///
    /// See [`Hitbox::is_hovered`] for details.
    pub fn is_hovered(self, window: &Window) -> bool {
        if window.last_input_was_keyboard() || window.scroll_view_hover_suppressed() {
            return false;
        }
        self.hit_test(window)
    }

    /// Checks hover geometry while deliberately ignoring the current input modality.
    pub(crate) fn is_hovered_ignoring_last_input(self, window: &Window) -> bool {
        self.hit_test(window)
    }

    fn hit_test(self, window: &Window) -> bool {
        let hit_test = &window.mouse_hit_test;
        hit_test
            .ids
            .iter()
            .take(hit_test.hover_hitbox_count)
            .any(|id| self == *id)
    }

    /// Checks if the hitbox with this ID contains the mouse and should handle scroll events.
    /// Typically this should be used when handling `ScrollWheelEvent`, and otherwise
    /// `is_hovered` should be used. See the documentation of `Hitbox::is_hovered` for details about
    /// this distinction.
    pub fn should_handle_scroll(self, window: &Window) -> bool {
        window.mouse_hit_test.ids.contains(&self)
    }

    pub(super) fn next(mut self) -> HitboxId {
        HitboxId(self.0.wrapping_add(1))
    }
}

/// A rectangular region that potentially blocks hitboxes inserted prior.
/// See [Window::insert_hitbox] for more details.
#[derive(Clone, Debug, Deref)]
pub struct Hitbox {
    /// A unique identifier for the hitbox.
    pub id: HitboxId,
    /// The bounds of the hitbox.
    #[deref]
    pub bounds: Bounds<Pixels>,
    /// The content mask when the hitbox was inserted.
    pub content_mask: ContentMask<Pixels>,
    /// Flags that specify hitbox behavior.
    pub behavior: HitboxBehavior,
}

impl Hitbox {
    /// Checks if the hitbox is currently hovered. Except when handling `ScrollWheelEvent`, this is
    /// typically what you want when determining whether to handle mouse events or paint hover
    /// styles.
    ///
    /// This can return `false` even when the hitbox contains the mouse, if a hitbox in front of
    /// this sets `HitboxBehavior::BlockMouse` (`InteractiveElement::occlude`) or
    /// `HitboxBehavior::BlockMouseExceptScroll` (`InteractiveElement::block_mouse_except_scroll`).
    ///
    /// Handling of `ScrollWheelEvent` should typically use `should_handle_scroll` instead.
    /// Concretely, this is due to use-cases like overlays that cause the elements under to be
    /// non-interactive while still allowing scrolling. More abstractly, this is because
    /// `is_hovered` is about element interactions directly under the mouse - mouse moves, clicks,
    /// hover styling, etc. In contrast, scrolling is about finding the current outer scrollable
    /// container.
    pub fn is_hovered(&self, window: &Window) -> bool {
        self.id.is_hovered(window)
    }

    /// Checks whether this hitbox would be hovered at `position`, independently of the current
    /// pointer position.
    ///
    /// This performs a fresh hit test against the currently rendered frame and preserves normal
    /// occlusion semantics such as [`HitboxBehavior::BlockMouse`].
    pub fn is_hovered_at(&self, position: Point<Pixels>, window: &Window) -> bool {
        let hit_test = window.rendered_frame.hit_test(position);
        hit_test
            .ids
            .iter()
            .take(hit_test.hover_hitbox_count)
            .any(|id| self.id == *id)
    }

    /// Checks if the hitbox contains the mouse and should handle scroll events. Typically this
    /// should only be used when handling `ScrollWheelEvent`, and otherwise `is_hovered` should be
    /// used. See the documentation of `Hitbox::is_hovered` for details about this distinction.
    ///
    /// This can return `false` even when the hitbox contains the mouse, if a hitbox in front of
    /// this sets `HitboxBehavior::BlockMouse` (`InteractiveElement::occlude`).
    pub fn should_handle_scroll(&self, window: &Window) -> bool {
        self.id.should_handle_scroll(window)
    }
}

/// How the hitbox affects mouse behavior.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum HitboxBehavior {
    /// Normal hitbox mouse behavior, doesn't affect mouse handling for other hitboxes.
    #[default]
    Normal,

    /// All hitboxes behind this hitbox will be ignored and so will have `hitbox.is_hovered() ==
    /// false` and `hitbox.should_handle_scroll() == false`. Typically for elements this causes
    /// skipping of all mouse events, hover styles, and tooltips. This flag is set by
    /// [`InteractiveElement::occlude`].
    ///
    /// For mouse handlers that check those hitboxes, this behaves the same as registering a
    /// bubble-phase handler for every mouse event type:
    ///
    /// ```ignore
    /// window.on_mouse_event(move |_: &EveryMouseEventTypeHere, phase, window, cx| {
    ///     if phase == DispatchPhase::Capture && hitbox.is_hovered(window) {
    ///         cx.stop_propagation();
    ///     }
    /// })
    /// ```
    ///
    /// This has effects beyond event handling - any use of hitbox checking, such as hover
    /// styles and tooltips. These other behaviors are the main point of this mechanism. An
    /// alternative might be to not affect mouse event handling - but this would allow
    /// inconsistent UI where clicks and moves interact with elements that are not considered to
    /// be hovered.
    BlockMouse,

    /// All hitboxes behind this hitbox will have `hitbox.is_hovered() == false`, even when
    /// `hitbox.should_handle_scroll() == true`. Typically for elements this causes all mouse
    /// interaction except scroll events to be ignored - see the documentation of
    /// [`Hitbox::is_hovered`] for details. This flag is set by
    /// [`InteractiveElement::block_mouse_except_scroll`].
    ///
    /// For mouse handlers that check those hitboxes, this behaves the same as registering a
    /// bubble-phase handler for every mouse event type **except** `ScrollWheelEvent`:
    ///
    /// ```ignore
    /// window.on_mouse_event(move |_: &EveryMouseEventTypeExceptScroll, phase, window, cx| {
    ///     if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
    ///         cx.stop_propagation();
    ///     }
    /// })
    /// ```
    ///
    /// See the documentation of [`Hitbox::is_hovered`] for details of why `ScrollWheelEvent` is
    /// handled differently than other mouse events. If also blocking these scroll events is
    /// desired, then a `cx.stop_propagation()` handler like the one above can be used.
    ///
    /// This has effects beyond event handling - this affects any use of `is_hovered`, such as
    /// hover styles and tooltips. These other behaviors are the main point of this mechanism.
    /// An alternative might be to not affect mouse event handling - but this would allow
    /// inconsistent UI where clicks and moves interact with elements that are not considered to
    /// be hovered.
    BlockMouseExceptScroll,
}

/// An identifier for a tooltip.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TooltipId(pub(super) usize);

impl TooltipId {
    /// Checks if the tooltip is currently hovered. Except when handling
    /// `ScrollWheelEvent`, this is typically what you want when determining whether to handle mouse
    /// events or paint hover styles.
    pub fn is_hovered(&self, window: &Window) -> bool {
        window
            .tooltip_bounds
            .as_ref()
            .is_some_and(|tooltip_bounds| {
                tooltip_bounds.id == *self
                    && tooltip_bounds.bounds.contains(&window.mouse_position())
            })
    }
}

pub(crate) struct TooltipBounds {
    pub(super) id: TooltipId,
    pub(super) view: EntityId,
    pub(super) bounds: Bounds<Pixels>,
}

impl HitTest {
    pub(super) fn hovering_tooltip_source(&self, hitbox: HitboxId) -> bool {
        self.tooltip_source_rank(hitbox).is_some()
    }

    pub(super) fn tooltip_source_rank(&self, hitbox: HitboxId) -> Option<usize> {
        self.ids.iter().take(self.hover_hitbox_count).position(|id| *id == hitbox)
    }
}

#[derive(Clone)]
pub(crate) struct TooltipTrigger {
    pub(crate) hitbox: HitboxId,
    pub(crate) passive: Option<TooltipId>,
    pub(crate) on_leave: Rc<dyn Fn(&mut Window)>,
}

#[derive(Clone)]
pub(crate) struct TooltipRequest {
    pub(super) id: TooltipId,
    pub(super) tooltip: AnyTooltip,
    pub(super) trigger: Option<TooltipTrigger>,
}

impl Window {
    /// This method should be called during `prepaint`. You can use
    /// the returned [Hitbox] during `paint` or in an event handler
    /// to determine whether the inserted hitbox was the topmost.
    ///
    /// This method should only be called as part of the prepaint phase of element drawing.
    pub fn insert_hitbox(&mut self, bounds: Bounds<Pixels>, behavior: HitboxBehavior) -> Hitbox {
        self.invalidator.debug_assert_prepaint();

        let bounds = self.visual_bounds(bounds);
        let content_mask = self.visual_content_mask();
        let id = self.next_hitbox_id;
        self.next_hitbox_id = self.next_hitbox_id.next();
        let hitbox = Hitbox {
            id,
            bounds,
            content_mask,
            behavior,
        };
        self.next_frame.hitboxes.push(hitbox.clone());
        hitbox
    }

    /// Set a hitbox which will act as a control area of the platform window.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn insert_window_control_hitbox(&mut self, area: WindowControlArea, hitbox: Hitbox) {
        self.invalidator.debug_assert_paint();
        self.next_frame.window_control_hitboxes.push((area, hitbox));
    }
}
