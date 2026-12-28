//! Per-window hover handoff and placement for simple, noninteractive control tips.
use super::*;

const HANDOFF_WINDOW: Duration = Duration::from_millis(350);

/// Only the currently armed passive tip is tracked. A ticket identifies the
/// logical source; a hitbox identifies its geometry in a committed frame.
pub(super) struct PassiveTooltipLease {
    ticket: TooltipId,
    hitbox: HitboxId,
    cancel: Rc<dyn Fn(&mut Window, TooltipId, bool, bool)>,
}

#[derive(Clone, Copy, Default)]
pub(super) enum PassiveTooltipBinding {
    #[default]
    Replayed,
    Current(HitboxId),
    Ambiguous,
    Rejected,
}

#[derive(Clone, Copy)]
pub(crate) struct TooltipSource {
    view: EntityId,
    bounds: Bounds<Pixels>,
    left_at: Option<Instant>,
    instant: bool,
}

impl TooltipSource {
    fn can_handoff(self, next: Bounds<Pixels>, now: Instant, visible: bool) -> bool {
        let warm = match self.left_at {
            Some(left) => now.saturating_duration_since(left) <= HANDOFF_WINDOW,
            None => visible,
        };
        // A neighboring button can be separated by whitespace. Jumping to a
        // different part of the window should still require deliberate hover.
        warm && self.bounds.dilate(px(24.)).intersects(&next)
    }
}

impl Window {
    pub(crate) fn arm_passive_tooltip(
        &mut self,
        hitbox: HitboxId,
        cancel: impl Fn(&mut Window, TooltipId, bool, bool) + 'static,
    ) -> Option<TooltipId> {
        let rank = self.mouse_hit_test.tooltip_source_rank(hitbox)?;
        if self.passive_tooltip.as_ref().is_some_and(|lease| {
            self.mouse_hit_test.tooltip_source_rank(lease.hitbox).is_some_and(|prior| prior < rank)
        }) {
            return None;
        }
        if self.passive_tooltip.is_some() {
            self.dismiss_passive_tooltip(true);
        }
        let ticket = TooltipId(self.next_tooltip_id.0);
        self.next_tooltip_id.0 = self.next_tooltip_id.0.wrapping_add(1);
        self.passive_tooltip = Some(PassiveTooltipLease { ticket, hitbox, cancel: Rc::new(cancel) });
        Some(ticket)
    }

    pub(crate) fn dismiss_passive_tooltip(&mut self, handoff: bool) {
        self.finish_passive_tooltip(handoff, true);
    }

    fn finish_passive_tooltip(&mut self, handoff: bool, redraw: bool) {
        if !handoff {
            self.tooltip_source = None;
        }
        if let Some(lease) = self.passive_tooltip.take() {
            (lease.cancel)(self, lease.ticket, handoff, redraw);
        }
    }

    pub(crate) fn dismiss_passive_tooltip_ticket(&mut self, ticket: TooltipId) {
        if self.passive_tooltip.as_ref().is_some_and(|lease| lease.ticket == ticket) {
            self.dismiss_passive_tooltip(false);
        }
    }

    pub(crate) fn bind_passive_tooltip(&mut self, ticket: TooltipId, hitbox: HitboxId) {
        if !self.passive_tooltip.as_ref().is_some_and(|lease| lease.ticket == ticket) {
            return;
        }
        // An ordinarily rebuilt element gets a new hitbox. Replayed elements
        // keep their existing hitbox; do not rewrite its ID or share it.
        self.passive_tooltip_binding = match self.passive_tooltip_binding {
            PassiveTooltipBinding::Replayed => PassiveTooltipBinding::Current(hitbox),
            _ => PassiveTooltipBinding::Ambiguous,
        };
    }

    fn passive_tooltip_input_allowed(&self, cx: &App) -> bool {
        self.is_window_active() && !self.pointer_outside && !self.last_input_was_keyboard()
            && !self.scroll_view_hover_suppressed() && !cx.has_active_drag()
    }

    pub(crate) fn passive_tooltip_still_hovered(&self, ticket: TooltipId, cx: &App) -> bool {
        self.passive_tooltip_input_allowed(cx)
            && self.passive_tooltip.as_ref().is_some_and(|lease| {
                lease.ticket == ticket
                    && self.mouse_hit_test.hovering_tooltip_source(lease.hitbox)
            })
    }

