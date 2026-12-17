//! Scroll position belongs to the version rail, not to page navigation.
use crate::ui::animation::{SpringValue, apple_spring, request_layout_frame};
use crate::ui::components::{icon::themed_icon, instance, tooltip::Tooltip};
use crate::ui::theme::ThemeColors;
use crate::ui::views::manage::state::ManagePageState;
use gpui::*;
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

const STRIP_ITEM_WIDTH: f32 = 46.;
const STRIP_GAP: f32 = 10.;
const STRIP_PADDING: f32 = 4.;

const VISIBLE_VERSIONS: usize = 4;
const SCROLL_EASE: Duration = Duration::from_millis(160);
const WHEEL_HOLD: Duration = Duration::from_millis(180);

fn strip_width(window_width: Pixels, versions: usize) -> Pixels {
    if versions == 0 {
        return px(0.);
    }
    let content = content_width(versions.min(VISIBLE_VERSIONS));
    let viewport = (window_width * 0.95 - px(STRIP_ITEM_WIDTH + STRIP_GAP)).max(px(0.));
    content.min(viewport)
}

fn content_width(versions: usize) -> Pixels {
    px(versions as f32 * STRIP_ITEM_WIDTH
        + versions.saturating_sub(1) as f32 * STRIP_GAP
        + 2. * STRIP_PADDING)
}

fn slot_left(index: usize) -> Pixels {
    px(STRIP_PADDING + index as f32 * (STRIP_ITEM_WIDTH + STRIP_GAP))
}

// Reveal only the hidden portion and keep the same end gutters as manual scrolling.
fn reveal_offset(index: usize, width: Pixels, offset: Pixels, max: Pixels) -> Option<Pixels> {
    let left = slot_left(index);
    let right = left + px(STRIP_ITEM_WIDTH);
    let gutter = px(STRIP_PADDING).min(((width - px(STRIP_ITEM_WIDTH)) / 2.).max(px(0.)));
    let screen_left = left + offset;
    let screen_right = right + offset;
    let target = if width < px(STRIP_ITEM_WIDTH) {
        // An exceptionally narrow viewport cannot fit the whole item.
        (width - px(STRIP_ITEM_WIDTH)) / 2. - left
    } else if screen_left < gutter {
        gutter - left
    } else if screen_right > width - gutter {
        width - gutter - right
    } else {
        return None;
    }
    .clamp(-max, px(0.));
    (target != offset).then_some(target)
}

fn drag_step(
    displayed: Pixels,
    overpull: Pixels,
    delta: Pixels,
    moved: bool,
    max: Pixels,
    limit: Pixels,
) -> Option<(Pixels, Pixels)> {
    let slop = px(6.);
    let step = if moved {
        delta
    } else if delta.abs() < slop {
        return None;
    } else if delta < px(0.) {
        delta + slop
    } else {
        delta - slop
    };
    let raw = displayed + overpull + step;
    Some(split_travel(raw, max, limit))
}

fn rubber_distance(raw: Pixels, limit: Pixels) -> Pixels {
    if limit <= px(0.) {
        return px(0.);
    }
    let sign = if raw < px(0.) { -1. } else { 1. };
    limit * sign * (1. - (-0.82 * (raw.abs() / limit)).exp())
}

fn rubber_input(distance: Pixels, limit: Pixels) -> Pixels {
    if limit <= px(0.) {
        return px(0.);
    }
    let sign = if distance < px(0.) { -1. } else { 1. };
    let ratio = (distance.abs() / limit).min(1. - (-0.82_f32 * 4.).exp());
    -limit * sign * (1. - ratio).ln() / 0.82
}

fn split_travel(raw: Pixels, max: Pixels, limit: Pixels) -> (Pixels, Pixels) {
    let offset = raw.clamp(-max, px(0.));
    (offset, (raw - offset).clamp(-limit * 4., limit * 4.))
}

