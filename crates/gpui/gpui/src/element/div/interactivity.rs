//! Div is the central, reusable element that most GPUI trees will be built from.
//! It functions as a container for other elements, and provides a number of
//! useful features for laying out and styling its children as well as binding
//! mouse events and action handlers. It is meant to be similar to the HTML `<div>`
//! element, but for GPUI.
//!
//! # Build your own div
//!
//! GPUI does not directly provide APIs for stateful, multi step events like `click`
//! and `drag`. We want GPUI users to be able to build their own abstractions for their own needs.
//! However, as a UI framework, we're also obliged to provide some building blocks to make the
//! process of building your own elements easier. For this we have the [`Interactivity`] and the
//! [`StyleRefinement`] structs, as well as several associated traits. Together, these provide the
//! full suite of Dom-like events and Tailwind-like styling that you can use to build your own
//! custom elements. Div is constructed by combining these two systems into an all-in-one element.

use crate::fast::interactivity::Rare;
use crate::{
    App, Bounds, ElementId, Fill, FocusHandle, GlobalElementId, Hitbox, HitboxBehavior,
    InspectorElementId, KeyContext, LayoutId, Pixels, Point, Rgba, SharedString, Size, Style,
    StyleRefinement, Visibility, Window, WindowControlArea,
};
use std::{
    any::{Any, TypeId},
    cell::RefCell,
    rc::Rc,
    sync::Arc,
};

use super::drag_drop::GroupStyle;
use super::drag_drop::{CanDropPredicate, DragListener, DropListener};
use super::event::HoverListenerMode;
use super::event_handlers::{
    ActionListener, ClickListener, KeyDownListener, KeyUpListener, ModifiersChangedListener,
    MouseDownListener, MouseMoveListener, MouseUpListener, ScrollWheelListener,
};
use super::scroll::{ScrollAnchor, ScrollHandle};
use super::state::{ElementClickedState, InteractiveElementState};
use super::style_state::GroupHitboxes;
use super::tooltip::TooltipBuilder;

mod storage;
pub(super) use storage::InteractivityBox;

// Keep a plain hover fill inline. A boxed refinement is much larger than the
// element itself, even when only the background changes.
pub(crate) enum HoverStyle {
    Solid(Rgba),
    Refine(Box<StyleRefinement>),
}

impl From<StyleRefinement> for HoverStyle {
    fn from(mut style: StyleRefinement) -> Self {
        if let Some(Fill::Color(fill)) = style.background.take() {
            if !style.is_some() && fill == fill.solid.into() {
                return Self::Solid(fill.solid);
            }
            style.background = Some(Fill::Color(fill));
        }
        Self::Refine(Box::new(style))
    }
}

// Most frame-arena Divs are decorative. Keep event vectors out of their hot
// record. An actual listener pays for this group instead of a boxed Vec
// header per listener type; its storage is still empty until registered.
#[derive(Default)]
pub(crate) struct InputHandlers {
    pub(crate) drag_over_styles: Vec<(
        TypeId,
        Box<dyn Fn(&dyn Any, &mut Window, &mut App) -> StyleRefinement>,
    )>,
    pub(crate) group_drag_over_styles: Vec<(TypeId, GroupStyle)>,
    pub(crate) mouse_down_listeners: Vec<MouseDownListener>,
    pub(crate) mouse_up_listeners: Vec<MouseUpListener>,
    pub(crate) mouse_move_listeners: Vec<MouseMoveListener>,
    pub(crate) scroll_wheel_listeners: Vec<ScrollWheelListener>,
    pub(crate) key_down_listeners: Vec<KeyDownListener>,
    pub(crate) key_up_listeners: Vec<KeyUpListener>,
    pub(crate) modifiers_changed_listeners: Vec<ModifiersChangedListener>,
    pub(crate) action_listeners: Vec<(TypeId, ActionListener)>,
    pub(crate) drop_listeners: Vec<(TypeId, DropListener)>,
    pub(crate) click_listeners: Vec<ClickListener>,
}

impl InputHandlers {
    fn wants_pointer_target(&self) -> bool {
        !self.mouse_up_listeners.is_empty()
            || !self.mouse_down_listeners.is_empty()
            || !self.mouse_move_listeners.is_empty()
            || !self.click_listeners.is_empty()
            || !self.scroll_wheel_listeners.is_empty()
            || !self.drop_listeners.is_empty()
    }

