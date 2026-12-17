use crate::{
    AnyTooltip, AnyView, App, Bounds, DispatchPhase, EntityId, HitboxId, LongPressEvent, MouseDownEvent,
    MouseExitEvent, MouseMoveEvent, Pixels, ScrollWheelEvent, Task, TooltipId, TouchPhase, Window,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use crate::window::TooltipTrigger;

use super::interactivity::Interactivity;
use super::state::InteractiveElementState;

const CONTROL_SHOW_DELAY: Duration = Duration::from_millis(220);
const TOOLTIP_SHOW_DELAY: Duration = Duration::from_millis(500);

#[derive(Clone, Copy)]
struct Trigger {
    owner: EntityId,
    anchor: Option<Bounds<Pixels>>,
    passive_hitbox: Option<HitboxId>,
}

impl Trigger {
    fn delay(self) -> Duration {
        if self.anchor.is_some() {
            CONTROL_SHOW_DELAY
        } else {
            TOOLTIP_SHOW_DELAY
        }
    }
}
const HOVERABLE_TOOLTIP_HIDE_DELAY: Duration = Duration::from_millis(500);

pub(crate) struct TooltipBuilder {
    pub(crate) build: Rc<dyn Fn(&mut Window, &mut App) -> AnyView + 'static>,
    pub(crate) hoverable: bool,
}

pub(crate) enum ActiveTooltip {
    WaitingForShow {
        _task: Task<()>,
        passive: Option<TooltipId>,
    },
    Visible {
        tooltip: AnyTooltip,
        is_hoverable: bool,
        passive: Option<TooltipId>,
    },
    WaitingForHide {
        tooltip: AnyTooltip,
        _task: Task<()>,
    },
}

impl ActiveTooltip {
    fn passive_ticket(&self) -> Option<TooltipId> {
        match self {
            Self::WaitingForShow { passive, .. } | Self::Visible { passive, .. } => *passive,
            Self::WaitingForHide { .. } => None,
        }
    }
}

impl Interactivity {
    #[allow(missing_docs)]
    pub fn tooltip(&mut self, build_tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static)
    where
        Self: Sized,
    {
        debug_assert!(
            self.tooltip_builder.is_none(),
            "calling tooltip more than once on the same element is not supported"
        );
        self.tooltip_builder = Some(Box::new(TooltipBuilder {
            build: Rc::new(build_tooltip),
            hoverable: false,
        }));
    }

    #[allow(missing_docs)]
    pub fn hoverable_tooltip(
        &mut self,
        build_tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) where
        Self: Sized,
    {
        debug_assert!(
            self.tooltip_builder.is_none(),
            "calling tooltip more than once on the same element is not supported"
        );
        self.tooltip_builder = Some(Box::new(TooltipBuilder {
            build: Rc::new(build_tooltip),
            hoverable: true,
        }));
    }

    pub(crate) fn sync_active_tooltip(
        &mut self,
        element_state: &mut InteractiveElementState,
        hitbox: Option<HitboxId>,
        window: &mut Window,
    ) {
        if let Some(active_tooltip) = element_state.active_tooltip.as_ref() {
            if self.tooltip_builder.is_some() {
                let long_press = element_state.long_press_tooltip_active.as_ref()
                    .is_some_and(|active| active.get());
                set_tooltip_on_window(active_tooltip, hitbox, long_press, window);
            } else {
                if let Some(long_press_tooltip_active) =
                    element_state.long_press_tooltip_active.as_ref()
                {
                    long_press_tooltip_active.set(false);
                }
                element_state.active_tooltip.take();
            }
        }
    }
}

fn clear_active_tooltip(active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>, window: &mut Window) {
    match active_tooltip.borrow_mut().take() {
        None => {}
        Some(ActiveTooltip::WaitingForShow { .. }) => {}
        Some(ActiveTooltip::Visible { .. }) | Some(ActiveTooltip::WaitingForHide { .. }) => {
            window.redraw_without_view_cache_refresh();
        }
    }
}

fn clear_active_tooltip_if_not_hoverable(
    active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>,
    window: &mut Window,
) {
    let should_clear = match active_tooltip.borrow().as_ref() {
        None => false,
        // GPUI Fast #174: a press/scroll cancels a pending show before
        // it can appear over newly opened content.
        Some(ActiveTooltip::WaitingForShow { .. }) => true,
        Some(ActiveTooltip::Visible { is_hoverable, .. }) => !is_hoverable,
        Some(ActiveTooltip::WaitingForHide { .. }) => false,
    };
    if should_clear {
        // A pending timer has not produced pixels. Stop it without scheduling a frame.
        clear_active_tooltip(active_tooltip, window);
    }
}

pub(crate) fn set_tooltip_on_window(
    active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>,
    hitbox: Option<HitboxId>,
    long_press: bool,
    window: &mut Window,
) {
    let (tooltip, guard_source, passive) = match active_tooltip.borrow().as_ref() {
        Some(ActiveTooltip::WaitingForShow { passive, .. }) => {
            if let (Some(ticket), Some(hitbox)) = (*passive, hitbox) {
                window.bind_passive_tooltip(ticket, hitbox);
            }
            return;
        }
        Some(ActiveTooltip::Visible { tooltip, is_hoverable, passive }) => {
            if let (Some(ticket), Some(hitbox)) = (*passive, hitbox) {
                window.bind_passive_tooltip(ticket, hitbox);
            }
            (tooltip.clone(), !is_hoverable && !long_press, *passive)
        }
        Some(ActiveTooltip::WaitingForHide { tooltip, .. }) => (tooltip.clone(), false, None),
        None => return,
    };
    let trigger = if guard_source {
        let Some(hitbox) = hitbox else {
            clear_active_tooltip(active_tooltip, window);
            return;
        };
        let weak = Rc::downgrade(active_tooltip);
        let view = tooltip.view.entity_id();
        Some(TooltipTrigger {
            hitbox,
            passive,
            on_leave: Rc::new(move |window| {
                // A retained request for a previous tooltip must never cancel
                // a newer tooltip belonging to the same element.
                let Some(active) = weak.upgrade() else { return };
                let current = matches!(
                    active.borrow().as_ref(),
                    Some(ActiveTooltip::Visible { tooltip, .. }) if tooltip.view.entity_id() == view
                );
                if current {
                    window.leave_control_tooltip(view);
                    clear_active_tooltip(&active, window);
                }
            }),
        })
    } else {
        None
    };
    window.set_tooltip_for_trigger(tooltip, trigger);
}

pub(crate) fn register_tooltip_mouse_handlers(
    active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>,
    anchor: Option<Bounds<Pixels>>,
    passive_hitbox: Option<HitboxId>,
    build_tooltip: Rc<dyn Fn(&mut Window, &mut App) -> Option<(AnyView, bool)>>,
    check_is_hovered: Rc<dyn Fn(&Window) -> bool>,
    check_is_hovered_during_prepaint: Rc<dyn Fn(&Window) -> bool>,
    long_press_tooltip_active: Rc<Cell<bool>>,
    window: &mut Window,
) {
    let trigger = Trigger {
        owner: window.current_view(),
        anchor,
        passive_hitbox,
    };
    window.on_mouse_hit_test_transition({
        let active_tooltip = active_tooltip.clone();
        let build_tooltip = build_tooltip.clone();
        let check_is_hovered = check_is_hovered.clone();
        let check_is_hovered_during_prepaint = check_is_hovered_during_prepaint.clone();
        let long_press = long_press_tooltip_active.clone();
        move |event: &MouseMoveEvent, phase, window, cx| {
            if long_press.get() {
                return;
            }
            handle_tooltip_mouse_move(
                trigger,
                window.is_window_active() && event.pressed_button.is_none() && !cx.has_active_drag(),
                &active_tooltip,
                &build_tooltip,
                &check_is_hovered,
                &check_is_hovered_during_prepaint,
                phase,
                window,
                cx,
            )
        }
    });

    window.on_mouse_event({
        let active_tooltip = active_tooltip.clone();
        let build_tooltip = build_tooltip.clone();
        let check_is_hovered = check_is_hovered.clone();
        let check_is_hovered_during_prepaint = check_is_hovered_during_prepaint.clone();
        let long_press_tooltip_active = long_press_tooltip_active.clone();
        move |event: &LongPressEvent, phase, window, cx| {
            if !phase.bubble() {
                return;
            }

            match event.phase {
                TouchPhase::Started if !window.default_prevented() && check_is_hovered(window) => {
                    if show_tooltip(
                        Trigger {
                            owner: trigger.owner,
                            anchor: None,
                            passive_hitbox: None,
                        },
                        false,
                        None,
                        &active_tooltip,
                        &build_tooltip,
                        &check_is_hovered_during_prepaint,
                        Some(long_press_tooltip_active.clone()),
                        window,
                        cx,
                    ) {
                        long_press_tooltip_active.set(true);
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }
                TouchPhase::Ended | TouchPhase::Cancelled
                    if long_press_tooltip_active.replace(false) =>
                {
                    clear_active_tooltip(&active_tooltip, window);
                    cx.stop_propagation();
                }
                TouchPhase::Started
                | TouchPhase::Moved
                | TouchPhase::Ended
                | TouchPhase::Cancelled => {}
            }
        }
    });

    window.on_mouse_event({
        let active_tooltip = active_tooltip.clone();
        move |_: &MouseExitEvent, phase, window: &mut Window, _cx| {
            if phase.bubble() {
                window.tooltip_source = None;
                // A pointer outside the platform window cannot hover either the source or a
                // hoverable tooltip. Cancel delayed-show tasks and remove visible tooltip pixels
                // without invalidating application views.
                clear_active_tooltip(&active_tooltip, window);
            }
        }
    });

    window.on_mouse_event({
        let active_tooltip = active_tooltip.clone();
        move |_: &MouseDownEvent, _phase, window: &mut Window, _cx| {
            window.tooltip_source = None;
            // Only hoverable tooltips can own interaction in their bubble.
            clear_active_tooltip_if_not_hoverable(&active_tooltip, window);
        }
    });

    window.on_mouse_event({
        let active_tooltip = active_tooltip.clone();
        move |_: &ScrollWheelEvent, _phase, window: &mut Window, _cx| {
            window.tooltip_source = None;
            clear_active_tooltip_if_not_hoverable(&active_tooltip, window);
        }
    });
}

fn handle_tooltip_mouse_move(
    trigger: Trigger,
    allow_hover: bool,
    active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>,
    build_tooltip: &Rc<dyn Fn(&mut Window, &mut App) -> Option<(AnyView, bool)>>,
    check_is_hovered: &Rc<dyn Fn(&Window) -> bool>,
    check_is_hovered_during_prepaint: &Rc<dyn Fn(&Window) -> bool>,
    phase: DispatchPhase,
    window: &mut Window,
    cx: &mut App,
) {
    enum Action {
        None,
        CancelShow,
        Leave(EntityId),
        ScheduleShow,
    }

    let action = match active_tooltip.borrow().as_ref() {
        None => {
            if allow_hover && phase.bubble() && check_is_hovered(window) {
                Action::ScheduleShow
            } else {
                Action::None
            }
        }
        Some(ActiveTooltip::WaitingForShow { .. }) => {
            if allow_hover && check_is_hovered(window) {
                Action::None
            } else {
                Action::CancelShow
            }
        }
        Some(ActiveTooltip::Visible {
            tooltip,
            is_hoverable: false,
            ..
        }) if !allow_hover || !check_is_hovered(window) => Action::Leave(tooltip.view.entity_id()),
        Some(ActiveTooltip::Visible { .. }) | Some(ActiveTooltip::WaitingForHide { .. }) => {
            Action::None
        }
    };

    match action {
        Action::None => {}
        Action::CancelShow => {
            active_tooltip.borrow_mut().take();
        }
        Action::Leave(view) => {
            // A prepaint-only hide can strand a tip when the owner is retained
            // and has no other hover style that would schedule a new frame.
            window.leave_control_tooltip(view);
            clear_active_tooltip(active_tooltip, window);
        }
        Action::ScheduleShow => {
            let passive = if let Some(hitbox) = trigger.passive_hitbox {
                let active_tooltip = Rc::downgrade(active_tooltip);
                let Some(ticket) = window.arm_passive_tooltip(hitbox, move |window, ticket, handoff, redraw| {
                    let Some(active) = active_tooltip.upgrade() else { return };
                    if active.borrow().as_ref().and_then(ActiveTooltip::passive_ticket) != Some(ticket) {
                        return;
                    }
                    if handoff {
                        let view = match active.borrow().as_ref() {
                            Some(ActiveTooltip::Visible { tooltip, .. }) => Some(tooltip.view.entity_id()),
                            _ => None,
                        };
                        if let Some(view) = view {
                            window.leave_control_tooltip(view);
                        }
                    }
                    if redraw {
                        clear_active_tooltip(&active, window);
                    } else {
                        active.borrow_mut().take();
                    }
                }) else {
                    return;
                };
                Some(ticket)
            } else {
                None
            };
            let anchor = trigger.anchor.and_then(|fallback| {
                passive.and_then(|ticket| window.passive_tooltip_bounds(ticket)).or(Some(fallback))
            });
            if anchor.is_some_and(|anchor| window.can_handoff_tooltip(anchor)) {
                show_tooltip(
                    trigger,
                    true,
                    passive,
                    active_tooltip,
                    build_tooltip,
                    check_is_hovered_during_prepaint,
                    None,
                    window,
                    cx,
                );
                return;
            }
            let delayed_show_task = window.spawn(cx, {
                // Do not keep a removed trigger alive through its own pending Task.
                let active_tooltip = Rc::downgrade(active_tooltip);
                let build_tooltip = build_tooltip.clone();
                let check_is_hovered_during_prepaint = check_is_hovered_during_prepaint.clone();
                async move |cx| {
                    cx.background_executor().timer(trigger.delay()).await;
                    let Some(active_tooltip) = active_tooltip.upgrade() else {
                        return;
                    };
                    cx.update(|window, cx| {
                        if !matches!(
                            &*active_tooltip.borrow(),
                            Some(ActiveTooltip::WaitingForShow { passive: current, .. }) if *current == passive
                        ) {
                            return;
                        }
                        // A passive lease is rebound only by a committed frame. Never use
                        // the rectangle captured before a scroll, overlay, or relayout.
                        let eligible = passive.map_or_else(
                            || window.is_window_active() && !cx.has_active_drag()
                                && check_is_hovered_during_prepaint(window),
                            |ticket| window.passive_tooltip_still_hovered(ticket, cx),
                        );
                        if !eligible {
                            if let Some(ticket) = passive {
                                window.dismiss_passive_tooltip_ticket(ticket);
                            }
                            active_tooltip.borrow_mut().take();
                            return;
                        }
                        show_tooltip(
                            trigger,
                            false,
                            passive,
                            &active_tooltip,
                            &build_tooltip,
                            &check_is_hovered_during_prepaint,
                            None,
                            window,
                            cx,
                        );
                    })
                    .ok();
                }
            });
            active_tooltip
                .borrow_mut()
                .replace(ActiveTooltip::WaitingForShow {
                    _task: delayed_show_task,
                    passive,
                });
        }
    }
}

fn show_tooltip(
    trigger: Trigger,
    instant: bool,
    passive: Option<TooltipId>,
    active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>,
    build_tooltip: &Rc<dyn Fn(&mut Window, &mut App) -> Option<(AnyView, bool)>>,
    check_is_hovered_during_prepaint: &Rc<dyn Fn(&Window) -> bool>,
    long_press_tooltip_active: Option<Rc<Cell<bool>>>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let new_tooltip = build_tooltip(window, cx).map(|(view, tooltip_is_hoverable)| {
        let anchor = trigger.anchor.and_then(|fallback| {
            passive.and_then(|ticket| window.passive_tooltip_bounds(ticket)).or(Some(fallback))
        });
        if let Some(anchor) = anchor {
            window.begin_control_tooltip(view.entity_id(), anchor, instant);
        }
        let view_id = view.entity_id();
        let weak_active_tooltip = Rc::downgrade(active_tooltip);
        let check_is_hovered_during_prepaint = check_is_hovered_during_prepaint.clone();
        ActiveTooltip::Visible {
            tooltip: AnyTooltip {
                view,
                mouse_position: window.mouse_position(),
                check_visible_and_update: Rc::new(move |tooltip_bounds, window, cx| {
                    if long_press_tooltip_active
                        .as_ref()
                        .is_some_and(|active| active.get())
                    {
                        return true;
                    }
                    let Some(active_tooltip) = weak_active_tooltip.upgrade() else {
                        return false;
                    };
                    if let Some(ticket) = passive {
                        return matches!(
                            active_tooltip.borrow().as_ref(),
                            Some(ActiveTooltip::Visible { tooltip, passive: Some(current), .. })
                                if *current == ticket && tooltip.view.entity_id() == view_id
                        );
                    }
                    handle_tooltip_check_visible_and_update(
                        &active_tooltip,
                        tooltip_is_hoverable,
                        &check_is_hovered_during_prepaint,
                        tooltip_bounds,
                        window,
                        cx,
                    )
                }),
            },
            is_hoverable: tooltip_is_hoverable,
            passive,
        }
    });
    let did_show = new_tooltip.is_some();
    *active_tooltip.borrow_mut() = new_tooltip;
    if !did_show && let Some(ticket) = passive {
        window.dismiss_passive_tooltip_ticket(ticket);
    }
    if did_show {
        // A redraw-only frame may replay an owner whose last prepaint
        // had no tooltip. Revisit just that owner so the new request is
        // actually published, without window.refresh() or idle polling.
        window.notify_interactive_region(trigger.owner, trigger.anchor.unwrap_or_default(), cx);
    }
    did_show
}

fn handle_tooltip_check_visible_and_update(
    active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>,
    tooltip_is_hoverable: bool,
    check_is_hovered: &Rc<dyn Fn(&Window) -> bool>,
    tooltip_bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    enum Action {
        None,
        Hide,
        ScheduleHide(AnyTooltip),
        CancelHide(AnyTooltip),
    }

    let is_hovered = check_is_hovered(window)
        || (tooltip_is_hoverable && tooltip_bounds.contains(&window.mouse_position()));
    let action = match active_tooltip.borrow().as_ref() {
        Some(ActiveTooltip::Visible { tooltip, .. }) => {
            if is_hovered {
                Action::None
            } else if tooltip_is_hoverable {
                Action::ScheduleHide(tooltip.clone())
            } else {
                Action::Hide
            }
        }
        Some(ActiveTooltip::WaitingForHide { tooltip, .. }) => {
            if is_hovered {
                Action::CancelHide(tooltip.clone())
            } else {
                Action::None
            }
        }
        None | Some(ActiveTooltip::WaitingForShow { .. }) => return false,
    };

    match action {
        Action::None => {}
        Action::Hide => clear_active_tooltip(active_tooltip, window),
        Action::ScheduleHide(tooltip) => {
            let delayed_hide_task = window.spawn(cx, {
                let active_tooltip = active_tooltip.clone();
                async move |cx| {
                    cx.background_executor()
                        .timer(HOVERABLE_TOOLTIP_HIDE_DELAY)
                        .await;
                    if active_tooltip.borrow_mut().take().is_some() {
                        cx.update(|window, _cx| window.redraw_without_view_cache_refresh())
                            .ok();
                    }
                }
            });
            active_tooltip
                .borrow_mut()
                .replace(ActiveTooltip::WaitingForHide {
                    tooltip,
                    _task: delayed_hide_task,
                });
        }
        Action::CancelHide(tooltip) => {
            active_tooltip.borrow_mut().replace(ActiveTooltip::Visible {
                tooltip,
                is_hoverable: true,
                passive: None,
            });
        }
    }

    active_tooltip.borrow().is_some()
}
