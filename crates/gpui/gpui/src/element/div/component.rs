use crate::{
    AnyElement, App, Bounds, Display, Element, ElementId, Fill, GlobalElementId,
    Hitbox, HitboxBehavior, ImageCacheProvider,
    InspectorElementId, IntoElement, LayoutId, Overflow, ParentElement, Pixels, Point, ScrollCapture, Style,
    StyleRefinement, Styled, Visibility, Window, point,
};
use smallvec::SmallVec;
use refineable::Refineable as _;
use crate::window::scroll_views::TrackedScrollRange;

#[cfg(feature = "stacker")]
type StackSafe<T> = stacksafe::StackSafe<T>;
#[cfg(not(feature = "stacker"))]
type StackSafe<T> = T;

use super::event::{InteractiveElement, StatefulInteractiveElement};
use super::interactivity::{HoverStyle, Interactivity, InteractivityBox};

/// Construct a new [`Div`] element.
#[track_caller]
pub fn div() -> Div {
    #[allow(unused_mut)]
    let mut interactivity = InteractivityBox::new();
    #[cfg(any(feature = "inspector", debug_assertions))]
    {
        interactivity.source_location = Some(core::panic::Location::caller());
    }
    Div {
        interactivity,
        source_location: core::panic::Location::caller(),
        children: SmallVec::default(),
        views: Box::default(),
        prepaint_listener: None,
        image_cache: None,
    }
}

/// A [`Div`] element, the all-in-one element for building complex UIs in GPUI.
///
/// Divs created during a draw use the frame arena and must not be stored across frame clears.
/// Outside a draw their interaction state is heap-owned; child [`AnyElement`] values still follow
/// their own arena lifetime.
pub struct Div {
    interactivity: InteractivityBox,
    source_location: &'static core::panic::Location<'static>,
    children: SmallVec<[StackSafe<AnyElement>; 2]>,
    // The leading homogeneous run retains real handles until this Div is
    // requested. A parent-only publication can inspect it without allocating
    // a full Drawable and request/prepaint state for every unchanged view.
    views: Box<[crate::AnyView]>,
    prepaint_listener: Option<Box<dyn Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static>>,
    image_cache: Option<Box<dyn ImageCacheProvider>>,
}

impl Div {
    pub(in crate::element) fn extend_views(&mut self, views: impl Iterator<Item = crate::AnyView>) {
        if self.children.is_empty() && self.views.is_empty()
            && self.interactivity.base_style.flex_direction == Some(crate::FlexDirection::Column)
            && views.size_hint().0 > 1
        {
            self.views = views.collect();
        } else {
            self.extend(views.map(IntoElement::into_any_element));
        }
    }

    fn materialize_views(&mut self) {
        if self.views.is_empty() { return; }
        let tail = std::mem::take(&mut self.children);
        let views = std::mem::take(&mut self.views).into_vec();
        self.extend(views.into_iter().map(IntoElement::into_any_element));
        self.children.extend(tail);
    }

    // A single retained View can own all of the moving paint through any
    // number of layout-only Divs. A wrapper with its own paint, input or
    // clipping would need its own position update and breaks this proof.
    fn scroll_child_view(&mut self, window: &Window, cx: &App) -> Option<crate::EntityId> {
        let mut container = self;
        loop {
            let [child] = container.children.as_mut_slice() else {
                return None;
            };
            if let Some(view) = child.downcast_mut::<crate::ViewElement>() {
                return match view.id() {
                    Some(ElementId::View(id)) => Some(id),
                    _ => None,
                };
            }
            let wrapper = child.downcast_mut::<Self>()?;
            if wrapper.prepaint_listener.is_some()
                || wrapper.interactivity.element_id.is_some()
                || !wrapper.interactivity_is_reconciliation_transparent()
            {
                return None;
            }
            let mut style = Style::default();
            style.refine(&wrapper.interactivity.base_style);
            if style.background.is_some()
                || style.mouse_cursor.is_some()
                || !style_is_reconciliation_transparent(&style, window, cx)
            {
                return None;
            }
            container = wrapper;
        }
    }

