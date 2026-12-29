use crate::{
    AnyElement, AnyEntity, AnyWeakEntity, App, Bounds, Context, Element, ElementId, Entity,
    EntityId, GlobalElementId, InspectorElementId, IntoElement, LayoutId, Render, WeakEntity,
    Window,
};
use anyhow::Result;
use crate::layout::LayoutClaimBlocks;
use crate::window::{
    PrepaintStateIndex, RetainedPaintContext, RetainedViewRecord, StateAccessBlocks, ViewRebuild,
    ViewRetentionSlot, ViewSplice,
};
use crate::window::scroll_views::{ScrollBinding, ScrollViewCapture};
use std::{any::TypeId, fmt, ops::Range, rc::Rc};

type RenderViewFn = fn(&mut dyn std::any::Any, AnyWeakEntity, &mut Window, &mut App) -> AnyElement;

/// A dynamically typed renderable entity handle.
///
/// `AnyView` is intentionally only a type-erased handle. Retained ranges and dirty scopes are
/// owned by the window; this type only forwards rendering and identity.
#[derive(Clone, Debug)]
pub struct AnyView {
    entity: AnyEntity,
    render: RenderViewFn,
}

impl<V: Render> From<Entity<V>> for AnyView {
    fn from(value: Entity<V>) -> Self {
        Self {
            entity: value.into_any(),
            render: render_entity::<V>,
        }
    }
}

impl AnyView {
    /// Convert this view to a weak type-erased handle.
    pub fn downgrade(&self) -> AnyWeakView {
        AnyWeakView {
            entity: self.entity.downgrade(),
            render: self.render,
        }
    }

    /// Convert this view to a strongly typed entity handle.
    pub fn downcast<T: 'static>(self) -> Result<Entity<T>, Self> {
        match self.entity.downcast() {
            Ok(entity) => Ok(entity),
            Err(entity) => Err(Self {
                entity,
                render: self.render,
            }),
        }
    }

    /// The runtime type of the backing entity.
    pub fn entity_type(&self) -> TypeId {
        self.entity.entity_type()
    }

    /// The id of the backing entity.
    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }

    #[inline(never)]
    pub(crate) fn render_element(&self, window: &mut Window, cx: &mut App) -> AnyElement {
        let type_name = cx.entities.type_name_for_id(self.entity_id()).unwrap_or("unknown");
        window.record_rendered_view(self.entity_id(), type_name);
        let _work = if crate::window::element_work::enabled() {
            crate::window::element_work::begin_named(
                type_name,
                crate::window::element_work::ElementWorkPhase::Render,
            )
        } else {
            None
        };
        let mut weak = Some(self.entity.downgrade());
        let mut element = None;
        let render = self.render;
        let previous_input_owner = window.input_dependency_owner.replace(self.entity_id());
        cx.update_entity_erased(&self.entity, &mut |entity, cx| {
            let weak = weak
                .take()
                .expect("rendered entity callback must execute exactly once");
            #[cfg(gpui_hot_reload)]
            let rendered = subsecond::HotFn::current(render).call((entity, weak, window, cx));
            #[cfg(not(gpui_hot_reload))]
            let rendered = render(entity, weak, window, cx);
            element = Some(rendered);
        });
        window.input_dependency_owner = previous_input_owner;
        element.expect("rendered entity callback must produce an element")
    }
}

impl PartialEq for AnyView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl Eq for AnyView {}

/// Shared lifecycle proxy for automatically retained rendered entities.
#[doc(hidden)]
pub struct ViewElement {
    view: AnyView,
}

impl ViewElement {
    pub(crate) fn owner(&self) -> EntityId { self.view.entity_id() }
    pub(super) fn handle(&self) -> &AnyView { &self.view }

    #[inline]
    fn new(view: AnyView) -> Self {
        Self { view }
    }

    #[inline]
    fn from_entity<V: Render>(view: Entity<V>) -> Self {
        Self::new(view.into())
    }

}

