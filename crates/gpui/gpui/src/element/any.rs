use crate::{
    App, ArenaBox, AvailableSpace, Bounds, Context, ElementId, FocusHandle, InspectorElementId,
    LayoutId, Pixels, Point, Size, Style, Window, with_element_arena,
};
use std::{
    any::{Any, type_name},
    panic,
};

use super::{
    Element, GlobalElementId, IntoElement, Render, RenderOnce,
    lifecycle::{Drawable, ElementObject},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScrollCapture {
    /// Reuse only the sample size from request-layout. No callbacks are carried.
    MeasureRow,
    Row,
    PositionalRow,
    RoundedViewport,
    ClippedRow,
    View,
}

/// An element for rendering components. An implementation detail of the [`IntoElement`] derive macro
/// for [`RenderOnce`]
#[doc(hidden)]
pub struct Component<C: RenderOnce> {
    component: Option<C>,
    #[cfg(debug_assertions)]
    source: &'static core::panic::Location<'static>,
}

impl<C: RenderOnce> Component<C> {
    /// Create a new component from the given RenderOnce type.
    #[track_caller]
    pub fn new(component: C) -> Self {
        Component {
            component: Some(component),
            #[cfg(debug_assertions)]
            source: core::panic::Location::caller(),
        }
    }
}

impl<C: RenderOnce> Element for Component<C> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    #[track_caller]
    #[inline(never)]
    fn into_any(self) -> AnyElement {
        AnyElement::new(self)
    }

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        #[cfg(debug_assertions)]
        return Some(self.source);

        #[cfg(not(debug_assertions))]
        return None;
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let component = &mut self.component;
        request_layout_component(type_name::<C>(), window, cx, &mut |window, cx| {
            let component = component.take().expect("component renders exactly once");
            #[cfg(gpui_hot_reload)]
            return subsecond::HotFn::current(render_component::<C>).call((component, window, cx));
            #[cfg(not(gpui_hot_reload))]
            render_component(component, window, cx)
        })
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        element: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        prepaint_component(type_name::<C>(), element, window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        paint_component(type_name::<C>(), bounds, element, window, cx);
    }
}

#[inline(never)]
fn render_component<C: RenderOnce>(component: C, window: &mut Window, cx: &mut App) -> AnyElement {
    component.render(window, cx).into_any_element()
}

#[inline(never)]
fn request_layout_component(
    name: &'static str,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> (LayoutId, AnyElement) {
    window.with_id(ElementId::Name(name.into()), |window| {
        let mut element = render(window, cx);
        let layout_id = element.request_layout(window, cx);
        (layout_id, element)
    })
}

#[inline(never)]
fn prepaint_component(
    name: &'static str,
    element: &mut AnyElement,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_id(ElementId::Name(name.into()), |window| {
        element.prepaint(window, cx);
    });
}

#[inline(never)]
fn paint_component(
    name: &'static str,
    bounds: Bounds<Pixels>,
    element: &mut AnyElement,
    window: &mut Window,
    cx: &mut App,
) {
    // Component is a lifecycle wrapper only; the rendered child owns every scene primitive.
    window.record_element_traversal_only(bounds, cx);
    window.with_id(ElementId::Name(name.into()), |window| {
        element.paint(window, cx);
    });
}

impl<C: RenderOnce> IntoElement for Component<C> {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// A dynamically typed element that can be used to store any element type.
pub struct AnyElement(ArenaBox<dyn ElementObject>);

impl AnyElement {
    pub(crate) fn new<E>(element: E) -> Self
    where
        E: 'static + Element,
        E::RequestLayoutState: Any,
    {
        let element = with_element_arena(|arena| arena.alloc(|| Drawable::new(element)))
            .map(|element| element as &mut dyn ElementObject);
        AnyElement(element)
    }

    /// Attempt to downcast a reference to the boxed element to a specific type.
    pub fn downcast_mut<T: 'static>(&mut self) -> Option<&mut T> {
        self.0.inner_element().downcast_mut::<T>()
    }

    pub(super) fn collect_passive_paint(&mut self, paint: &mut super::PassiveView, root: bool) -> bool {
        self.0.collect_passive_paint(paint, root)
    }

    pub(crate) fn is_direct_view(&mut self) -> bool {
        self.0.inner_element().is::<crate::ViewElement>()
    }

