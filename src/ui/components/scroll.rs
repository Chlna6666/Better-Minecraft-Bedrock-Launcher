use crate::ui::theme::ThemeColors;
use gpui::{
    AnyElement, App, Bounds, DispatchPhase, Div, ElementId, Entity, Hsla, InteractiveElement,
    IntoElement, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad,
    ParentElement, Pixels, RenderOnce, ScrollHandle, Stateful, StatefulInteractiveElement, Styled,
    Window, canvas, div, fill, point, px, size,
};
use std::panic::Location;
use std::rc::Rc;

type ScrollCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// A vertical scrollbar backed by the same handle as its scroll container.
#[derive(IntoElement)]
pub(crate) struct Scrollbar {
    id: ElementId,
    target: ScrollTarget,
    colors: ThemeColors,
    on_scroll: Option<ScrollCallback>,
    compact: bool,
    transient: bool,
    thumb_only: bool,
}

enum ScrollTarget {
    Container(ScrollHandle),
    List(ListState),
}

impl ScrollTarget {
    fn metrics(&self) -> (Pixels, Pixels, Pixels) {
        match self {
            Self::Container(handle) => (handle.bounds().size.height, handle.max_offset().height, handle.offset().y),
            Self::List(state) => (state.viewport_bounds().size.height, state.scrollbar_max_offset().height, state.scrollbar_offset().y),
        }
    }

    fn set_offset(&self, offset: Pixels) {
        match self {
            Self::Container(handle) => handle.set_offset(point(handle.offset().x, offset)),
            Self::List(state) => state.set_offset_from_scrollbar(point(px(0.), offset)),
        }
    }

    fn set_dragging(&self, dragging: bool) {
        if let Self::List(state) = self {
            if dragging {
                state.scrollbar_drag_started();
            } else {
                state.scrollbar_drag_ended();
            }
        }
    }
}

#[derive(Default)]
struct ScrollbarState {
    geometry: Option<ScrollbarGeometry>,
    drag_offset: Option<Pixels>,
    last_offset: Option<Pixels>,
    hovered: bool,
    hide_task: Option<gpui::Task<()>>,
}

impl ScrollbarState {
    fn geometry_changed(&self, geometry: Option<ScrollbarGeometry>) -> bool {
        self.geometry != geometry || (geometry.is_none() && self.drag_offset.is_some())
    }