impl IntoElement for ViewElement {
    type Element = Self;

    #[inline]
    fn into_element(self) -> Self::Element {
        self
    }
}

#[derive(PartialEq)]
pub(crate) struct ViewColumn {
    pub(crate) rows: Vec<EntityId>,
    pub(crate) width: Option<crate::Length>,
    pub(crate) overlay: Option<crate::AbsoluteLength>,
}

/// Native text nodes and the optional backdrop of a passive leaf view.
/// The layout engine owns their measurements. Never retain arena elements.
#[derive(Default)]
pub(crate) struct PassiveView {
    pub(super) fill: Option<(crate::Background, crate::Corners<crate::AbsoluteLength>, crate::BorderStyle)>,
    pub(super) text: Vec<(LayoutId, crate::TextLayout)>,
}

impl PassiveView {
    pub(crate) fn ink(&self, bounds: Bounds<crate::Pixels>, window: &Window, grayscale: bool)
        -> Option<(std::ops::Range<crate::Pixels>, crate::Pixels)>
    {
        let mut ink = crate::Pixels::ZERO..bounds.size.height;
        let mut earliest = crate::Pixels::ZERO;
        for (_, text) in &self.text {
            let (line, top) = text.row_ink(bounds, window, grayscale)?;
            ink.start = ink.start.min(line.start);
            ink.end = ink.end.max(line.end);
            earliest = earliest.min(top);
        }
        Some((ink, earliest))
    }

    pub(crate) fn prepaint(&self, window: &mut Window, cx: &mut App) {
        for (id, text) in &self.text {
            let bounds = window.layout_bounds(*id);
            text.prepaint(bounds, "retained plain text", *id, window, cx);
        }
    }

    pub(crate) fn paint_fill(&self, bounds: Bounds<crate::Pixels>, window: &mut Window) -> bool {
        if let Some((background, corners, border)) = self.fill
            && !window.static_quad_is_outside_clip(bounds)
        {
            let radii = corners.to_pixels(window.rem_size()).clamp_radii_for_quad_size(bounds.size);
            crate::paint_background_fill(window, bounds, background, radii, border);
            true
        } else { false }
    }

    pub(crate) fn paint(&self, bounds: Bounds<crate::Pixels>, window: &mut Window, cx: &mut App) {
        self.paint_fill(bounds, window);
        for (_, text) in &self.text {
            text.paint("retained plain text", window, cx);
        }
    }
}

/// Frame-local state for an automatically retained view.
#[doc(hidden)]
pub struct ViewRequestLayout {
    kind: ViewBody,
    root: LayoutId,
    claims: LayoutClaimBlocks,
    states: StateAccessBlocks,
    pub(crate) rebuild: Option<Rc<ViewRebuild>>,
    splice_safe: bool,
    scroll_read_start: Option<usize>,
    prepared: Option<PreparedView>,
}

enum ViewBody {
    Built(AnyElement),
    Spliced(Box<ViewSplice>),
    Retained {
        record: RetainedViewRecord,
        source: usize,
        scrolled: Option<(u64, ScrollBinding)>,
    },
}

/// All paths reserve the same position before prepainting descendants and
/// publish it only once their paint and scene ranges are known.
struct PreparedView {
    slot: Option<ViewRetentionSlot>,
    descendant_count: usize,
    range: Range<PrepaintStateIndex>,
    context: Rc<RetainedPaintContext>,
    capture: Option<Box<ScrollViewCapture>>,
}

impl ViewRequestLayout {
    /// Only newly built, prepainted subtrees without an independent scroll source qualify.
    pub(crate) fn can_capture_row_view(&mut self) -> bool {
        let ViewBody::Built(element) = &mut self.kind else { return false; };
        matches!(&self.prepared, Some(PreparedView { slot: Some(_), capture: None, .. }))
            && element.can_capture_scrolling_subtree_with_views(crate::ScrollCapture::Row, true)
    }