    /// Inspect the actual built view, not its opaque Entity handle.
    pub(crate) fn can_capture_built_row_view(&mut self) -> bool {
        self.0.built_view_layout().is_some_and(|layout| layout.can_capture_row_view())
    }

    pub(crate) fn can_capture_scroll_paint(&mut self) -> bool {
        self.can_capture_scrolling_subtree(ScrollCapture::Row)
    }

    pub(crate) fn can_capture_scrolling_view(&mut self) -> bool {
        self.can_capture_scrolling_subtree(ScrollCapture::View)
    }

    pub(crate) fn can_capture_scrolling_subtree(&mut self, capture: ScrollCapture) -> bool {
        self.can_capture_scrolling_subtree_with_views(capture, false)
    }

    /// Only the explicitly admitted, already-prepainted visible Entity
    /// row path may descend through built Views. Ordinary buffering and
    /// opaque pre-layout Elements keep the original whitelist.
    pub(crate) fn can_capture_scrolling_subtree_with_views(
        &mut self, capture: ScrollCapture, allow_built_views: bool,
    ) -> bool {
        if allow_built_views && capture == ScrollCapture::Row {
            if let Some(layout) = self.0.built_view_layout() {
                return layout.can_capture_row_view();
            }
        }
        let element = self.0.inner_element();
        if let Some(div) = element.downcast_mut::<crate::Div>() {
            div.can_capture_scrolling_subtree(capture, allow_built_views)
        } else if let Some(div) = element.downcast_mut::<crate::Stateful<crate::Div>>() {
            div.element.can_capture_scrolling_subtree(capture, allow_built_views)
        } else if let Some(canvas) = element.downcast_mut::<crate::Canvas<()>>() {
            canvas.can_capture_scrolling_subtree(capture)
        } else {
            element.is::<crate::SharedString>()
                || element.is::<&'static str>()
                || element.is::<crate::StyledText>()
        }
    }

    /// Request the layout ID of the element stored in this `AnyElement`.
    /// Used for laying out child elements in a parent element.
    pub fn request_layout(&mut self, window: &mut Window, cx: &mut App) -> LayoutId {
        self.0.request_layout(window, cx)
    }

    /// Prepares the element to be painted by storing its bounds, giving it a chance to draw hitboxes and
    /// request autoscroll before the final paint pass is confirmed.
    pub fn prepaint(&mut self, window: &mut Window, cx: &mut App) -> Option<FocusHandle> {
        let focus_assigned = window.next_frame.focus.is_some();

        self.0.prepaint(window, cx);

        if !focus_assigned && let Some(focus_id) = window.next_frame.focus {
            return FocusHandle::for_id(focus_id, &cx.focus_handles);
        }

        None
    }

    /// Paints the element stored in this `AnyElement`.
    pub fn paint(&mut self, window: &mut Window, cx: &mut App) {
        self.0.paint(window, cx);
    }

    /// Performs layout for this element within the given available space and returns its size.
    pub fn layout_as_root(
        &mut self,
        available_space: Size<AvailableSpace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Size<Pixels> {
        let _work = crate::window::element_work::begin_named(
            "root_request_and_compute",
            crate::window::element_work::ElementWorkPhase::Layout,
        );
        self.0.layout_as_root(available_space, window, cx)
    }

    /// Prepaints this element at the given absolute origin.
    /// If any element in the subtree beneath this element is focused, its FocusHandle is returned.
    pub fn prepaint_at(
        &mut self,
        origin: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<FocusHandle> {
        window.with_absolute_element_offset(origin, |window| self.prepaint(window, cx))
    }

    /// Performs layout on this element in the available space, then prepaints it at the given absolute origin.
    /// If any element in the subtree beneath this element is focused, its FocusHandle is returned.
    pub fn prepaint_as_root(
        &mut self,
        origin: Point<Pixels>,
        available_space: Size<AvailableSpace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<FocusHandle> {
        self.layout_as_root(available_space, window, cx);
        window.with_absolute_element_offset(origin, |window| self.prepaint(window, cx))
    }
}

impl Element for AnyElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout_id = self.request_layout(window, cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // This wrapper only forwards into the erased drawable.
        window.record_element_traversal_only(bounds, cx);
        self.paint(window, cx);
    }
}

impl IntoElement for AnyElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }

    fn into_any_element(self) -> AnyElement {
        self
    }
}

/// The empty element, which renders nothing.
pub struct Empty;

impl Render for Empty {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl IntoElement for Empty {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for Empty {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (window.request_layout(Style::default(), None, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}