    /// All coordinates and clips emitted by these built-in children can be
    /// projected from an overscanned row into its actual viewport.
    pub(crate) fn can_capture_scrolling_subtree(
        &mut self, capture: ScrollCapture, allow_built_views: bool,
    ) -> bool {
        self.materialize_views();
        let base = &self.interactivity.base_style;
        let descendants = if capture == ScrollCapture::RoundedViewport && clips_content(base) {
            ScrollCapture::ClippedRow
        } else {
            capture
        };
        self.prepaint_listener.is_none()
            && self.interactivity_can_move(capture)
            && (descendants != ScrollCapture::ClippedRow
                || (self.interactivity.hover_style.is_none() && base.mouse_cursor.is_none()))
            && capture_style(base, capture)
            && match &self.interactivity.hover_style {
                Some(HoverStyle::Refine(style)) => capture_style(style, capture),
                _ => true,
            }
            && self.interactivity.active_style.as_deref().is_none_or(|style| capture_style(style, capture))
            && self.children.iter_mut().all(|child|
                child.can_capture_scrolling_subtree_with_views(descendants, allow_built_views))
    }

    /// Animate this leaf decoration's top/bottom presentation offsets in logical pixels.
    ///
    /// Each pair is `[top, bottom]` relative to stable final layout. This returns an animation
    /// wrapper without child/style mutation methods, so the validated shape stays a single Quad.
    /// Layout, hit targets and ancestor clips do not animate. Nominal corner radii stay fixed;
    /// effective radii are limited to half the shortest presented side for very short shapes.
    /// The animation's existing timing, fill and retarget policies apply.
    ///
    /// # Errors
    /// Returns `InvalidQuadGeometryTarget` for children, event/state styles, shadows, filters or
    /// image-cache hooks; returns `LayoutDrivenProperty` for a layout-driven animation.
    pub fn with_vertical_edges_animation(
        self,
        id: impl Into<ElementId>,
        animation: crate::Animation,
        from: [Pixels; 2],
        to: [Pixels; 2],
    ) -> Result<impl IntoElement, crate::VisualAnimationError> {
        use crate::AnimationExt;
        let style = &self.interactivity.base_style;
        if !self.children.is_empty() || !self.views.is_empty()
            || self.prepaint_listener.is_some()
            || !self.interactivity_is_reconciliation_transparent()
            || style
                .box_shadow
                .as_ref()
                .is_some_and(|shadows| !shadows.is_empty())
            || style.background_blur.is_some()
            || style.filter_blur.is_some()
        {
            return Err(crate::VisualAnimationError::InvalidQuadGeometryTarget);
        }
        self.with_visual_animation(
            id,
            animation.with_property(crate::AnimationProperty::vertical_edges(from, to)),
        )
    }

    /// Add a listener to be called when the children of this `Div` are prepainted.
    /// This allows you to store the [`Bounds`] of the children for later use.
    pub fn on_children_prepainted(
        mut self,
        listener: impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.prepaint_listener = Some(Box::new(listener));
        self
    }

    /// Add an image cache at the location of this div in the element tree.
    pub fn image_cache(mut self, cache: impl ImageCacheProvider) -> Self {
        self.image_cache = Some(Box::new(cache));
        self
    }

    /// Returns whether this `Div` has no paint-time interactivity of its own.
    ///
    /// Hitbox-producing state is checked again after prepaint; this predicate covers the remaining
    /// keyboard/action/tab and state-style paths that can mutate the dispatch tree without a hitbox.
    fn interactivity_is_reconciliation_transparent(&self) -> bool {
        self.interactivity.hover_style.is_none() && self.interactivity_can_move(ScrollCapture::Row)
    }

    // The resolved layout style already includes every base refinement. A static
    // container can reuse its fill and text refinements for both subsequent walks.
    // Hover-only leaves still get a hitbox and use normal paint when hovered.
    fn paint_fill(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let style = &self.interactivity.base_style;
        if let Some(background) = style.background.as_ref().and_then(Fill::color)
            && !background.is_transparent()
        {
            if !window.static_quad_is_outside_clip(bounds) {
                let mut corners = crate::Corners::<crate::AbsoluteLength>::default();
                corners.refine(&style.corner_radii);
                let radii = corners.to_pixels(window.rem_size()).clamp_radii_for_quad_size(bounds.size);
                crate::paint_background_fill(
                    window,
                    bounds,
                    background,
                    radii,
                    style.border_style.unwrap_or_default(),
                );
            }
        } else if self.interactivity.hover_style.is_none()
            && style.text.as_ref().is_none_or(|text| !text.is_some())
        {
            window.record_element_traversal_only(bounds, cx);
        }
    }

    pub(crate) fn column_view(&mut self, index: usize) -> Option<crate::AnyView> {
        if let Some(view) = self.views.get(index) { return Some(view.clone()); }
        Some(self.children.get_mut(index - self.views.len())?.downcast_mut::<crate::ViewElement>()?.handle().clone())
    }