    pub(crate) fn passive_tooltip_bounds(&self, ticket: TooltipId) -> Option<Bounds<Pixels>> {
        let lease = self.passive_tooltip.as_ref().filter(|lease| lease.ticket == ticket)?;
        self.rendered_frame.hitboxes.clipped_bounds_for_id(lease.hitbox)
    }

    pub(super) fn reconcile_passive_tooltip_move(&mut self, pressed: bool, cx: &App) {
        let allowed = !pressed && self.passive_tooltip_input_allowed(cx);
        if self.passive_tooltip.as_ref().is_some_and(|lease| {
            !allowed || !self.mouse_hit_test.hovering_tooltip_source(lease.hitbox)
        }) {
            self.dismiss_passive_tooltip(allowed);
        }
    }

    /// Validate pending tips as well as laid-out tips after prepaint, when child clips,
    /// retained scroll positions, and overlays are all represented in the next hit test.
    pub(super) fn reconcile_passive_tooltip_prepaint(&mut self, cx: &App) -> Option<HitTest> {
        let lease = self.passive_tooltip.as_ref()?;
        let hitbox = match self.passive_tooltip_binding {
            PassiveTooltipBinding::Replayed => Some(lease.hitbox),
            PassiveTooltipBinding::Current(hitbox) => Some(hitbox),
            PassiveTooltipBinding::Ambiguous | PassiveTooltipBinding::Rejected => None,
        };
        let hits = self.pointer_hit_test(&self.next_frame, self.mouse_position);
        if !self.passive_tooltip_input_allowed(cx)
            || !hitbox.is_some_and(|id| hits.hovering_tooltip_source(id))
        {
            // The new frame may still miss its budget in paint. Do not cancel
            // the old (committed) target unless this frame actually commits.
            self.passive_tooltip_binding = PassiveTooltipBinding::Rejected;
        }
        Some(hits)
    }

    pub(super) fn passive_tooltip_prepaint_accepted(&self, ticket: TooltipId) -> bool {
        !matches!(self.passive_tooltip_binding, PassiveTooltipBinding::Rejected)
            && self.passive_tooltip.as_ref().is_some_and(|lease| lease.ticket == ticket)
    }

    pub(super) fn commit_passive_tooltip_binding(&mut self) {
        if matches!(self.passive_tooltip_binding, PassiveTooltipBinding::Rejected) {
            self.finish_passive_tooltip(false, false);
            return;
        }
        if let (Some(lease), PassiveTooltipBinding::Current(hitbox)) =
            (&mut self.passive_tooltip, &self.passive_tooltip_binding)
        {
            lease.hitbox = *hitbox;
        }
        if let (Some(source), Some(lease)) = (&mut self.tooltip_source, &self.passive_tooltip)
            && source.left_at.is_none()
            && let Some(bounds) = self.rendered_frame.hitboxes.clipped_bounds_for_id(lease.hitbox)
        {
            source.bounds = bounds;
        }
    }

    pub(crate) fn can_handoff_tooltip(&self, bounds: Bounds<Pixels>) -> bool {
        self.tooltip_source.is_some_and(|source| {
            source.can_handoff(bounds, Instant::now(), self.tooltip_bounds.is_some())
        })
    }

    pub(crate) fn begin_control_tooltip(
        &mut self,
        view: EntityId,
        bounds: Bounds<Pixels>,
        instant: bool,
    ) {
        self.tooltip_source = Some(TooltipSource {
            view,
            bounds,
            left_at: None,
            instant,
        });
    }

    pub(crate) fn leave_control_tooltip(&mut self, view: EntityId) {
        if let Some(source) = self.tooltip_source.as_mut()
            && source.view == view
            && source.left_at.is_none()
        {
            // Opening, then immediately losing the pointer before the first
            // paint, must not prime the entire toolbar.
            if self.tooltip_bounds.is_some() {
                source.left_at = Some(Instant::now());
            } else {
                self.tooltip_source = None;
            }
        }
    }

    /// True only for a presentation handed off from a nearby visible control.
    /// A tooltip view can skip its entrance on this path; other windows and
    /// unrelated overlays never inherit the handoff.
    pub fn tooltip_is_instant(&self, view: EntityId) -> bool {
        self.tooltip_source
            .is_some_and(|source| source.view == view && source.instant)
    }