    pub(crate) fn adopt_prebuilt_layout(
        &mut self, window: &mut Window, claims: &LayoutClaimBlocks, states: &StateAccessBlocks,
    ) -> bool {
        if !matches!(self.kind, ViewBody::Built(_)) || &self.claims != claims || &self.states != states {
            return false;
        }
        let Some(spans) = window.adopt_gap_layout_spans(self.root, claims, states) else {
            return false;
        };
        (self.claims, self.states) = spans;
        true
    }
}

impl Element for ViewElement {
    type RequestLayoutState = ViewRequestLayout;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::View(self.view.entity_id()))
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let entity_id = self.view.entity_id();
        let splice_safe = window.splice_context_supported();
        if let Some(key) = crate::fast::layout_key::layout_key(window) {
            if let Some(prebuilt) = window.take_prebuilt_gap(key, id, entity_id) {
                return prebuilt;
            }
            if let Some((splice, claims, states)) = window.try_splice_view(key, entity_id, id, cx) {
                let root = splice.anchor.layout_root;
                return (root, ViewRequestLayout {
                    root, claims, states,
                    rebuild: splice.anchor.rebuild.clone(), splice_safe, scroll_read_start: None,
                    kind: ViewBody::Spliced(Box::new(splice)), prepared: None,
                });
            }
            if let Some((record, claims, source)) = window.admit_retained_view(key, entity_id, id, cx) {
                let root = record.layout_root;
                return (root, ViewRequestLayout {
                    root, claims, states: window.replay_view_layout_states(&record.layout_state_range),
                    rebuild: record.rebuild.clone(), splice_safe: splice_safe && record.splice_safe,
                    kind: ViewBody::Retained { record, source, scrolled: None },
                    scroll_read_start: None, prepared: None,
                });
            }
        } else {
            #[cfg(feature = "bench-support")]
            crate::diagnostics::retention_miss::record(crate::diagnostics::retention_miss::Miss::ViewNoKey);
        }
        let mut rebuild = window.capture_view_rebuild(&self.view, id);
        let start = window.claim_log_len();
        let states = window.begin_view_element_states();
        let scroll_read_start = window.scroll_row_replay_is_enabled().then(|| cx.entities.state_read_index());
        let previous = cx.entities.set_render_dependency_owner(Some(entity_id));
        let (root, mut element) = window.with_rendered_view(entity_id, |window| {
            let mut element = window.take_rendered_parent(entity_id, id)
                .unwrap_or_else(|| self.view.render_element(window, cx));
            (element.request_layout(window, cx), element)
        });
        let _ = cx.entities.set_render_dependency_owner(previous);
        if splice_safe && let Some(rebuild) = rebuild.as_mut().and_then(Rc::get_mut) {
            let mut paint = PassiveView::default();
            if element.collect_passive_paint(&mut paint, true) {
                rebuild.passive = Some(Box::new(paint));
            } else if let Some(div) = element.downcast_mut::<crate::Div>()
                && let Some((column, _)) = div.view_column()
            {
                rebuild.column = Some(Box::new(column));
            }
        }
        (root, ViewRequestLayout {
            root, claims: LayoutClaimBlocks::request(start..window.claim_log_len()),
            states: window.view_layout_state_range(states), rebuild, splice_safe, scroll_read_start,
            kind: ViewBody::Built(element), prepared: None,
        })
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<crate::Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let entity_id = self.view.entity_id();
        state.splice_safe &= window.splice_context_supported();
        let abandon = if let ViewBody::Spliced(splice) = &mut state.kind
            && !window.can_prepaint_view_splice(splice, bounds)
        {
            window.abandon_view_splice(splice);
            true
        } else {
            false
        };
        window.set_view_id(entity_id);
        let start = window.prepaint_index();
        let key = crate::fast::layout_key::prepaint_layout_key(window);
        let slot = key.map(|key| window.reserve_view_retention(key, entity_id));
        let previous = cx.entities.set_render_dependency_owner(Some(entity_id));
        let (range, context, capture) = window.with_rendered_view(entity_id, |window| {
            let context = window.shared_view_context();
            let first_claim = window.claim_log_len();
            let invalid = match &mut state.kind {
                ViewBody::Built(element) => { element.prepaint(window, cx); None }
                ViewBody::Spliced(splice) if !abandon => { window.prepaint_view_splice(splice, cx); None }
                ViewBody::Spliced(splice) => {
                    #[cfg(feature = "bench-support")]
                    crate::diagnostics::retention_miss::record(crate::diagnostics::retention_miss::Miss::ViewSplicePrepaint);
                    Some(&splice.anchor)
                }
                ViewBody::Retained { record, source, scrolled } => {
                    if window.retained_view_context_matches(record, bounds)
                        && let Some(range) = window.reuse_retained_view_prepaint(record, *source)
                    {
                        return (range, context, None);
                    }
                    if state.splice_safe && bounds != record.bounds
                        && let Some(paint) = window.movable_view(record, &context, cx)
                        && let Some(mut range) = window.reuse_retained_view_prepaint(record, *source)
                    {
                        paint.prepaint(window, cx);
                        range.end = window.prepaint_index();
                        return (range, context, None);
                    }
                    if let Some(key) = key
                        && let Some((range, binding)) = window.prepaint_scrolled_view(
                            key, entity_id, record, &context, bounds, cx,
                        )
                    {
                        *scrolled = Some((key, binding));
                        return (range, context, None);
                    }
                    #[cfg(feature = "bench-support")]
                    crate::diagnostics::retention_miss::record(crate::diagnostics::retention_miss::Miss::ViewPrepaintRebuild);
                    window.release_retained_view(&state.claims);
                    window.cancel_view_layout_states(&state.states);
                    Some(&*record)
                }
            };
            if let Some(record) = invalid {
                // A layout rebuilt in Prepaint cannot vouch for RequestLayout inheritance.
                if window.scroll_view_translation(record, &context, bounds, cx).is_none() {
                    state.rebuild = None;
                }
                state.scroll_read_start = window.scroll_row_replay_is_enabled().then(|| cx.entities.state_read_index());
                state.states = StateAccessBlocks::default();
                let claim_start = window.claim_log_len();
                let mut element = self.view.render_element(window, cx);
                state.claims = window.with_layout_key_of_prepainting_element(|window| {
                    let root = element.request_layout(window, cx);
                    let space = crate::size(
                        crate::AvailableSpace::Definite(bounds.size.width),
                        crate::AvailableSpace::Definite(bounds.size.height),
                    );
                    if root == state.root {
                        // The parent already positioned this node. Do not add its origin twice.
                        if window.relayout_retained_root(root, space, cx) {
                            window.request_animation_frame();
                        }
                        element.prepaint(window, cx);
                        LayoutClaimBlocks::prepaint(claim_start..window.claim_log_len())
                    } else {
                        element.layout_as_root(space, window, cx);
                        let origin = window.layout_bounds(root).origin - window.element_offset();
                        element.prepaint_at(bounds.origin - origin, window, cx);
                        window.request_animation_frame();
                        // The parent still refers to the old root. Never publish claims for it.
                        LayoutClaimBlocks::default()
                    }
                });
                state.kind = ViewBody::Built(element);
            } else {
                state.claims.push_prepaint(first_claim..window.claim_log_len());
            }
            let range = start..window.prepaint_index();
            let capture = match (&mut state.kind, state.scroll_read_start) {
                (ViewBody::Built(element), Some(read_start)) =>
                    window.plan_scroll_view_capture(key, element, &range, bounds, read_start, cx),
                _ => None,
            };
            (range, context, capture)
        });
        let _ = cx.entities.set_render_dependency_owner(previous);
        let descendant_count = slot.as_ref().map_or(0, |s| window.finish_view_retention_scope(s).len());
        state.prepared = Some(PreparedView { slot, descendant_count, range, context, capture });
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<crate::Pixels>,
        state: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let entity_id = self.view.entity_id();
        let previous = cx.entities.set_render_dependency_owner(Some(entity_id));
        let segments = window.next_frame.retained_scene_segments.len();
        let PreparedView { slot, descendant_count, range, context, capture } =
            state.prepared.take().expect("view prepainted before paint");
        window.with_rendered_view(entity_id, |window| {
            let start = window.paint_index();
            let reused = match &mut state.kind {
                ViewBody::Retained { record, source, scrolled } => {
                    if slot.is_none() { return; }
                    if let Some((key, binding)) = scrolled.take() {
                        window.paint_scrolled_view(key, binding, record, &context, cx);
                    } else if bounds != record.bounds {
                        let paint = record.rebuild.as_ref().and_then(|r| r.passive.as_deref());
                        paint.expect("prepainted passive view").paint(bounds, window, cx);
                    } else {
                        window.replay_retained_view_paint(entity_id, record);
                    }
                    window.record_debug_view_cache_status(bounds, crate::window::debug_visualization::ViewCacheDebugStatus::Hit, cx);
                    Some((&*record, *source))
                }
                ViewBody::Spliced(splice) => {
                    window.paint_view_splice(splice, entity_id, cx);
                    None
                }
                ViewBody::Built(element) => {
                    if let Some(capture) = capture {
                        window.paint_scroll_view(*capture, entity_id, element, &range, &context, cx);
                    } else {
                        element.paint(window, cx);
                    }
                    None
                }
            };
            if let Some(slot) = slot {
                let layout_geometry = window.view_layout_geometry(state.root)
                    .expect("view layout exists for paint");
                window.commit_view_retention(&slot, RetainedViewRecord {
                    layout_root: state.root, layout_claims: std::mem::take(&mut state.claims),
                    layout_state_range: std::mem::take(&mut state.states), prepaint_range: range,
                    paint_range: start..window.paint_index(), bounds, descendant_count,
                    layout_geometry,
                    scene_segments: segments..window.next_frame.retained_scene_segments.len(),
                    splice_safe: state.splice_safe && window.splice_paint_context_matches(&context),
                    context, rebuild: state.rebuild.take(),
                }, reused);
            }
        });
        let _ = cx.entities.set_render_dependency_owner(previous);
    }
}