    pub(crate) fn column_row_owner(&mut self, index: usize) -> Option<crate::EntityId> {
        if let Some(view) = self.views.get(index) { return Some(view.entity_id()); }
        Some(self.children.get_mut(index - self.views.len())?.downcast_mut::<crate::ViewElement>()?.owner())
    }

    /// Check the column and its optional final overlay separately from row
    /// identity. A caller must still check every supplied row is an entity.
    pub(crate) fn view_column_shape(
        &mut self,
    ) -> Option<(usize, Option<crate::Length>, Option<crate::AbsoluteLength>, Option<crate::Background>)> {
        let plain = |div: &Div| div.interactivity.element_id.is_none()
            && div.interactivity_is_reconciliation_transparent() && div.prepaint_listener.is_none()
            && div.image_cache.is_none();
        let style = &self.interactivity.base_style;
        if self.views.len() + self.children.len() < 2 || style.flex_direction != Some(crate::FlexDirection::Column)
            || style.position.is_some_and(|p| p != crate::Position::Relative) || !plain(self)
        {
            return None;
        }
        let mut expected = StyleRefinement::default();
        expected.display = Some(Display::Flex);
        expected.flex_direction = style.flex_direction;
        expected.position = style.position;
        expected.size.width = style.size.width;
        if *style != expected { return None; }
        let count = self.views.len() + self.children.len();
        let width = style.size.width;
        let Some(last) = self.children.last_mut() else { return Some((count, width, None, None)); };
        if last.downcast_mut::<crate::ViewElement>().is_some() {
            return Some((count, width, None, None));
        }
        let div = last.downcast_mut::<Div>()?;
        let fill = &div.interactivity.base_style;
        if !plain(div) || !div.children.is_empty() || !div.views.is_empty()
            || fill.position != Some(crate::Position::Absolute) { return None; }
        let mut shape = StyleRefinement::default();
        shape.position = fill.position;
        let crate::Length::Definite(crate::DefiniteLength::Absolute(overlay)) = fill.size.width? else { return None; };
        shape.inset.top = Some(crate::px(0.).into());
        shape.inset.bottom = shape.inset.top;
        shape.inset.left = shape.inset.top;
        shape.size.width = fill.size.width;
        shape.background = fill.background.clone();
        if *fill != shape { return None; }
        let color = shape.background.take()?.color().filter(|c| !c.is_transparent())?;
        Some((count - 1, width, Some(overlay), Some(color)))
    }

    /// Cold admission records the identity of each original row.
    pub(crate) fn view_column(&mut self) -> Option<(crate::ViewColumn, Option<crate::Background>)> {
        let (count, width, overlay, color) = self.view_column_shape()?;
        let mut rows = Vec::with_capacity(count);
        rows.extend(self.views.iter().map(crate::AnyView::entity_id));
        for i in self.views.len()..count { rows.push(self.column_row_owner(i)?); }
        Some((crate::ViewColumn { rows, width, overlay }, color))
    }

    pub(in crate::element) fn collect_passive_paint(
        &mut self, layout: &DivLayout, paint: &mut crate::PassiveView, root: bool,
    ) -> bool {
        let base = &self.interactivity.base_style;
        if !layout.direct || layout.direct_rect_clip || self.interactivity.hover_style.is_some()
            || base.text.as_ref().is_some_and(|text| text.is_some())
        {
            return false;
        }
        if let Some(background) = base.background.as_ref().and_then(Fill::color)
            && !background.is_transparent()
        {
            if !root { return false; }
            let mut corners = crate::Corners::<crate::AbsoluteLength>::default();
            corners.refine(&base.corner_radii);
            paint.fill = Some((background, corners, base.border_style.unwrap_or_default()));
        }
        self.children.iter_mut().all(|child| child.collect_passive_paint(paint, false))
    }

    fn interactivity_can_move(&self, capture: ScrollCapture) -> bool {
        let interactivity = &self.interactivity;
        let restore_input = capture == ScrollCapture::View;
        let restore_buttons = capture == ScrollCapture::PositionalRow;
        interactivity.hitbox_behavior == HitboxBehavior::Normal
            && interactivity.key_context.is_none()
            && !interactivity.focusable
            && interactivity.tracked_focus_handle.is_none()
            && interactivity.tracked_scroll_handle.is_none()
            && interactivity.scroll_anchor.is_none()
            && interactivity.scroll_offset.is_none()
            && interactivity.group.is_none()
            && interactivity.focus_style.is_none()
            && interactivity.in_focus_style.is_none()
            && interactivity.group_hover_style.is_none()
            && (restore_input || interactivity.active_style.is_none())
            && interactivity.group_active_style.is_none()
            && interactivity.input.as_deref().is_none_or(|input| {
                input.can_move(restore_input, restore_buttons)
            })
            && interactivity.can_drop_predicate.is_none()
            && interactivity.drag_listener.is_none()
            && interactivity.hover_listener.is_none()
            && (restore_input || interactivity.tooltip_builder.is_none())
            && interactivity.window_control.is_none()
            && interactivity.tab_index.is_none()
            && !interactivity.tab_group
            && !interactivity.tab_stop
            && self.image_cache.is_none()
            && {
                #[cfg(any(test, feature = "test-support"))]
                {
                    interactivity.debug_selector.is_none()
                }
                #[cfg(not(any(test, feature = "test-support")))]
                {
                    true
                }
            }
    }
}

