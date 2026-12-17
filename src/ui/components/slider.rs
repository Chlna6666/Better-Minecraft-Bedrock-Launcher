use crate::ui::theme::ThemeColors;
use gpui::*;
use std::{cell::RefCell, rc::Rc};

const SLIDER_HEIGHT: f32 = 24.0;
const TRACK_HEIGHT: f32 = 5.0;
const TRACK_INSET: f32 = 9.0;
const HANDLE_SIZE: f32 = 18.0;

#[derive(Clone)]
pub struct SliderDrag {
    id: String,
    min: f32,
    max: f32,
    on_change: Rc<dyn Fn(f32, &mut App)>,
}

#[derive(Default)]
struct SliderState {
    active_drag: Option<(u64, String, Pixels)>,
}

impl Global for SliderState {}

#[derive(IntoElement)]
pub struct Slider {
    id: ElementId,
    colors: ThemeColors,
    min: f32,
    max: f32,
    value: f32,
    width: Pixels,
    on_change: Rc<dyn Fn(f32, &mut App)>,
    on_commit: Option<Rc<dyn Fn(f32, &mut App)>>,
}

impl Slider {
    pub fn new(
        id: impl Into<ElementId>,
        colors: &ThemeColors,
        min: f32,
        max: f32,
        value: f32,
        on_change: impl Fn(f32, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            colors: colors.clone(),
            min,
            max,
            value,
            width: px(280.0),
            on_change: Rc::new(on_change),
            on_commit: None,
        }
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }

    pub fn on_commit(mut self, on_commit: impl Fn(f32, &mut App) + 'static) -> Self {
        self.on_commit = Some(Rc::new(on_commit));
        self
    }