#[inline(never)]
fn render_entity<V: Render>(
    entity: &mut dyn std::any::Any,
    weak: AnyWeakEntity,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let view = entity
        .downcast_mut::<V>()
        .expect("rendered entity type must match its render function");
    let weak = weak
        .downcast::<V>()
        .expect("rendered entity type must match its render function");
    let mut view_cx = Context::new_context(cx, weak);
    view.render(window, &mut view_cx).into_any_element()
}

impl<V: 'static + Render> IntoElement for Entity<V> {
    type Element = ViewElement;

    fn extend_div(div: &mut crate::Div, children: impl Iterator<Item = Self>) {
        div.extend_views(children.map(AnyView::from));
    }

    #[inline]
    fn into_element(self) -> Self::Element {
        ViewElement::from_entity(self)
    }

    #[track_caller]
    #[inline(never)]
    fn into_any_element(self) -> AnyElement {
        <ViewElement as Element>::into_any(ViewElement::from_entity(self))
    }
}

impl IntoElement for AnyView {
    type Element = ViewElement;

    fn extend_div(div: &mut crate::Div, children: impl Iterator<Item = Self>) {
        div.extend_views(children);
    }

    #[inline]
    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

/// A weak, dynamically typed view handle.
#[derive(Clone)]
pub struct AnyWeakView {
    entity: AnyWeakEntity,
    render: RenderViewFn,
}

impl AnyWeakView {
    pub(crate) fn entity_id(&self) -> EntityId {
        self.entity.entity_id
    }