    fn set_geometry(&mut self, geometry: Option<ScrollbarGeometry>) {
        self.geometry = geometry;
        if geometry.is_none() {
            self.drag_offset = None;
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct ScrollbarGeometry {
    track: Bounds<Pixels>,
    thumb: Bounds<Pixels>,
    max_scroll: Pixels,
}

impl ScrollbarGeometry {
    fn new(
        bounds: Bounds<Pixels>,
        viewport: Pixels,
        max_scroll: Pixels,
        offset: Pixels,
        max_thumb_height: Option<Pixels>,
    ) -> Option<Self> {
        if viewport <= px(0.) || max_scroll <= px(0.) || bounds.size.height <= px(0.) {
            return None;
        }
        let thumb_height = (bounds.size.height * (viewport / (viewport + max_scroll)))
            .max(px(24.))
            .min(max_thumb_height.unwrap_or(bounds.size.height))
            .min(bounds.size.height);
        let travel = bounds.size.height - thumb_height;
        let progress = (-offset / max_scroll).clamp(0., 1.);
        Some(Self {
            track: bounds,
            thumb: Bounds::new(
                point(bounds.left() + px(3.), bounds.top() + travel * progress),
                size((bounds.size.width - px(6.)).max(px(0.)), thumb_height),
            ),
            max_scroll,
        })
    }

    fn offset_at(self, pointer_y: Pixels, drag_offset: Pixels) -> Pixels {
        let travel = self.track.size.height - self.thumb.size.height;
        if travel <= px(0.) {
            return px(0.);
        }
        let progress = ((pointer_y - self.track.top() - drag_offset) / travel).clamp(0., 1.);
        -self.max_scroll * progress
    }
}

impl Scrollbar {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        handle: &ScrollHandle,
        colors: &ThemeColors,
    ) -> Self {
        Self {
            id: id.into(),
            target: ScrollTarget::Container(handle.clone()),
            colors: *colors,
            on_scroll: None,
            compact: false,
            transient: false,
            thumb_only: false,
        }
    }

    pub(crate) fn for_list(id: impl Into<ElementId>, state: &ListState, colors: &ThemeColors) -> Self {
        Self {
            id: id.into(),
            target: ScrollTarget::List(state.clone()),
            colors: *colors,
            on_scroll: None,
            compact: false,
            transient: false,
            thumb_only: false,
        }
    }

    /// Hide the decorative track while retaining the full proportional thumb
    /// and click/drag/wheel hit area in the reserved gutter.
    pub(crate) fn thumb_only(mut self) -> Self {
        self.thumb_only = true;
        self
    }

    pub(crate) fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    pub(crate) fn transient(mut self) -> Self {
        self.transient = true;
        self.compact = true;
        self
    }

    pub(crate) fn on_scroll(mut self, callback: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_scroll = Some(Rc::new(callback));
        self
    }

    fn set_offset(&self, offset: Pixels, window: &mut Window, cx: &mut App) {
        let (_, _, previous) = self.target.metrics();
        if previous == offset {
            return;
        }
        self.target.set_offset(offset);
        // ScrollHandle::set_offset only changes the shared scroll offset; it does
        // not schedule rendering. Request exactly one frame after an actual change.
        tracing::trace!(
            target: "bmcbl::ui::render_trace",
            component = "scrollbar-frame-request",
            "scroll offset changed"
        );
        window.request_animation_frame();
        if let Some(on_scroll) = &self.on_scroll {
            on_scroll(window, cx);
        }
    }

    fn start_drag(
        &self,
        event: &MouseDownEvent,
        state: &Entity<ScrollbarState>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(geometry) = state.read(cx).geometry else {
            return;
        };
        self.target.set_dragging(true);
        let drag_offset = if geometry.thumb.contains(&event.position) {
            event.position.y - geometry.thumb.top()
        } else {
            geometry.thumb.size.height / 2.
        };
        state.update(cx, |state, _| state.drag_offset = Some(drag_offset));
        self.set_offset(
            geometry.offset_at(event.position.y, drag_offset),
            window,
            cx,
        );
        cx.stop_propagation();
    }

    fn bind_drag(self: &Rc<Self>, state: &Entity<ScrollbarState>, window: &mut Window) {
        let scrollbar = self.clone();
        let drag_state = state.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let state = drag_state.read(cx);
            let (Some(geometry), Some(drag_offset)) = (state.geometry, state.drag_offset) else {
                return;
            };
            if !event.dragging() {
                drag_state.update(cx, |state, _| state.drag_offset = None);
                scrollbar.target.set_dragging(false);
                return;
            }
            scrollbar.set_offset(
                geometry.offset_at(event.position.y, drag_offset),
                window,
                cx,
            );
            cx.stop_propagation();
        });
        let drag_state = state.clone();
        let scrollbar = self.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture
                && event.button == MouseButton::Left
                && drag_state.read(cx).drag_offset.is_some()
            {
                drag_state.update(cx, |state, _| state.drag_offset = None);
                scrollbar.target.set_dragging(false);
                if scrollbar.transient {
                    window.refresh();
                }
                cx.stop_propagation();
            }
        });
    }

    fn paint(&self, geometry: ScrollbarGeometry, window: &mut Window) {
        let mut thumb = geometry.thumb;
        let mut color = self.colors.text_muted;
        if self.compact {
            thumb.origin.x += px(1.);
            thumb.size.width -= px(2.);
            color.a *= 0.65;
        } else if self.thumb_only {
            color.a *= 0.85;
        } else {
            let track = Bounds::new(
                point(geometry.track.left() + px(5.), geometry.track.top()),
                size(px(2.), geometry.track.size.height),
            );
            window.paint_quad(fill(
                track,
                Hsla {
                    a: 0.35,
                    ..self.colors.border
                },
            ));
        }
        window.paint_quad(PaintQuad {
            corner_radii: px(3.).into(),
            ..fill(thumb, color)
        });
    }

    fn track(self: &Rc<Self>, state: &Entity<ScrollbarState>) -> AnyElement {
        let measure_scrollbar = self.clone();
        let measure_state = state.clone();
        let paint_scrollbar = self.clone();
        let paint_state = state.clone();
        canvas(
            move |bounds, window, cx| {
                let (viewport, max_scroll, offset) = measure_scrollbar.target.metrics();
                let geometry = ScrollbarGeometry::new(
                    bounds,
                    viewport,
                    max_scroll,
                    offset,
                    if measure_scrollbar.transient { Some(px(72.)) }
                    else { measure_scrollbar.compact.then_some(px(96.)) },
                );
                if measure_state.read(cx).geometry_changed(geometry) {
                    if geometry.is_none() && measure_state.read(cx).drag_offset.is_some() {
                        measure_scrollbar.target.set_dragging(false);
                    }
                    measure_state.update(cx, |state, _| state.set_geometry(geometry));
                }
                if measure_scrollbar.transient {
                    let previous = measure_state.read(cx).last_offset;
                    if previous != Some(offset) {
                        let task = previous.filter(|_| geometry.is_some()).map(|_| {
                            let weak = measure_state.downgrade();
                            window.spawn(cx, async move |cx| {
                                cx.background_executor().timer(std::time::Duration::from_millis(750)).await;
                                let _ = cx.update(|window, cx| {
                                    let _ = weak.update(cx, |state, _| state.hide_task = None);
                                    window.refresh();
                                });
                            })
                        });
                        measure_state.update(cx, |state, _| {
                            state.last_offset = Some(offset);
                            state.hide_task = task;
                        });
                    }
                }
                geometry
            },
            move |_, geometry, window, cx| {
                if let Some(geometry) = geometry {
                    let state = paint_state.read(cx);
                    if !paint_scrollbar.transient || state.hovered
                        || state.drag_offset.is_some() || state.hide_task.is_some()
                    {
                        paint_scrollbar.paint(geometry, window);
                    }
                    paint_scrollbar.bind_drag(&paint_state, window);
                }
            },
        )
        .size_full()
        .into_any_element()
    }
}