fn clips_content(style: &StyleRefinement) -> bool {
    style.overflow.x.is_some_and(|overflow| overflow != Overflow::Visible)
        || style.overflow.y.is_some_and(|overflow| overflow != Overflow::Visible)
}

pub(crate) fn capture_style(style: &StyleRefinement, capture: ScrollCapture) -> bool {
    style.background_blur.is_none()
        && style.filter_blur.is_none()
        && style.transition.is_none()
        && style.scale.is_none_or(|scale| scale == 1.)
        // A moving descendant clip can happen to match the viewport at
        // capture time. Its hits cannot be restored from that intersection.
        && (!clips_content(style) || match capture {
            ScrollCapture::View | ScrollCapture::PositionalRow => false,
            ScrollCapture::Row | ScrollCapture::MeasureRow => true,
            ScrollCapture::RoundedViewport | ScrollCapture::ClippedRow => {
                let corners = &style.corner_radii;
                [corners.top_left, corners.top_right, corners.bottom_right, corners.bottom_left]
                    .into_iter().all(|radius| radius.is_none_or(|radius| radius.is_zero()))
            }
        })
        && {
            #[cfg(debug_assertions)]
            { !style.debug.unwrap_or(false) && !style.debug_below.unwrap_or(false) }
            #[cfg(not(debug_assertions))]
            { true }
        }
}

/// A frame state for a `Div` element, which contains layout IDs for its children.
///
/// This struct is used internally by the `Div` element to manage the layout state of its children
/// during the UI update cycle. It holds a small vector of `LayoutId` values, each corresponding to
/// a child element of the `Div`. These IDs are used to query the layout engine for the computed
/// bounds of the children after the layout phase is complete.
pub struct DivLayout {
    pub(crate) child_layout_ids: SmallVec<[LayoutId; 2]>,
    pub(in crate::element) passive_leaf: bool,
    direct: bool,
    direct_rect_clip: bool,
    fresh_hover: bool,
}

/// Paint-time state for a [`Div`].
pub struct DivPrepaint {
    hitbox: Option<Hitbox>,
    reconciliation_transparent: bool,
    passive_leaf: bool,
    scroll_capture: Option<Box<crate::window::scroll_views::ScrollContentCapture>>,
}

fn style_allows_traversal_only(style: &Style, window: &Window, cx: &App) -> bool {
    style.display != Display::None
        && style.visibility == Visibility::Visible
        && style.background_blur.is_none()
        && style.filter_blur.is_none()
        && style.opacity.is_none()
        && style.scale == 1.0
        && style.transition.is_none()
        && !window.debug_visualization(cx).show_layout_bounds
        && {
            #[cfg(debug_assertions)]
            {
                !style.debug && !style.debug_below && !cx.has_global::<crate::DebugBelow>()
            }
            #[cfg(not(debug_assertions))]
            {
                true
            }
        }
}

fn static_rect_clip_mask(bounds: Bounds<Pixels>) -> crate::ContentMask<Pixels> {
    // Match Style::overflow_mask for a two-axis, unbordered rectangle.
    let bounds = Bounds::from_corners(bounds.origin, bounds.bottom_right());
    crate::ContentMask { bounds, corner_bounds: bounds, corner_radii: Default::default() }
}

fn style_has_self_scene_primitives(style: &Style) -> bool {
    !style.box_shadow.is_empty()
        || style
            .background
            .as_ref()
            .and_then(Fill::color)
            .is_some_and(|color| !color.is_transparent())
        || (style
            .border_color
            .is_some_and(|color| !color.is_transparent())
            && style.border_widths.any(|length| !length.is_zero()))
}

fn style_is_reconciliation_transparent(style: &Style, window: &Window, cx: &App) -> bool {
    style_allows_traversal_only(style, window, cx)
        && style.overflow.x == Overflow::Visible
        && style.overflow.y == Overflow::Visible
        && style.text_style().is_none()
        && !style_has_self_scene_primitives(style)
}