fn scroll_target(
    queued: Option<Pixels>,
    displayed: Pixels,
    delta: Pixels,
    max: Pixels,
    limit: Pixels,
) -> Pixels {
    // Accumulate same-direction ticks, but reverse from the presented
    // position. Logical scroll bounds never include the elastic area.
    let keep = |target: &Pixels| ((*target - displayed) / px(1.)) * (delta / px(1.)) > 0.;
    let base = queued.filter(keep).unwrap_or(displayed);
    let (offset, pull) = split_travel(base + delta, max, limit);
    offset + pull
}

/// Wheel travel never carries spring velocity past the intended endpoint.
/// Interruptions start at the frame on screen, not the queued destination.
#[derive(Clone, Copy)]
struct RailTravel {
    from: Pixels,
    to: Pixels,
    started_at: Instant,
}

impl RailTravel {
    fn new(from: Pixels, to: Pixels, now: Instant) -> Self {
        Self {
            from,
            to,
            started_at: now,
        }
    }

    fn sample(self, now: Instant) -> (Pixels, bool) {
        let t = (now.saturating_duration_since(self.started_at).as_secs_f32()
            / SCROLL_EASE.as_secs_f32())
        .clamp(0., 1.);
        (
            self.from + (self.to - self.from) * (1. - (1. - t).powi(3)),
            t >= 1.,
        )
    }
}

#[derive(Default)]
struct PointerScroll {
    press: Cell<Option<Pixels>>,
    moved: Cell<bool>,
    overpull: Cell<Pixels>,
    drawn: Cell<Pixels>,
    returning: Cell<Option<SpringValue>>,
    wheel_until: Cell<Option<Instant>>,
    wheel_timer: Cell<bool>,
}

impl PointerScroll {
    fn reset(&self) {
        self.press.set(None);
        self.overpull.set(px(0.));
        self.returning.set(None);
        self.wheel_until.set(None);
        self.drawn.set(px(0.));
    }

    fn release(&self, now: Instant, limit: Pixels) -> bool {
        if self.press.take().is_none() {
            return false;
        }
        self.return_from(rubber_distance(self.overpull.replace(px(0.)), limit), now);
        self.moved.get()
    }

    fn hold_wheel_until(
        self: &Rc<Self>,
        until: Instant,
        owner: EntityId,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.wheel_until.set(Some(until));
        if self.wheel_timer.replace(true) {
            return;
        }
        let pointer = Rc::downgrade(self);
        window
            .spawn(cx, async move |cx| {
                loop {
                    let Some(state) = pointer.upgrade() else {
                        return;
                    };
                    let Some(until) = state.wheel_until.get() else {
                        state.wheel_timer.set(false);
                        return;
                    };
                    let delay = until.saturating_duration_since(Instant::now());
                    if delay.is_zero() {
                        state.wheel_timer.set(false);
                        let _ = cx.update(|_, cx| cx.notify(owner));
                        return;
                    }
                    drop(state);
                    cx.background_executor().timer(delay).await;
                }
            })
            .detach();
    }

    fn return_from(&self, from: Pixels, now: Instant) {
        let from = from / px(1.);
        if from.abs() > 0.01 {
            // The spring starts on release, at the exact resisted position.
            let mut motion = SpringValue::new(from).with_spring(apple_spring(0.34, 1.));
            motion.retarget(0., now);
            self.returning.set(Some(motion));
        }
    }
}

#[derive(Default)]
pub(super) struct VersionRail {
    pointer: Rc<PointerScroll>,
    scroll: ScrollHandle,
    selection: Option<usize>,
    motion: Rc<Cell<Option<RailTravel>>>,
    indicator: Option<SpringValue>,
    viewport_width: Pixels,
}