    fn normalized_value(&self) -> f32 {
        if !self.min.is_finite()
            || !self.max.is_finite()
            || !self.value.is_finite()
            || (self.max - self.min).abs() <= f32::EPSILON
        {
            return 0.0;
        }

        ((self.value - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
    }

    fn value_from_position(min: f32, max: f32, position_x: Pixels, bounds: Bounds<Pixels>) -> f32 {
        let width = (bounds.size.width / px(1.0) - TRACK_INSET * 2.0).max(1.0);
        let offset = (position_x - bounds.left()) / px(1.0) - TRACK_INSET;
        let ratio = (offset / width).clamp(0.0, 1.0);
        min + (max - min) * ratio
    }

    fn grab_offset(position: Pixels, bounds: Bounds<Pixels>, fill_width: f32) -> Pixels {
        let center = bounds.left() + px(TRACK_INSET + fill_width);
        let distance = position - center;
        if distance >= px(-HANDLE_SIZE / 2.0) && distance <= px(HANDLE_SIZE / 2.0) {
            distance
        } else {
            px(0.0)
        }
    }

    fn active_offset(id: &str, window: &Window, cx: &App) -> Option<Pixels> {
        let (owner, active, offset) = cx.try_global::<SliderState>()?.active_drag.as_ref()?;
        (*owner == window.window_handle().window_id().as_u64() && active == id).then_some(*offset)
    }

    fn begin_active_drag(id: &str, window: &Window, offset: Pixels, cx: &mut App) {
        if !cx.has_global::<SliderState>() {
            cx.set_global(SliderState::default());
        }
        cx.update_global(|state: &mut SliderState, _| {
            state.active_drag = Some((
                window.window_handle().window_id().as_u64(),
                id.to_owned(),
                offset,
            ));
        });
    }

    fn end_active_drag(id: &str, window: &Window, cx: &mut App) -> Option<Pixels> {
        let offset = Self::active_offset(id, window, cx)?;
        cx.update_global(|state: &mut SliderState, _| state.active_drag = None);
        Some(offset)
    }
}

impl RenderOnce for Slider {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let id = self.id.to_string();
        let ratio = self.normalized_value();
        let width_px = self.width / px(1.0);
        let track_width = (width_px - TRACK_INSET * 2.0).max(1.0);
        let fill_width = track_width * ratio;
        let handle_left = TRACK_INSET + fill_width - HANDLE_SIZE / 2.0;
        let track_top = (SLIDER_HEIGHT - TRACK_HEIGHT) / 2.0;
        let handle_top = (SLIDER_HEIGHT - HANDLE_SIZE) / 2.0;
        let colors = self.colors;
        let min = self.min;
        let max = self.max;
        let on_change = self.on_change.clone();
        let on_commit = self.on_commit.clone();
        let on_click_change = self.on_change.clone();
        let slider_bounds: Rc<RefCell<Option<Bounds<Pixels>>>> = Rc::default();
        let slider_bounds_for_prepaint = slider_bounds.clone();
        let slider_bounds_for_click = slider_bounds.clone();
        let slider_bounds_for_move = slider_bounds.clone();
        let slider_bounds_for_commit = slider_bounds.clone();
        let slider_bounds_for_commit_out = slider_bounds.clone();
        let on_commit_inside = on_commit.clone();
        let on_commit_outside = on_commit.clone();
        let drag = SliderDrag {
            id: id.clone(),
            min,
            max,
            on_change: on_change.clone(),
        };
        let id_for_drag = id.clone();
        let id_for_mouse_down = id.clone();
        let id_for_mouse_down_out = id.clone();
        let id_for_commit = id.clone();
        let id_for_commit_out = id.clone();

        div()
            .on_children_prepainted(move |children_bounds, _window, _cx| {
                *slider_bounds_for_prepaint.borrow_mut() = children_bounds.first().copied();
            })
            .id(self.id)
            .relative()
            .w(self.width)
            .h(px(SLIDER_HEIGHT))
            .flex_shrink_0()
            .cursor_pointer()
            .on_drag(drag, |_: &SliderDrag, _, _, cx| cx.new(|_| Empty))
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                if let Some(bounds) = *slider_bounds_for_click.borrow() {
                    let offset = Self::grab_offset(event.position.x, bounds, fill_width);
                    Self::begin_active_drag(&id_for_mouse_down, window, offset, cx);
                    let value =
                        Self::value_from_position(min, max, event.position.x - offset, bounds);
                    (on_click_change)(value, cx);
                }
            })
            .on_mouse_down_out(move |_, window, cx| {
                let _ = Self::end_active_drag(&id_for_mouse_down_out, window, cx);
            })
            .on_mouse_up(MouseButton::Left, move |event, window, cx| {
                if let (Some(offset), Some(on_commit), Some(bounds)) = (
                    Self::end_active_drag(&id_for_commit, window, cx),
                    on_commit_inside.as_ref(),
                    *slider_bounds_for_commit.borrow(),
                ) {
                    on_commit(
                        Self::value_from_position(min, max, event.position.x - offset, bounds),
                        cx,
                    );
                }
            })
            .on_mouse_up_out(MouseButton::Left, move |event, window, cx| {
                if let (Some(offset), Some(on_commit), Some(bounds)) = (
                    Self::end_active_drag(&id_for_commit_out, window, cx),
                    on_commit_outside.as_ref(),
                    *slider_bounds_for_commit_out.borrow(),
                ) {
                    on_commit(
                        Self::value_from_position(min, max, event.position.x - offset, bounds),
                        cx,
                    );
                }
            })
            .on_drag_move::<SliderDrag>(move |event, window, cx| {
                let drag = event.drag(cx);
                if drag.id != id_for_drag {
                    return;
                }
                let Some(offset) = Self::active_offset(&id_for_drag, window, cx) else {
                    return;
                };
                let Some(bounds) = *slider_bounds_for_move.borrow() else {
                    return;
                };
                let on_change = drag.on_change.clone();
                let value = Self::value_from_position(
                    drag.min,
                    drag.max,
                    event.event.position.x - offset,
                    bounds,
                );
                (on_change)(value, cx);
            })
            .child(div().w(self.width).h(px(SLIDER_HEIGHT)))
            .child(
                div()
                    .absolute()
                    .left(px(TRACK_INSET))
                    .top(px(track_top))
                    .w(px(track_width))
                    .h(px(TRACK_HEIGHT))
                    .rounded_full()
                    .bg(colors.text_muted.alpha(0.24)),
            )
            .child(
                div()
                    .absolute()
                    .left(px(TRACK_INSET))
                    .top(px(track_top))
                    .w(px(fill_width))
                    .h(px(TRACK_HEIGHT))
                    .rounded_full()
                    .bg(colors.accent),
            )
            .child(
                div()
                    .absolute()
                    .left(px(handle_left))
                    .top(px(handle_top))
                    .w(px(HANDLE_SIZE))
                    .h(px(HANDLE_SIZE))
                    .rounded_full()
                    .bg(rgb(0xffffff))
                    .border_1()
                    .border_color(rgba(0x11111122))
                    .shadow(vec![BoxShadow {
                        color: rgba(0x11111133).into(),
                        blur_radius: px(5.),
                        spread_radius: px(0.),
                        offset: point(px(0.), px(1.)),
                    }]),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{SLIDER_HEIGHT, Slider, TRACK_INSET};
    use gpui::{Bounds, point, px, size};

    #[test]
    fn thumb_grab_preserves_offset_and_track_click_uses_absolute_position() {
        let bounds = Bounds {
            origin: point(px(30.), px(0.)),
            size: size(px(148.), px(SLIDER_HEIGHT)),
        };
        let fill = (148. - TRACK_INSET * 2.) * 0.72;
        let center = bounds.left() + px(TRACK_INSET + fill);
        let grab = center + px(6.);
        let offset = Slider::grab_offset(grab, bounds, fill);
        assert_eq!(offset, px(6.));
        let value = Slider::value_from_position(0., 10., grab - offset, bounds);
        assert!((value - 7.2).abs() < 0.00001);
        assert_eq!(Slider::grab_offset(bounds.right(), bounds, fill), px(0.));
        assert_eq!(
            Slider::value_from_position(0., 10., bounds.left() - px(100.), bounds),
            0.
        );
        assert_eq!(
            Slider::value_from_position(0., 10., bounds.right() + px(100.), bounds),
            10.
        );
    }
}