impl Styled for Div {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for Div {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl ParentElement for Div {
    fn children(mut self, children: impl IntoIterator<Item = impl IntoElement>) -> Self {
        <_ as IntoElement>::extend_div(&mut self, children.into_iter());
        self
    }

    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        #[cfg(feature = "stacker")]
        self.children
            .extend(elements.into_iter().map(StackSafe::new));
        #[cfg(not(feature = "stacker"))]
        self.children.extend(elements);
    }
}

impl Element for Div {
    type RequestLayoutState = DivLayout;
    type PrepaintState = DivPrepaint;

    fn retained_div(&mut self) -> Option<&mut Div> {
        Some(self)
    }

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        Some(self.source_location)
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.materialize_views();
        let hover = self.interactivity.hover_style.is_some();
        let clipped = clips_content(&self.interactivity.base_style);
        let simple = inspector_id.is_none()
            && self.prepaint_listener.is_none()
            && self.interactivity.base_style.mouse_cursor.is_none()
            && (if hover {
                self.children.is_empty() && !cfg!(debug_assertions)
            } else {
                global_id.is_none() && self.interactivity.element_id.is_none()
            })
            && self.interactivity_can_move(ScrollCapture::Row);
        // A hover-only leaf with no history needs a hitbox, but no state slot.
        // An existing ID still has to resolve clicks and retire old tooltips.
        let fresh_hover = simple && !clipped && hover && global_id.is_some_and(|id| {
            !window.has_element_state::<super::state::InteractiveElementState>(id)
        });
        let mut direct = false;
        let mut direct_rect_clip = false;
        let mut child_layout_ids = SmallVec::new();
        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));

        let layout_id = window.with_image_cache(image_cache, |window| {
            self.interactivity.request_layout(
                if fresh_hover { None } else { global_id },
                inspector_id,
                window,
                cx,
                |style, window, cx| {
                    direct = simple
                        && style_allows_traversal_only(&style, window, cx)
                        && style.box_shadow.is_empty()
                        && !style.is_border_visible();
                    if direct && clipped {
                        // A passive clipped cell has no state to refine again
                        // in prepaint/paint. Keep the same exact content mask
                        // in both phases, including descendant hit testing.
                        // Rounded, single-axis, interactive and scroll clips
                        // keep the general route.
                        direct_rect_clip = !hover
                            && style.overflow.x == Overflow::Hidden
                            && style.overflow.y == Overflow::Hidden
                            && style.background.is_none()
                            && style.corner_radii.top_left.is_zero()
                            && style.corner_radii.top_right.is_zero()
                            && style.corner_radii.bottom_left.is_zero()
                            && style.corner_radii.bottom_right.is_zero();
                        direct = direct_rect_clip;
                    }
                    window.with_text_style(style.text_style().cloned(), |window| {
                        // Simple containers don't observe child geometry during prepaint.
                        // Stage a typical row's child IDs on the stack instead of retaining
                        // a spilled SmallVec until paint. Still request and attach every
                        // child, in order. Scroll handles, inspectors and bounds listeners
                        // keep the complete original list below.
                        if direct && (3..=8).contains(&self.children.len()) {
                            let child_ids: SmallVec<[LayoutId; 8]> = self.children
                                .iter_mut()
                                .map(|child| child.request_layout(window, cx))
                                .collect();
                            return window.request_layout_slice(&style, &child_ids);
                        }
                        child_layout_ids = self
                            .children
                            .iter_mut()
                            .map(|child| child.request_layout(window, cx))
                            .collect::<SmallVec<_>>();
                        if direct_rect_clip && style.display == Display::Block
                            && style.size.width == crate::relative(1.).into()
                            && style.size.height == crate::relative(1.).into()
                            && let [root] = child_layout_ids.as_slice()
                            && self.children[0].downcast_mut::<crate::ViewElement>().is_some()
                        {
                            window.next_frame.isolated_columns.push(*root);
                        }
                        window.request_layout_slice(&style, &child_layout_ids)
                    })
                },
            )
        });

        (
            layout_id,
            DivLayout {
                child_layout_ids,
                passive_leaf: simple && !clipped && !hover && self.children.is_empty(),
                direct,
                direct_rect_clip,
                fresh_hover,
            },
        )
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> DivPrepaint {
        if (request_layout.direct || request_layout.passive_leaf) && !window.is_inspector_picking(cx) {
            self.interactivity.content_size = bounds.size;
            let hitbox = if self.interactivity.hover_style.is_some() {
                let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                if request_layout.fresh_hover {
                    self.interactivity.active = Some(false);
                } else if let Some(id) = global_id {
                    window.with_element_state(id, |state: Option<super::state::InteractiveElementState>, window| {
                        let mut state = state.unwrap_or_default();
                        self.interactivity.sync_prepaint_state(&mut state, Some(&hitbox), window);
                        ((), state)
                    });
                }
                Some(hitbox)
            } else {
                None
            };
            if !self.children.is_empty() {
                let text = self.interactivity.base_style.text.as_ref().filter(|text| text.is_some());
                let mask = request_layout.direct_rect_clip.then(|| static_rect_clip_mask(bounds));
                window.with_text_style(text.cloned(), |window| {
                    window.with_content_mask(mask, |window| {
                        for child in &mut self.children {
                            child.prepaint(window, cx);
                        }
                    });
                });
            }
            return DivPrepaint {
                hitbox,
                reconciliation_transparent: false,
                passive_leaf: request_layout.passive_leaf,
                scroll_capture: None,
            };
        }
        request_layout.direct = false;
        let has_prepaint_listener = self.prepaint_listener.is_some();
        let mut children_bounds = Vec::with_capacity(if has_prepaint_listener {
            request_layout.child_layout_ids.len()
        } else {
            0
        });

        let mut child_min = point(Pixels::MAX, Pixels::MAX);
        let mut child_max = Point::default();
        if let Some(handle) = self.interactivity.scroll_anchor.as_ref() {
            *handle.last_origin.borrow_mut() = bounds.origin - window.element_offset();
        }
        let content_size = if request_layout.child_layout_ids.is_empty() {
            if let Some(handle) = self.interactivity.tracked_scroll_handle.as_ref() {
                let mut state = handle.0.borrow_mut();
                state.version.bump_if(!state.child_bounds.is_empty());
                state.child_bounds.clear();
            }
            bounds.size
        } else if let Some(scroll_handle) = self.interactivity.tracked_scroll_handle.as_ref() {
            let mut state = scroll_handle.0.borrow_mut();
            let mut changed = state.child_bounds.len() != request_layout.child_layout_ids.len();
            state.child_bounds.truncate(request_layout.child_layout_ids.len());
            for (index, child_layout_id) in request_layout.child_layout_ids.iter().enumerate() {
                let child_bounds = window.layout_bounds(*child_layout_id);
                child_min = child_min.min(&child_bounds.origin);
                child_max = child_max.max(&child_bounds.bottom_right());
                if let Some(previous) = state.child_bounds.get_mut(index) {
                    changed |= *previous != child_bounds;
                    *previous = child_bounds;
                } else {
                    state.child_bounds.push(child_bounds);
                }
            }
            state.version.bump_if(changed);
            (child_max - child_min).into()
        } else if self.interactivity.scroll_offset.is_none()
            && !has_prepaint_listener && inspector_id.is_none()
        {
            // No scroll clamp, child-bounds observer or inspector consumes
            // the aggregate. Avoid a second geometry lookup per child.
            bounds.size
        } else {
            for child_layout_id in &request_layout.child_layout_ids {
                let child_bounds = window.layout_bounds(*child_layout_id);
                child_min = child_min.min(&child_bounds.origin);
                child_max = child_max.max(&child_bounds.bottom_right());

                if has_prepaint_listener {
                    children_bounds.push(child_bounds);
                }
            }
            (child_max - child_min).into()
        };

        if let Some(scroll_handle) = self.interactivity.tracked_scroll_handle.as_ref() {
            scroll_handle.scroll_to_active_item();
        }

        let interactivity_transparent = self.interactivity_is_reconciliation_transparent();
        // Only vertical scroll capture consumes the weak identity. Avoid
        // creating ownership or reading the offset for ordinary Divs.
        let scroll_source = if global_id.is_some() && window.scroll_row_replay_is_enabled() {
            self.interactivity.scroll_offset.as_ref().map(std::rc::Rc::downgrade)
        } else { None };
        let direct_child = if scroll_source.is_some()
            && self.prepaint_listener.is_none()
            && self.image_cache.is_none()
        {
            self.scroll_child_view(window, cx)
        } else { None };
        let tracked_scroll = scroll_source.as_ref()
            .and_then(|_| self.interactivity.tracked_scroll_handle.clone());
        let capture_children = self.prepaint_listener.is_none() && self.image_cache.is_none();
        self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            window,
            cx,
            |style, scroll_offset, hitbox, window, cx| {
                let mut scroll_capture = None;
                let reconciliation_transparent = interactivity_transparent
                    && hitbox.is_none()
                    && style_is_reconciliation_transparent(style, window, cx);

                // Generic Div traversal is not a progressive boundary. If this structural loop
                // merely sets `draw_was_degraded` after the deadline, GPUI still walks every child
                // and then discards the completed frame, forcing a full view-cache refresh on the
                // retry. Progressive deferral belongs at explicit retained boundaries such as
                // progressive AnyView/deferred work, where work can actually be skipped safely.
                if style.display != Display::None {
                    window.with_element_opacity(style.opacity, |window| {
                        let scrolls = global_id.is_some()
                            && style.overflow.y == Overflow::Scroll
                            && style.overflow.x != Overflow::Scroll;
                        let range = tracked_scroll.as_ref().filter(|_| scrolls).and_then(|handle| {
                            let state = handle.0.borrow();
                            if state.active_item.is_some() || state.scroll_to_bottom {
                                return None;
                            }
                            Some(TrackedScrollRange::new(-state.max_offset.height, &state.version))
                        });
                        let direct_view = direct_child
                            .filter(|_| scrolls && (tracked_scroll.is_none() || range.is_some()))
                            .map(|child| (child, range.clone()));
                        window.with_scroll_viewport(scroll_source.filter(|_| scrolls), scroll_offset, direct_view, |window| {
                            let capture = range.filter(|_| capture_children && direct_child.is_none())
                                .and_then(|range| window.begin_scroll_content(range, cx))
                                .filter(|_| self.children.iter_mut().all(AnyElement::can_capture_scrolling_view));
                            window.with_element_offset(scroll_offset, |window| {
                                for child in &mut self.children {
                                    child.prepaint(window, cx);
                                }
                            });
                            scroll_capture = capture.and_then(|capture| window.finish_scroll_content_prepaint(capture))
                                .map(Box::new);
                        });

                        if let Some(listener) = self.prepaint_listener.as_ref() {
                            listener(children_bounds, window, cx);
                        }
                    });
                }

                DivPrepaint {
                    hitbox,
                    reconciliation_transparent,
                    passive_leaf: false,
                    scroll_capture,
                }
            },
        )
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut DivPrepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        if request_layout.direct
            && !window.debug_visualization(cx).show_layout_bounds
            && prepaint.hitbox.as_ref().is_none_or(|hitbox| {
                !cx.has_active_drag() && !hitbox.is_hovered(window)
            })
            && {
                #[cfg(debug_assertions)]
                { !cx.has_global::<crate::DebugBelow>() }
                #[cfg(not(debug_assertions))]
                { true }
            }
        {
            self.interactivity.hovered = prepaint.hitbox.as_ref().map(|_| false);
            // The general route emits no traversal-only scene record for
            // a clipped box. Preserve that distinction for scroll replay.
            if !request_layout.direct_rect_clip {
                self.paint_fill(bounds, window, cx);
            }
            if let Some(hitbox) = &prepaint.hitbox {
                Interactivity::register_hover_style(hitbox, false, window);
            }
            if !self.children.is_empty() {
                let text = self.interactivity.base_style.text.as_ref().filter(|text| text.is_some());
                let mask = request_layout.direct_rect_clip.then(|| static_rect_clip_mask(bounds));
                window.with_text_style(text.cloned(), |window| {
                    window.with_content_mask(mask, |window| {
                        for child in &mut self.children {
                            child.paint(window, cx);
                        }
                    });
                });
            }
            return;
        }
        if prepaint.passive_leaf {
            self.interactivity.hovered = None;
            let style = self.interactivity.compute_style_internal(None, None, window, cx);
            if style_is_reconciliation_transparent(&style, window, cx) {
                window.record_element_traversal_only(bounds, cx);
            } else if style.visibility == Visibility::Visible {
                window.with_element_scale(bounds, style.scale, style.transform_origin, |window| {
                    window.with_element_opacity(style.opacity, |window| {
                        style.paint(bounds, window, cx, |_, _| {});
                    });
                });
            }
            return;
        }
        if prepaint.reconciliation_transparent {
            window.record_element_traversal_only(bounds, cx);
            for child in &mut self.children {
                child.paint(window, cx);
            }
            return;
        }

        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));
        window.with_image_cache(image_cache, |window| {
            self.interactivity.paint(
                global_id,
                inspector_id,
                bounds,
                prepaint.hitbox.as_ref(),
                window,
                cx,
                |style, window, cx| {
                    if style.display != Display::None {
                        let mut paint = |window: &mut Window, cx: &mut App| {
                            for child in &mut self.children {
                                child.paint(window, cx);
                            }
                        };
                        if let Some(capture) = prepaint.scroll_capture.take() {
                            window.paint_scroll_content(*capture, cx, paint);
                        } else {
                            paint(window, cx);
                        }
                    }
                },
            );
        });
    }
}