    pub(super) fn placed_tooltip_bounds(
        &self,
        view: EntityId,
        pointer: Point<Pixels>,
        measured: Size<Pixels>,
        hitbox: Option<HitboxId>,
    ) -> Bounds<Pixels> {
        let source = self
            .tooltip_source
            .filter(|s| s.view == view)
            .map(|s| {
                hitbox.and_then(|id| self.next_frame.hitboxes.clipped_bounds_for_id(id))
                    .unwrap_or(s.bounds)
            });
        if let Some(mask) = self.managed_client_mask() {
            let origin = mask.bounds.origin;
            // Keep tooltips inside the client surface, not the transparent shadow.
            return place(
                source.map(|bounds| Bounds::new(bounds.origin - origin, bounds.size)),
                pointer - origin,
                measured,
                mask.bounds.size,
            ) + origin;
        }
        place(source, pointer, measured, self.viewport_size())
    }
}

fn place(
    source: Option<Bounds<Pixels>>,
    pointer: Point<Pixels>,
    measured: Size<Pixels>,
    viewport: Size<Pixels>,
) -> Bounds<Pixels> {
    // Keep the one-pixel cursor bridge for interactive or custom tips.
    // A plain label instead belongs to its trigger and never covers it
    // when there is room on the other side.
    let (x, top, bottom, gap, inset) = if let Some(source) = source {
        (
            source.center().x - measured.width / 2.,
            source.top(),
            source.bottom(),
            px(7.),
            px(8.),
        )
    } else {
        let mut x = pointer.x + px(1.);
        if x + measured.width > viewport.width {
            x = pointer.x - measured.width - px(1.);
        }
        (x, pointer.y, pointer.y, px(1.), px(0.))
    };
    let below = bottom + gap;
    let above = top - gap - measured.height;
    let y = if below + measured.height <= viewport.height - inset {
        below
    } else if above >= inset || top > viewport.height - bottom {
        above
    } else {
        below
    };
    let fit = |origin: Pixels, available: Pixels| {
        let free = available.max(px(0.));
        let margin = inset.min(free / 2.);
        origin.clamp(margin, free - margin)
    };
    Bounds::new(
        point(
            fit(x, viewport.width - measured.width),
            fit(y, viewport.height - measured.height),
        ),
        measured,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{InteractiveElement, StatefulInteractiveElement, TestAppContext, WindowOptions, div};

    struct TooltipFixture;

    impl Render for TooltipFixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().bg(crate::white()).child(
                div()
                    .id("target")
                    .absolute()
                    .left(px(24.))
                    .top(px(24.))
                    .size(px(52.))
                    .tooltip(|_, cx| cx.new(|_| StaticTooltip).into()),
            )
        }
    }

    struct StaticTooltip;

    impl Render for StaticTooltip {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(96.))
                .h(px(24.))
                .bg(crate::red())
                .shadow(vec![BoxShadow {
                    color: crate::black().opacity(0.4),
                    blur_radius: px(4.),
                    spread_radius: px(0.),
                    offset: point(px(0.), px(2.)),
                }])
        }
    }

    fn move_pointer(window: &mut Window, position: Point<Pixels>, cx: &mut App) {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );
    }

    #[gpui::test]
    fn static_passive_tooltip_removal_damages_the_previous_bubble(cx: &mut TestAppContext) {
        let handle = cx.update(|cx| {
            cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| TooltipFixture))
                .expect("open test window")
        });
        cx.update_window(handle.into(), |_, window, cx| {
            window.active.set(true);
            window.draw(cx).clear();
            move_pointer(window, point(px(42.), px(42.)), cx);
            assert!(window.passive_tooltip.is_some(), "dwell should arm");
        }).unwrap();
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(250));
        cx.run_until_parked();

        cx.update_window(handle.into(), |_, window, cx| {
            window.draw(cx).clear();
            let (_, old) = window.rendered_frame.painted_tooltip.expect("tooltip painted");
            let visible = window.tooltip_bounds.as_ref().unwrap().bounds.scale(window.scale_factor);
            assert!(old.size.height > visible.size.height, "paint footprint includes shadow");
            assert!(window.present().is_accepted());

            move_pointer(window, point(px(12.), px(12.)), cx);
            assert!(window.passive_tooltip.is_none(), "pointer left the committed hitbox");
            window.draw(cx).clear();
            assert!(window.rendered_frame.painted_tooltip.is_none());
            assert!(window.needs_present.get());
            assert!(window.render_dirty_region.rects().iter().any(|damage| {
                damage.bounds.intersect(&old) == old
            }), "the old bubble including its shadow must be repainted");
        }).unwrap();
    }

    #[gpui::test]
    fn passive_lease_uses_frontmost_and_commits_only_authoritative_binding(cx: &mut TestAppContext) {
        let context = cx.add_empty_window();
        context.update(|window, cx| {
            window.active.set(true);
            window.mouse_position = point(px(16.), px(16.));
            window.pointer_outside = false;
            let hitbox = |id, behavior| Hitbox {
                id: HitboxId::for_test(id),
                bounds: button(0., 0.),
                content_mask: crate::ContentMask::new(button(0., 0.)),
                behavior,
            };
            let parent = hitbox(1, HitboxBehavior::Normal);
            let child = hitbox(2, HitboxBehavior::Normal);
            window.rendered_frame.hitboxes.push(parent.clone());
            window.rendered_frame.hitboxes.push(child.clone());
            window.mouse_hit_test = window.pointer_hit_test(&window.rendered_frame, window.mouse_position);
            let cancelled = Rc::new(Cell::new(None));
            let ticket = window.arm_passive_tooltip(child.id, {
                let cancelled = cancelled.clone();
                move |_, _, handoff, redraw| cancelled.set(Some((handoff, redraw)))
            }).expect("frontmost hitbox");
            assert!(window.arm_passive_tooltip(parent.id, |_, _, _, _| {}).is_none());

            let rebuilt = hitbox(3, HitboxBehavior::Normal);
            let popup = hitbox(4, HitboxBehavior::BlockMouse);
            window.next_frame.hitboxes.push(rebuilt.clone());
            window.next_frame.hitboxes.push(popup);
            window.bind_passive_tooltip(ticket, rebuilt.id);
            window.reconcile_passive_tooltip_prepaint(cx);
            assert!(!window.passive_tooltip_prepaint_accepted(ticket));
            assert!(window.passive_tooltip_still_hovered(ticket, cx), "candidate must not cancel committed dwell");
            assert_eq!(cancelled.get(), None);

            window.passive_tooltip_binding = Default::default();
            window.next_frame.hitboxes.clear();
            window.next_frame.hitboxes.push(rebuilt.clone());
            window.bind_passive_tooltip(ticket, rebuilt.id);
            window.reconcile_passive_tooltip_prepaint(cx);
            assert!(window.passive_tooltip_prepaint_accepted(ticket));
            mem::swap(&mut window.rendered_frame, &mut window.next_frame);
            window.mouse_hit_test = window.pointer_hit_test(&window.rendered_frame, window.mouse_position);
            window.commit_passive_tooltip_binding();
            assert!(window.passive_tooltip_still_hovered(ticket, cx), "dwell follows the committed rebuilt hitbox");
        });
    }

    fn button(x: f32, y: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(36.), px(36.)))
    }

    #[test]
    fn tooltip_handoff_requires_a_visible_or_recent_neighbor() {
        let now = Instant::now();
        let mut source = TooltipSource {
            view: EntityId::from(1_u64),
            bounds: button(16., 24.),
            left_at: None,
            instant: false,
        };
        let adjacent = button(58., 24.);
        assert!(!source.can_handoff(adjacent, now, false));
        assert!(source.can_handoff(adjacent, now + Duration::from_secs(10), true));
        assert!(!source.can_handoff(button(280., 24.), now, true));
        source.left_at = Some(now);
        assert!(source.can_handoff(adjacent, now + HANDOFF_WINDOW, false));
        assert!(!source.can_handoff(adjacent, now + Duration::from_millis(351), false));
    }

    #[test]
    fn tooltip_centers_flips_and_clamps_at_window_edges() {
        let view = size(px(400.), px(240.));
        let label = size(px(120.), px(32.));
        let at = |x, y| place(Some(button(x, y)), Point::default(), label, view);
        assert_eq!(at(140., 24.).origin, point(px(98.), px(67.)));
        assert_eq!(at(0., 0.).left(), px(8.));
        assert_eq!(at(364., 204.).right(), px(392.));
        assert_eq!(at(364., 204.).bottom(), px(197.));
        let tiny = place(
            Some(button(0., 0.)),
            Point::default(),
            label,
            size(px(40.), px(20.)),
        );
        assert_eq!(tiny.origin, Point::default());
        let cursor = place(None, point(px(235.), px(223.)), label, view);
        assert_eq!(cursor.origin, point(px(236.), px(190.)));
    }
}