impl VersionRail {
    pub(super) fn render(
        &mut self,
        window: &mut Window,
        state: &ManagePageState,
        c: &ThemeColors,
    ) -> AnyElement {
        let selected = state.selected();
        let rail_width = strip_width(window.viewport_size().width, state.versions.len());
        let max = (content_width(state.versions.len()) - rail_width).max(px(0.));
        let rail_selection =
            selected.and_then(|entry| state.versions.iter().position(|row| row.path == entry.path));
        let now = window.animation_time();
        let reduced = crate::core::ui_prefs::reduced_motion();
        let band_limit = if reduced || state.versions.len() <= 1 {
            px(0.)
        } else {
            px(2. * (STRIP_ITEM_WIDTH + STRIP_GAP)).min(rail_width * 0.60)
        };
        let previous_offset = self.scroll.offset().x;
        let visible_offset = previous_offset.clamp(-max, px(0.));
        let resized = rail_width != self.viewport_width;
        let selection_changed = rail_selection != self.selection;
        if resized || selection_changed {
            self.motion.set(None);
            self.pointer.reset();
            let mut target = None;
            if let Some(index) = rail_selection {
                let left = slot_left(index) + previous_offset;
                let was_visible =
                    left >= px(0.) && left + px(STRIP_ITEM_WIDTH) <= self.viewport_width;
                if selection_changed || was_visible {
                    target = reveal_offset(index, rail_width, visible_offset, max);
                }
            }
            if resized || reduced {
                self.scroll
                    .set_offset(point(target.unwrap_or(visible_offset), px(0.)));
            } else if let Some(target) = target {
                self.motion
                    .set(Some(RailTravel::new(visible_offset, target, now)));
            }
        }
        if let Some(motion) = self.motion.get() {
            let (position, done) = motion.sample(now);
            let (offset, pull) =
                split_travel(if reduced { motion.to } else { position }, max, band_limit);
            self.scroll.set_offset(point(offset, px(0.)));
            self.pointer.overpull.set(pull);
            if done || reduced {
                self.motion.set(None);
            } else {
                request_layout_frame(window);
            }
        }
        if let Some(until) = self.pointer.wheel_until.get() {
            if now >= until && self.motion.get().is_none() {
                self.pointer.wheel_until.set(None);
                let from = rubber_distance(self.pointer.overpull.replace(px(0.)), band_limit);
                self.pointer.return_from(from, now);
            } else if !self.pointer.wheel_timer.get() {
                // Woke just before the renderer's sampled deadline.
                request_layout_frame(window);
            }
        }
        let band = if band_limit <= px(0.) {
            self.pointer.overpull.set(px(0.));
            self.pointer.returning.set(None);
            self.pointer.wheel_until.set(None);
            px(0.)
        } else if let Some(motion) = self.pointer.returning.get() {
            let sample = motion.sample(now);
            if sample.done {
                self.pointer.returning.set(None);
            } else {
                request_layout_frame(window);
            }
            px(sample.value)
        } else {
            rubber_distance(self.pointer.overpull.get(), band_limit)
        };
        self.pointer.drawn.set(band);
        // Use content coordinates so wheel/drag offsets also move the marker.
        let marker = rail_selection.map(|index| {
            let target = slot_left(index);
            let spring = self.indicator.get_or_insert_with(|| rail_motion(target));
            if reduced || self.viewport_width != rail_width {
                spring.snap_to(target / px(1.));
            } else {
                spring.retarget(target / px(1.), now);
            }
            let sample = spring.sample(now);
            if !sample.done {
                request_layout_frame(window);
            }
            px(sample.value)
        });
        if marker.is_none() {
            self.indicator = None;
        }
        self.selection = rail_selection;
        self.viewport_width = rail_width;
        let pointer = self.pointer.clone();
        let live_pointer = pointer.clone();
        let live_scroll = self.scroll.clone();
        let owner = window.current_view();
        let wheel_pointer = pointer.clone();
        let release_pointer = pointer.clone();
        let capture = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                let pointer = live_pointer.clone();
                let scroll = live_scroll.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let Some(anchor) = pointer.press.get() else {
                        return;
                    };
                    if event.pressed_button != Some(MouseButton::Left) {
                        if pointer.release(Instant::now(), band_limit) {
                            cx.notify(owner);
                        }
                        return;
                    }
                    let before = scroll.offset().x;
                    let old_pull = pointer.overpull.get();
                    let Some((offset, pull)) = drag_step(
                        before,
                        old_pull,
                        event.position.x - anchor,
                        pointer.moved.get(),
                        max,
                        band_limit,
                    ) else {
                        return;
                    };
                    pointer.press.set(Some(event.position.x));
                    pointer.overpull.set(pull);
                    pointer.moved.set(true);
                    if before != offset {
                        scroll.set_offset(point(offset, px(0.)));
                    }
                    if before != offset || old_pull != pull {
                        cx.notify(owner);
                    }
                    cx.stop_propagation();
                });
                let pointer = release_pointer.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture
                        && event.button == MouseButton::Left
                        && pointer.release(Instant::now(), band_limit)
                    {
                        cx.notify(owner);
                        // Normal release still clears the button pressed style. The rail suppresses click after a drag.
                    }
                });
            },
        )
        .absolute()
        .size(px(0.));
        let press_motion = self.motion.clone();
        let wheel_motion = self.motion.clone();
        let wheel_scroll = self.scroll.clone();
        let rail = h_stack()
            .id("home-instance-strip")
            .relative()
            .w(rail_width)
            .min_w(px(0.))
            .items_center()
            // The tracked offset still supplies clipping and hit-test geometry;
            // our wheel handler is the sole writer for animated input.
            .overflow_hidden()
            .track_scroll(&self.scroll)
            .on_scroll_wheel(move |event, window, cx| {
                let reduced = crate::core::ui_prefs::reduced_motion();
                let limit = if reduced { px(0.) } else { band_limit };
                if max <= px(0.) && limit <= px(0.) {
                    return;
                }
                let delta = event.delta.pixel_delta(px(STRIP_ITEM_WIDTH + STRIP_GAP));
                let delta = if delta.x.abs() >= delta.y.abs() {
                    delta.x
                } else {
                    delta.y
                };
                if delta == px(0.) {
                    return;
                }
                cx.stop_propagation();
                if wheel_pointer.press.get().is_some() {
                    return;
                }
                let now = Instant::now();
                let logical = wheel_scroll.offset().x.clamp(-max, px(0.));
                let returning = wheel_pointer.returning.take().is_some();
                let raw = if returning {
                    rubber_input(wheel_pointer.drawn.get(), limit)
                } else {
                    wheel_pointer.overpull.get()
                };
                let displayed = logical + raw;
                let precise = event.delta.precise() || reduced;
                let previous = wheel_motion.get();
                let target = scroll_target(
                    previous.filter(|_| !precise).map(|motion| motion.to),
                    displayed,
                    delta,
                    max,
                    limit,
                );
                let (_, pending_pull) = split_travel(target, max, limit);
                if pending_pull != px(0.) {
                    wheel_pointer.hold_wheel_until(now + WHEEL_HOLD, owner, window, cx);
                } else {
                    wheel_pointer.wheel_until.set(None);
                }
                wheel_pointer.overpull.set(raw);

                let mut dirty = returning;
                if precise {
                    let (offset, pull) = split_travel(target, max, limit);
                    dirty |=
                        wheel_motion.replace(None).is_some() || offset != logical || pull != raw;
                    wheel_scroll.set_offset(point(offset, px(0.)));
                    wheel_pointer.overpull.set(pull);
                } else if previous.is_some_and(|travel| travel.to == target) {
                    // Ticks at the elastic cap prolong the hold, without restarting motion.
                } else if target != displayed {
                    wheel_motion.set(Some(RailTravel::new(displayed, target, now)));
                    dirty = true;
                } else {
                    dirty |= wheel_motion.replace(None).is_some();
                }
                if dirty {
                    cx.notify(owner);
                }
            })
            .on_mouse_down(MouseButton::Left, move |event, _, _| {
                press_motion.set(None);
                let grabbing = pointer.drawn.get().abs() > px(0.1);
                pointer.returning.set(None);
                pointer.wheel_until.set(None);
                pointer
                    .overpull
                    .set(rubber_input(pointer.drawn.get(), band_limit));
                pointer.moved.set(grabbing);
                pointer
                    .press
                    .set((max > px(0.) || band_limit > px(0.)).then_some(event.position.x));
            })
            .child(capture)
            .child(
                // Stable layout wrapper; the visual pull changes only the child
                // position and must not alter the tracked scroll range.
                div()
                    .w(content_width(state.versions.len()))
                    .h(px(STRIP_ITEM_WIDTH + 2. * STRIP_PADDING))
                    .flex_none()
                    .child(
                        h_stack()
                            .relative()
                            .left(band)
                            .size_full()
                            .gap(px(STRIP_GAP))
                            .items_center()
                            .p(px(STRIP_PADDING))
                            .children(marker.map(|left| {
                                div()
                                    .absolute()
                                    .top(px(STRIP_PADDING))
                                    .left(left)
                                    .size(px(STRIP_ITEM_WIDTH))
                                    .rounded(px(13.))
                                    .bg(c.surface)
                                    .border_1()
                                    .border_color(c.border)
                            }))
                            .children(state.versions.iter().map(|entry| {
                                let (folder, path) = (entry.folder.clone(), entry.path.clone());
                                let pointer = self.pointer.clone();
                                Tooltip::new(entry.display_name()).attach(
                                    div()
                                        .id(path.clone())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .size(px(STRIP_ITEM_WIDTH))
                                        .flex_none()
                                        .rounded(px(13.))
                                        .border_1()
                                        .border_color(transparent_black())
                                        .hover(|s| s.bg(c.accent_wash.opacity(0.47)))
                                        .active(|s| s.opacity(0.78))
                                        .tab_index(0)
                                        .cursor_pointer()
                                        .focus_visible(|s| s.border_color(c.accent))
                                        .child(instance::art(entry, px(30.), px(6.3)))
                                        .on_click(move |event, _, cx| {
                                            if !event.is_keyboard() && pointer.moved.get() {
                                                return;
                                            }
                                            cx.update_global(|state: &mut ManagePageState, _| {
                                                state.select(&folder, &path)
                                            });
                                        }),
                                )
                            })),
                    ),
            );
        let add = Tooltip::new(t!("common.go_download")).attach(
            div()
                .id("home-add-instance")
                .flex()
                .items_center()
                .justify_center()
                .size(px(STRIP_ITEM_WIDTH))
                .flex_none()
                .rounded(px(10.))
                .tab_index(0)
                .cursor_pointer()
                .hover(|style| style.bg(c.surface_hover))
                .active(|style| style.opacity(0.78))
                .focus_visible(|style| style.underline().text_color(c.accent_text))
                .child(themed_icon(lucide_gpui::icon!(plus), 19., c.text_secondary))
                .on_click(|_, _, cx| crate::ui::main_window::show_add_instance(cx)),
        );
        h_stack()
            .items_center()
            .gap(px(STRIP_GAP))
            .when(!state.versions.is_empty(), |group| group.child(rail))
            .child(add)
            .into_any_element()
    }
}