impl IntoElement for Div {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[cfg(test)]
mod child_layout_tests {
    use super::*;
    use crate::{TestAppContext, canvas, px, size};
    use std::{cell::RefCell, rc::Rc};

    #[gpui::test]
    fn static_rect_clip_preserves_child_bounds_and_masks_in_both_phases(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let render = |slow: bool, cx: &mut crate::VisualTestContext| {
            let prepaint = Rc::new(RefCell::new(None));
            let paint = Rc::new(RefCell::new(None));
            let (state, _) = cx.draw(
                point(px(11.), px(9.)),
                size(px(80.), px(40.)),
                |_, _| {
                    let pre = prepaint.clone();
                    let out = paint.clone();
                    let inner = div().w(px(45.)).h(px(20.)).overflow_hidden()
                        .child(canvas(
                            move |bounds, window, _| {
                                *pre.borrow_mut() = Some((bounds, window.content_mask(),
                                    window.visual_content_mask()));
                            },
                            move |bounds, (), window, _| {
                                *out.borrow_mut() = Some((bounds, window.content_mask(),
                                    window.visual_content_mask()));
                            },
                        ).w(px(100.)).h(px(30.)));
                    if slow { inner.on_children_prepainted(|_, _, _| {}) } else { inner }
                },
            );
            assert_eq!(state.direct_rect_clip, !slow);
            (prepaint.take().unwrap(), paint.take().unwrap())
        };
        let fast = render(false, cx);
        let slow = render(true, cx);
        assert_eq!(fast, slow);
        assert_eq!(fast.0.1.bounds.size, size(px(45.), px(20.)));
    }