impl RenderOnce for Scrollbar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_, _| ScrollbarState::default());
        let scrollbar = Rc::new(self);
        let track = scrollbar.track(&state);
        let wheel_scrollbar = scrollbar.clone();
        let hover_state = state.clone();
        let transient = scrollbar.transient;
        div()
            .id(scrollbar.id.clone())
            .flex_none()
            .w(px(12.))
            .h_full()
            .on_hover(move |hovered, window, cx| {
                if transient {
                    hover_state.update(cx, |state, _| state.hovered = *hovered);
                    window.refresh();
                }
            })
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                scrollbar.start_drag(event, &state, window, cx);
            })
            .on_scroll_wheel(move |event, window, cx| {
                let (_, max_scroll, offset) = wheel_scrollbar.target.metrics();
                let delta = event.delta.pixel_delta(window.line_height()).y;
                wheel_scrollbar.set_offset((offset + delta).clamp(-max_scroll, px(0.)), window, cx);
                cx.stop_propagation();
            })
            .child(track)
    }
}

pub trait ScrollableElement {
    type Output;

    fn overflow_y_scrollbar(self) -> Self::Output;

    fn overflow_x_scrollbar(self) -> Self::Output;
}

impl ScrollableElement for Div {
    type Output = Stateful<Div>;

    #[track_caller]
    fn overflow_y_scrollbar(self) -> Self::Output {
        self.id(ElementId::CodeLocation(*Location::caller()))
            .overflow_y_scroll()
    }

    #[track_caller]
    fn overflow_x_scrollbar(self) -> Self::Output {
        self.id(ElementId::CodeLocation(*Location::caller()))
            .overflow_x_scroll()
    }
}

impl ScrollableElement for Stateful<Div> {
    type Output = Self;

    fn overflow_y_scrollbar(self) -> Self::Output {
        self.overflow_y_scroll()
    }

    fn overflow_x_scrollbar(self) -> Self::Output {
        self.overflow_x_scroll()
    }
}

#[cfg(test)]
mod tests {
    use super::{ScrollbarGeometry, ScrollbarState};
    use gpui::{Bounds, Pixels, point, px, size};

    fn track() -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(20.)), size(px(12.), px(200.)))
    }

    #[test]
    fn scrollbar_geometry_changes_only_on_real_updates() {
        let mut state = ScrollbarState::default();
        assert!(!state.geometry_changed(None));
        let geometry = ScrollbarGeometry::new(track(), px(200.), px(600.), px(-300.), None);
        assert!(state.geometry_changed(geometry));
        state.set_geometry(geometry);
        assert!(!state.geometry_changed(geometry));
        state.drag_offset = Some(px(10.));
        assert!(!state.geometry_changed(geometry));
        assert!(state.geometry_changed(None));
        state.set_geometry(None);
        assert!(state.drag_offset.is_none());
        assert!(!state.geometry_changed(None));
    }

    #[test]
    fn scrollbar_hides_when_content_fits_or_layout_is_empty() {
        assert!(ScrollbarGeometry::new(track(), px(200.), px(0.), px(0.), None).is_none());
        assert!(ScrollbarGeometry::new(track(), px(0.), px(100.), px(0.), None).is_none());
    }

    #[test]
    fn thumb_tracks_scroll_extent_and_clamps_pointer_outside_track() {
        let geometry =
            ScrollbarGeometry::new(track(), px(200.), px(600.), px(-300.), None).unwrap();
        assert_eq!(geometry.thumb.size.height, px(50.));
        assert_eq!(geometry.thumb.top(), px(95.));
        assert_eq!(geometry.offset_at(px(120.), px(25.)), px(-300.));
        assert_eq!(geometry.offset_at(px(-100.), px(25.)), px(0.));
        assert_eq!(geometry.offset_at(px(400.), px(25.)), px(-600.));
    }

    #[test]
    fn compact_thumb_caps_height_and_maps_the_entire_scroll_range() {
        let geometry =
            ScrollbarGeometry::new(track(), px(200.), px(20.), px(-10.), Some(px(96.))).unwrap();
        assert_eq!(geometry.thumb.size.height, px(96.));
        assert_eq!(geometry.thumb.top(), px(72.));
        assert_eq!(geometry.offset_at(px(20.), px(0.)), px(0.));
        assert_eq!(geometry.offset_at(px(124.), px(0.)), px(-20.));
    }

    #[test]
    fn minimum_thumb_still_reaches_both_ends() {
        let geometry =
            ScrollbarGeometry::new(track(), px(200.), px(20000.), px(-20000.), None).unwrap();
        assert_eq!(geometry.thumb.size.height, px(24.));
        assert_eq!(geometry.thumb.bottom(), track().bottom());
        assert_eq!(
            geometry.offset_at(geometry.thumb.top(), px(0.)),
            px(-20000.)
        );
    }
}