fn rail_motion(offset: Pixels) -> SpringValue {
    SpringValue::new(offset / px(1.)).with_spring(apple_spring(0.19, 1.))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn wheel_travel_is_monotone_and_ends_at_exact_boundary() {
        let now = Instant::now();
        for (from, to) in [(px(0.), px(-224.)), (px(-130.), px(0.))] {
            let motion = RailTravel::new(from, to, now);
            let mut previous = from;
            for ms in 0..=240 {
                let (point, _) = motion.sample(now + Duration::from_millis(ms));
                assert!(point >= from.min(to) && point <= from.max(to));
                assert!(if to < from {
                    point <= previous
                } else {
                    point >= previous
                });
                previous = point;
            }
            assert_eq!(motion.sample(now + SCROLL_EASE), (to, true));
        }
    }

    #[::core::prelude::v1::test]
    fn wheel_reverses_from_displayed_position_and_clamps() {
        assert_eq!(
            scroll_target(Some(px(-112.)), px(-40.), px(-56.), px(200.), px(0.)),
            px(-168.)
        );
        assert_eq!(
            scroll_target(Some(px(-112.)), px(-40.), px(20.), px(200.), px(0.)),
            px(-20.)
        );
        assert_eq!(
            scroll_target(Some(px(-168.)), px(-100.), px(-56.), px(200.), px(0.)),
            px(-200.)
        );
    }

    #[::core::prelude::v1::test]
    fn selection_reveals_only_when_outside_the_rail() {
        assert_eq!(reveal_offset(2, px(222.), px(0.), px(224.)), None);
        assert_eq!(reveal_offset(4, px(222.), px(0.), px(224.)), Some(px(-56.)));
        assert_eq!(
            reveal_offset(7, px(222.), px(0.), px(224.)),
            Some(px(-224.))
        );
    }

    #[::core::prelude::v1::test]
    fn drag_without_elasticity_keeps_immediate_reversal() {
        let max = px(224.);
        let zero = px(0.);
        assert_eq!(drag_step(zero, zero, px(-5.), false, max, zero), None);
        assert_eq!(
            drag_step(zero, zero, px(-7.), false, max, zero),
            Some((px(-1.), zero))
        );
        assert_eq!(
            drag_step(-max, zero, px(-90.), true, max, zero),
            Some((-max, zero))
        );
        assert_eq!(
            drag_step(-max, zero, px(1.), true, max, zero),
            Some((px(-223.), zero))
        );
    }

    #[::core::prelude::v1::test]
    fn rubber_band_resists_symmetrically_and_can_be_regrabbed() {
        let limit = px(112.);
        let near = rubber_distance(px(70.), limit);
        let far = rubber_distance(px(280.), limit);
        assert!(near < px(70.) && far > near && far < limit);
        assert_eq!(rubber_distance(px(-280.), limit), -far);
        assert!((rubber_input(far, limit) - px(280.)).abs() < px(0.02));
        let (offset, raw) = drag_step(px(-200.), px(0.), px(-150.), true, px(224.), limit).unwrap();
        assert_eq!(offset, px(-224.));
        assert_eq!(raw, px(-126.));
        assert_eq!(
            drag_step(offset, raw, px(1.), true, px(224.), limit),
            Some((offset, px(-125.)))
        );
    }

    #[::core::prelude::v1::test]
    fn edge_instances_keep_gutters_when_revealed() {
        assert_eq!(
            reveal_offset(7, px(222.), px(-168.), px(224.)),
            Some(px(-224.))
        );
        assert_eq!(reveal_offset(4, px(222.), px(-224.), px(224.)), None);
        assert_eq!(
            reveal_offset(3, px(222.), px(-224.), px(224.)),
            Some(px(-168.))
        );
        assert_eq!(
            reveal_offset(0, px(222.), px(-224.), px(224.)),
            Some(px(0.))
        );
    }

    #[::core::prelude::v1::test]
    fn repeated_wheel_ticks_share_the_drag_cap_and_reverse_from_screen() {
        let max = px(224.);
        let limit = px(112.);
        let mut target = -max;
        for _ in 0..12 {
            target = scroll_target(Some(target), -max, px(-56.), max, limit);
        }
        let (offset, pull) = split_travel(target, max, limit);
        assert_eq!(offset, -max);
        assert_eq!(pull, -limit * 4.);
        assert_eq!(
            rubber_distance(pull, limit),
            rubber_distance(
                drag_step(-max, px(0.), px(-672.), true, max, limit)
                    .unwrap()
                    .1,
                limit
            )
        );
        assert_eq!(
            scroll_target(Some(target), -max + px(-220.), px(56.), max, limit),
            -max + px(-164.),
        );
        assert_eq!(scroll_target(None, px(0.), px(56.), px(0.), limit), px(56.));
    }

    #[::core::prelude::v1::test]
    fn version_rail_centers_short_lists_and_bounds_long_lists() {
        assert_eq!(strip_width(px(1069.), 0), px(0.));
        assert_eq!(strip_width(px(1069.), 4), px(222.));
        assert_eq!(strip_width(px(760.), 32), px(222.));
        assert_eq!(strip_width(px(200.), 32), px(134.));
    }
}