    #[gpui::test]
    fn row_staging_preserves_bounds_order_and_paint_for_every_child(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        for count in [2, 3, 6, 8, 9] {
            let render = |observed: bool, cx: &mut crate::VisualTestContext| {
                let geometry = Rc::new(RefCell::new(Vec::new()));
                let paints = Rc::new(RefCell::new(Vec::new()));
                let listener_bounds = Rc::new(RefCell::new(Vec::new()));
                let (layout, _) = cx.draw(
                    point(px(2.), px(3.)),
                    size(px(160.), px(40.)),
                    |_, _| {
                        let row = div().flex().children((0..count).map(|i| {
                            let pre = geometry.clone();
                            let paint = paints.clone();
                            canvas(
                                move |bounds, _, _| pre.borrow_mut().push((i, bounds)),
                                move |_, (), _, _| paint.borrow_mut().push(i),
                            ).w(px(9. + i as f32)).h(px(11.))
                        }));
                        if observed {
                            let target = listener_bounds.clone();
                            row.on_children_prepainted(move |bounds, _, _| {
                                *target.borrow_mut() = bounds;
                            })
                        } else { row }
                    },
                );
                assert_eq!(paints.take(), (0..count).collect::<Vec<_>>());
                let geometry = geometry.take();
                assert_eq!(geometry.len(), count);
                if observed {
                    assert_eq!(layout.child_layout_ids.len(), count);
                    assert_eq!(listener_bounds.take(), geometry.iter().map(|(_, b)| *b).collect::<Vec<_>>());
                }
                geometry
            };
            assert_eq!(render(false, cx), render(true, cx));
        }
    }
}

/// A wrapper around an element that can store state, produced after assigning an ElementId.
pub struct Stateful<E> {
    pub(crate) element: E,
}

impl<E> Styled for Stateful<E>
where
    E: Styled,
{
    fn style(&mut self) -> &mut StyleRefinement {
        self.element.style()
    }
}

impl<E> StatefulInteractiveElement for Stateful<E>
where
    E: Element,
    Self: InteractiveElement,
{
}

impl<E> InteractiveElement for Stateful<E>
where
    E: InteractiveElement,
{
    fn interactivity(&mut self) -> &mut Interactivity {
        self.element.interactivity()
    }
}

impl<E> Element for Stateful<E>
where
    E: Element,
{
    type RequestLayoutState = E::RequestLayoutState;
    type PrepaintState = E::PrepaintState;

    fn id(&self) -> Option<ElementId> {
        self.element.id()
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        self.element.source_location()
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.element.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> E::PrepaintState {
        self.element
            .prepaint(id, inspector_id, bounds, state, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.element.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
    }
}

impl<E> IntoElement for Stateful<E>
where
    E: Element,
{
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl<E> ParentElement for Stateful<E>
where
    E: ParentElement,
{
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.element.extend(elements);
    }
}