    pub(super) fn can_move(&self, restore_input: bool, restore_buttons: bool) -> bool {
        self.drag_over_styles.is_empty()
            && self.group_drag_over_styles.is_empty()
            && (restore_buttons || (self.mouse_down_listeners.is_empty()
                && self.mouse_up_listeners.is_empty()))
            && self.mouse_move_listeners.is_empty()
            && self.scroll_wheel_listeners.is_empty()
            && self.key_down_listeners.is_empty()
            && self.key_up_listeners.is_empty()
            && self.modifiers_changed_listeners.is_empty()
            && self.action_listeners.is_empty()
            && self.drop_listeners.is_empty()
            && (restore_input || self.click_listeners.is_empty())
    }
}

/// The interactivity struct. Powers all of the general-purpose interactivity in the `Div` element.
#[derive(Default)]
pub struct Interactivity {
    /// The element ID of the element. In id is required to support a stateful subset of the interactivity such as on_click.
    pub element_id: Option<ElementId>,
    /// Whether the element was clicked. This will only be present after layout.
    pub active: Option<bool>,
    /// Whether the element was hovered. This will only be present after paint if an hitbox was created for the interactive element.
    pub hovered: Option<bool>,
    pub(crate) content_size: Size<Pixels>,
    pub(crate) key_context: Option<KeyContext>,
    pub(crate) focusable: bool,
    pub(crate) keyboard_focus_only: bool,
    pub(crate) tracked_focus_handle: Option<FocusHandle>,
    pub(crate) tracked_scroll_handle: Option<ScrollHandle>,
    pub(crate) scroll_anchor: Rare<ScrollAnchor>,
    pub(crate) scroll_offset: Option<Rc<crate::window::scroll_dependencies::ScrollOffset>>,
    pub(crate) ongoing_scroll: Option<Rc<RefCell<crate::OngoingScroll>>>,
    pub(crate) group: Option<SharedString>,
    /// The base style of the element, before any modifications are applied by focus, active, etc.
    pub base_style: StyleRefinement,
    pub(crate) focus_style: Option<Box<StyleRefinement>>,
    pub(crate) in_focus_style: Option<Box<StyleRefinement>>,
    pub(crate) hover_style: Option<HoverStyle>,
    pub(crate) group_hover_style: Rare<GroupStyle>,
    pub(crate) active_style: Option<Box<StyleRefinement>>,
    pub(crate) group_active_style: Rare<GroupStyle>,
    pub(crate) input: Option<Box<InputHandlers>>,
    pub(crate) can_drop_predicate: Rare<CanDropPredicate>,
    pub(crate) drag_listener: Rare<(Arc<dyn Any>, DragListener)>,
    pub(crate) hover_listener: Rare<Box<dyn Fn(&bool, &mut Window, &mut App)>>,
    pub(crate) hover_listener_mode: HoverListenerMode,
    pub(crate) tooltip_builder: Rare<TooltipBuilder>,
    pub(crate) window_control: Option<WindowControlArea>,
    pub(crate) hitbox_behavior: HitboxBehavior,
    pub(crate) tab_index: Option<isize>,
    pub(crate) tab_group: bool,
    pub(crate) tab_stop: bool,

    #[cfg(any(feature = "inspector", debug_assertions))]
    pub(crate) source_location: Option<&'static core::panic::Location<'static>>,

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) debug_selector: Option<String>,
}

impl Interactivity {
    pub(super) fn input_mut(&mut self) -> &mut InputHandlers {
        self.input.get_or_insert_with(Default::default)
    }

    pub(crate) fn should_insert_hitbox(&self, style: &Style, window: &Window, cx: &App) -> bool {
        self.hitbox_behavior != HitboxBehavior::Normal
            || self.window_control.is_some()
            || style.mouse_cursor.is_some()
            || self.group.is_some()
            || self.scroll_offset.is_some()
            || self.tracked_focus_handle.is_some()
            || self.hover_style.is_some()
            || self.group_hover_style.is_some()
            || self.hover_listener.is_some()
            || self.input.as_deref().is_some_and(InputHandlers::wants_pointer_target)
            || self.drag_listener.is_some()
            || self.tooltip_builder.is_some()
            || window.is_inspector_picking(cx)
    }