    /// Upgrade to a strong type-erased view handle.
    pub fn upgrade(&self) -> Option<AnyView> {
        Some(AnyView {
            entity: self.entity.upgrade()?,
            render: self.render,
        })
    }
}

impl<V: 'static + Render> From<WeakEntity<V>> for AnyWeakView {
    fn from(view: WeakEntity<V>) -> Self {
        Self {
            entity: view.into(),
            render: render_entity::<V>,
        }
    }
}

impl PartialEq for AnyWeakView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl fmt::Debug for AnyWeakView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyWeakView")
            .field("entity_id", &self.entity.entity_id)
            .finish_non_exhaustive()
    }
}

/// A view that renders nothing.
pub struct EmptyView;

impl Render for EmptyView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        crate::Empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AppContext as _;

    #[gpui::test]
    fn native_div_scroll_reuses_the_view_and_refreshes_click_geometry(cx: &mut crate::TestAppContext) {
        use crate::{
            InteractiveElement, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement, PlatformInput,
            ScrollDelta, ScrollWheelEvent, StatefulInteractiveElement, Styled, div, point, px,
        };
        use std::cell::Cell;

        struct Page {
            builds: Rc<Cell<usize>>,
            clicks: Rc<Cell<usize>>,
        }
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.builds.set(self.builds.get() + 1);
                let clicks = self.clicks.clone();
                div().relative().w(px(200.)).h(px(512.)).flex_shrink_0().child(
                    div().id("target").absolute().left(px(20.)).top(px(128.))
                        .size(px(32.)).bg(crate::red())
                        .hover(|style| style.bg(crate::green()))
                        .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
                )
            }
        }
        struct Scroller(Entity<Page>);
        impl Render for Scroller {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().id("scroller").w(px(200.)).h(px(128.)).overflow_y_scroll()
                    .child(div().child(self.0.clone()))
            }
        }
        let builds = Rc::new(Cell::new(0));
        let clicks = Rc::new(Cell::new(0));
        let executor = cx.executor();
        let (_, cx) = cx.add_window_view(|_, cx| Scroller(cx.new(|_| Page {
            builds: builds.clone(),
            clicks: clicks.clone(),
        })));
        let wheel = |delta| PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(30.), px(71.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        cx.update(|window, app| {
            window.draw(app).clear();
            window.dispatch_event(wheel(-32.), app);
            window.draw(app).clear();
            let after_capture = builds.get();
            window.dispatch_event(wheel(-32.), app);
            window.draw(app).clear();
            assert_eq!(builds.get(), after_capture, "pure scroll must bypass Render");

            let scale = window.scale_factor();
            let scene = window.rendered_frame.scene();
            let red = scene.quads.iter().find(|quad| quad.background == crate::red().into())
                .expect("the translated button leaves hover held during a wheel sequence");
            assert_eq!(red.bounds.origin.y, px(64.).scale(scale));
        });

        cx.run_until_parked();
        executor.advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
        cx.update(|window, app| {
            window.draw(app).clear();
            let scale = window.scale_factor();
            let scene = window.rendered_frame.scene();
            let green = scene.quads.iter().find(|quad| quad.background == crate::green().into())
                .expect("hover returns when the wheel sequence ends");
            assert_eq!(green.bounds.origin.y, px(64.).scale(scale));

            window.dispatch_event(wheel(-16.), app);
            window.draw(app).clear();
            let after_capture = builds.get();
            let position = point(px(30.), px(55.));
            window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left, position, click_count: 1,
                modifiers: Default::default(), first_mouse: false,
            }), app);
            assert!(builds.get() > after_capture, "input restores captured callbacks");
            window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left, position, click_count: 1, modifiers: Default::default(),
            }), app);
            assert_eq!(clicks.get(), 1);
        });
    }

    #[test]
    fn ordinary_view_element_uses_caller_view_identity() {
        let cx = crate::TestAppContext::single();
        cx.update(|cx| {
            let entity = cx.new(|_| EmptyView);
            let id = entity.entity_id();
            let element = ViewElement::from_entity(entity);
            assert_eq!(element.id(), Some(ElementId::View(id)));
        });
    }
}