    /// Layout this element according to this interactivity state's configured styles.
    pub fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(Style, &mut Window, &mut App) -> LayoutId,
    ) -> LayoutId {
        self.sync_inspector_layout_state(inspector_id, window, cx);

        window.with_optional_element_state::<InteractiveElementState, _>(
            global_id,
            |element_state, window| {
                let mut element_state =
                    element_state.map(|element_state| element_state.unwrap_or_default());

                if let Some(element_state) = element_state.as_ref()
                    && cx.has_active_drag()
                {
                    if let Some(pending_mouse_down) = element_state.pending_mouse_down.as_ref() {
                        *pending_mouse_down.borrow_mut() = None;
                    }
                    if let Some(clicked_state) = element_state.clicked_state.as_ref() {
                        *clicked_state.borrow_mut() = ElementClickedState::default();
                    }
                }

                if self.focusable
                    && self.tracked_focus_handle.is_none()
                    && let Some(element_state) = element_state.as_mut()
                {
                    self.ensure_focus_handle(element_state, cx);
                }

                self.resolve_scroll_offset(element_state.as_mut());

                let style = self.compute_style_internal(None, element_state.as_ref(), window, cx);
                let layout_id = f(style, window, cx);
                (layout_id, element_state)
            },
        )
    }

    pub(super) fn sync_prepaint_state(
        &mut self,
        state: &mut InteractiveElementState,
        hitbox: Option<&Hitbox>,
        window: &mut Window,
    ) {
        self.active = Some(state.clicked_state.as_ref().is_some_and(|state| state.borrow().element));
        self.sync_active_tooltip(state, hitbox.map(|h| h.id), window);
    }

    /// Commit the bounds of this element according to this interactivity state's configured styles.
    pub fn prepaint<R>(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        content_size: Size<Pixels>,
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(&Style, Point<Pixels>, Option<Hitbox>, &mut Window, &mut App) -> R,
    ) -> R {
        self.content_size = content_size;

        self.sync_inspector_prepaint_state(inspector_id, bounds, content_size, window, cx);

        if let Some(focus_handle) = self.tracked_focus_handle.as_ref() {
            window.set_focus_handle(focus_handle, cx);
        }
        window.with_optional_element_state::<InteractiveElementState, _>(
            global_id,
            |element_state, window| {
                let mut element_state =
                    element_state.map(|element_state| element_state.unwrap_or_default());
                let style = self.compute_style_internal(None, element_state.as_ref(), window, cx);

                window.with_element_scale(bounds, style.scale, style.transform_origin, |window| {
                    window.with_text_style(style.text_style().cloned(), |window| {
                        window.with_content_mask(
                            style.overflow_mask(bounds, window.rem_size()),
                            |window| {
                                let hitbox = if self.should_insert_hitbox(&style, window, cx) {
                                    Some(window.insert_hitbox(bounds, self.hitbox_behavior))
                                } else {
                                    None
                                };

                                if let Some(element_state) = element_state.as_mut() {
                                    self.sync_prepaint_state(element_state, hitbox.as_ref(), window);
                                }
                                let scroll_offset =
                                    self.clamp_scroll_position(bounds, &style, window, cx);
                                let input_start = window.next_frame.hitboxes.len();
                                let viewport = self.scroll_offset.as_ref().map(|_| {
                                    window.visual_content_mask()
                                });
                                let clip_epoch = window.next_frame.input_clip_epoch;
                                let visual_scale = window.visual_scale();
                                let result = window.with_scroll_replay_barrier(
                                    window.scroll_row_replay_is_enabled()
                                    && (style.filter_blur.is_some()
                                        || style.transition.is_some()
                                        || self.hover_style.is_some()
                                        || self.group_hover_style.is_some()
                                        || self.active_style.is_some()
                                        || self.group_active_style.is_some()
                                        || self.focus_style.is_some()
                                        || self.in_focus_style.is_some()
                                        || self.input.as_deref().is_some_and(|input| {
                                            !input.drag_over_styles.is_empty()
                                                || !input.group_drag_over_styles.is_empty()
                                        })),
                                    |window| f(&style, scroll_offset, hitbox, window, cx),
                                );
                                if let (Some(viewport), Some(offset)) = (viewport, self.scroll_offset.as_ref()) {
                                    let final_offset = *offset.borrow();
                                    let previous_layers = window.next_frame.layer_input_count();
                                    let layout_owner = crate::fast::layout_key::prepaint_layout_key(window);
                                    // UniformList can resolve a deferred scroll inside the
                                    // callback. Do not publish a false geometry proof.
                                    if final_offset == scroll_offset {
                                        window.next_frame.record_scroll_layer_input(
                                            input_start, viewport, scroll_offset, visual_scale, clip_epoch,
                                        );
                                    } else {
                                        window.next_frame.record_layer_input(input_start, viewport.bounds);
                                    }
                                    window.next_frame.bind_layer_input_owner(previous_layers, layout_owner);
                                }
                                (result, element_state)
                            },
                        )
                    })
                })
            },
        )
    }

    /// Paint this element according to this interactivity state's configured styles and bind the element's mouse and keyboard events.
    pub fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        hitbox: Option<&Hitbox>,
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(&Style, &mut Window, &mut App),
    ) {
        self.hovered = hitbox.map(|hitbox| hitbox.is_hovered(window));
        window.with_optional_element_state::<InteractiveElementState, _>(
            global_id,
            |element_state, window| {
                let mut element_state =
                    element_state.map(|element_state| element_state.unwrap_or_default());

                let style = self.compute_style_internal(hitbox, element_state.as_ref(), window, cx);

                #[cfg(any(feature = "test-support", test))]
                if let Some(debug_selector) = &self.debug_selector {
                    window
                        .next_frame
                        .record_debug_bounds(debug_selector.clone(), window.visual_bounds(bounds));
                }

                self.paint_hover_group_handler(bounds, window, cx);

                if style.visibility == Visibility::Hidden {
                    return (style, element_state);
                }

                let mut tab_group = None;
                if self.tab_group {
                    tab_group = self.tab_index;
                }
                if let Some(focus_handle) = &self.tracked_focus_handle {
                    window.next_frame.tab_stops.insert(focus_handle);
                }

                window.with_element_scale(bounds, style.scale, style.transform_origin, |window| {
                    window.with_element_opacity(style.opacity, |window| {
                        let paint_contents = |window: &mut Window, cx: &mut App| {
                            window.with_text_style(style.text_style().cloned(), |window| {
                                window.with_content_mask(
                                    style.overflow_mask(bounds, window.rem_size()),
                                    |window| {
                                        window.with_tab_group(tab_group, |window| {
                                            if let Some(hitbox) = hitbox {
                                                #[cfg(debug_assertions)]
                                                self.paint_debug_info(
                                                    global_id, hitbox, &style, window, cx,
                                                );

                                                if let Some(drag) = cx.active_drag.as_ref() {
                                                    if let Some(mouse_cursor) = drag.cursor_style {
                                                        window
                                                            .set_window_cursor_style(mouse_cursor);
                                                    }
                                                } else if let Some(mouse_cursor) =
                                                    style.mouse_cursor
                                                {
                                                    window.set_cursor_style(mouse_cursor, hitbox);
                                                }

                                                if let Some(group) = self.group.clone() {
                                                    GroupHitboxes::push(group, hitbox.id, cx);
                                                }

                                                if let Some(area) = self.window_control {
                                                    window.insert_window_control_hitbox(
                                                        area,
                                                        hitbox.clone(),
                                                    );
                                                }

                                                self.paint_mouse_listeners(
                                                    hitbox,
                                                    element_state.as_mut(),
                                                    window,
                                                    cx,
                                                );
                                                self.paint_scroll_listener(
                                                    bounds, hitbox, &style, window, cx,
                                                );
                                            }

                                            self.paint_keyboard_listeners(window, cx);
                                            f(&style, window, cx);

                                            if let Some(_hitbox) = hitbox {
                                                #[cfg(any(
                                                    feature = "inspector",
                                                    debug_assertions
                                                ))]
                                                window.insert_inspector_hitbox(
                                                    _hitbox.id,
                                                    _inspector_id,
                                                    cx,
                                                );

                                                if let Some(group) = self.group.as_ref() {
                                                    GroupHitboxes::pop(group, cx);
                                                }
                                            }
                                        })
                                    },
                                );
                            });
                        };

                        style.paint(bounds, window, cx, paint_contents);
                    });
                });

                (style, element_state)
            },
        );
    }
}


#[cfg(test)]
mod input_tests {
    use super::*;

    #[test]
    fn cold_input_allocation_and_dispatch_permissions() {
        let mut element = Interactivity::default();
        assert!(element.input.is_none());
        let input = element.input_mut();
        assert!(!input.wants_pointer_target());
        assert!(input.can_move(false, false));

        input.mouse_down_listeners.push(Box::new(|_, _, _, _, _| {}));
        assert!(input.wants_pointer_target());
        assert!(!input.can_move(false, false));
        assert!(input.can_move(false, true));

        input.mouse_down_listeners.clear();
        input.click_listeners.push(Rc::new(|_, _, _| {}));
        assert!(input.wants_pointer_target());
        assert!(!input.can_move(false, true));
        assert!(input.can_move(true, false));

        input.key_down_listeners.push(Box::new(|_, _, _, _| {}));
        assert!(!input.can_move(true, true));
    }
}
