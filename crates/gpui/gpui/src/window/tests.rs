use super::frame_lifecycle::DIRTY_FRAME_BACKPRESSURE_BUDGET;
use super::state::PresentationState;
use super::*;
use crate::{
    Animation, AnimationDriver, AnimationExt, AnimationProperty, AnimationSequence, AnimationSpec,
    Easing, ElementId, GlobalElementId, InspectorElementId, Primitive, RepeatMode,
    TestAppContext, TransitionProperty, WindowOptions, snapshot, point, px,
    size,
};
use std::{cell::Cell, cell::RefCell, rc::Rc};

mod completion_render;
mod incremental_scene_oracle;
mod ime_geometry;
mod native_close;
mod presentation_ownership;
mod resize;
mod sampled_animation;
mod vertical_edges;

#[cfg(test)]
#[derive(Default)]
struct EmptyTestView;

#[cfg(test)]
impl Render for EmptyTestView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        crate::div()
    }
}

struct TextLeavesView {
    show_text: bool,
}

impl Render for TextLeavesView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut root = crate::div().key_context("TextLeaves");
        if self.show_text {
            root = root
                .child("static text")
                .child(String::from("shared text"))
                .child(crate::StyledText::new("styled text"));
        }
        root
    }
}

#[gpui::test]
fn pure_text_leaves_keep_the_ancestor_dispatch_route(cx: &mut TestAppContext) {
    let (root, context) = cx.add_window_view(|_, _| TextLeavesView { show_text: false });
    context.update(|window, cx| {
        let node_count = window.rendered_frame.dispatch_tree.len();
        let owner = root.entity_id();
        root.update(cx, |view, cx| {
            view.show_text = true;
            cx.notify();
        });
        window.draw(cx).clear();
        let tree = &window.rendered_frame.dispatch_tree;
        assert_eq!(tree.len(), node_count);
        assert!(tree.has_view_route(owner));
    });
}

#[gpui::test]
fn decorative_leaves_share_routes_and_keep_their_quads(cx: &mut TestAppContext) {
    struct Tiles(bool);
    impl Render for Tiles {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let root = crate::div().key_context("Tiles");
            if self.0 {
                root.child(crate::div().size(px(12.)).bg(crate::red()))
                    .child(crate::div().key_context("Keyboard").size(px(12.)).bg(crate::blue()))
            } else {
                root
            }
        }
    }

    let (root, context) = cx.add_window_view(|_, _| Tiles(false));
    context.update(|window, cx| {
        let before = window.rendered_frame.dispatch_tree.len();
        root.update(cx, |view, _| view.0 = true);
        window.refresh();
        window.draw(cx).clear();
        assert_eq!(window.rendered_frame.scene().quads.len(), 2);
        assert_eq!(window.rendered_frame.dispatch_tree.len(), before + 1);
        assert!(window.rendered_frame.dispatch_tree.has_view_route(root.entity_id()));
    });
}

#[gpui::test]
fn hover_leaf_matches_regular_fill_across_entry_and_exit(cx: &mut TestAppContext) {
    struct Tile(bool);
    impl Render for Tile {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let tile = crate::div().id("tile").size(px(24.)).rounded(px(15.))
                .bg(crate::red()).hover(|style| style.bg(crate::blue()).rounded(px(3.)));
            if self.0 { tile.key_context("ReferenceTile") } else { tile }
        }
    }
    let (root, context) = cx.add_window_view(|_, _| Tile(false));
    context.update(|window, cx| {
        let mut at = |input| {
            window.dispatch_event(input, cx);
            let mut draw = |regular| {
                root.update(cx, |view, _| view.0 = regular);
                window.refresh();
                window.draw(cx).clear();
                window.rendered_frame.scene().quads.iter().copied().collect::<Vec<_>>()
            };
            let result = draw(false);
            assert_eq!(result, draw(true));
            result
        };
        let motion = |position| PlatformInput::MouseMove(MouseMoveEvent {
            position, pressed_button: None, modifiers: Modifiers::default(),
        });
        let normal = at(motion(point(px(60.), px(60.))));
        let position = point(px(8.), px(8.));
        let hover = at(motion(position));
        assert_eq!(normal.len(), 1);
        assert_ne!(normal, hover);
        assert_eq!(normal, at(PlatformInput::MouseExited(MouseExitEvent {
            position, ..Default::default()
        })));
    });
}

#[gpui::test]
fn passive_leaf_matches_regular_div_paint(cx: &mut TestAppContext) {
    #[derive(Default)]
    struct Tile {
        regular: bool,
        decorated: bool,
        clipped: bool,
    }
    impl Render for Tile {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mut tile = crate::div().absolute().size(px(32.)).bg(crate::red());
            if self.decorated {
                tile = tile
                    .border_1()
                    .border_color(crate::blue())
                    .rounded(px(5.))
                    .opacity(0.6)
                    .scale(1.25);
            }
            if self.clipped {
                tile = tile.left(px(80.));
            }
            let tile = if self.regular {
                tile.id("regular-tile").into_any_element()
            } else {
                tile.into_any_element()
            };
            crate::div().relative().size(px(40.)).overflow_hidden().child(tile)
        }
    }

    let (root, context) = cx.add_window_view(|_, _| Tile::default());
    context.update(|window, cx| {
        for (decorated, clipped) in [(false, false), (false, true), (true, false)] {
            let mut draw = |regular| {
                root.update(cx, |view, _| {
                    *view = Tile {
                        regular,
                        decorated,
                        clipped,
                    }
                });
                window.refresh();
                window.draw(cx).clear();
                window
                    .rendered_frame
                    .scene()
                    .quads
                    .iter()
                    .copied()
                    .collect::<Vec<_>>()
            };
            let passive = draw(false);
            assert_eq!(passive, draw(true));
            if clipped {
                assert!(passive.is_empty());
            } else if decorated {
                assert!(passive.len() > 1);
            } else {
                assert_eq!(passive.len(), 1);
            }
        }
    });
}

/// Simulates the recent-input guard expiring *inside* a long-running render.
/// The started generation must never upgrade to progressive-abortable because
/// its early element states may already have been moved without snapshots.
struct LateProgressiveAbortView {
    trigger: bool,
    candidate_was_aborted: Rc<Cell<bool>>,
}

impl Render for LateProgressiveAbortView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if self.trigger {
            window
                .last_input_timestamp
                .set(Instant::now() - Duration::from_secs(2));
            window.test_expire_draw_budget();
            window.degrade_current_draw();
            self.candidate_was_aborted.set(window.draw_was_degraded());
        }
        crate::div().child("progressive-frame-latch")
    }
}

#[gpui::test]
fn progressive_abort_never_upgrades_after_recent_input_expires_mid_frame(cx: &mut TestAppContext) {
    let aborted = Rc::new(Cell::new(false));
    let (view, mut context) = cx.add_window_view(|_, _| LateProgressiveAbortView {
        trigger: false,
        candidate_was_aborted: aborted.clone(),
    });
    context.update(|window, cx| {
        // The first decision is made in begin_draw_cycle, before any element
        // states are transferred. During Render the input guard will expire.
        window.last_input_timestamp.set(Instant::now());
        view.update(cx, |view, _| view.trigger = true);
        window.refresh();
        window.draw(cx).clear();
        assert!(!aborted.get(), "eligibility cannot upgrade during a draw");
        assert!(!window.draw_was_degraded());
        assert!(!window.frame_can_degrade);
    });
}

struct ResizeBudgetView {
    width: Pixels,
    expire_budget: bool,
}

impl Render for ResizeBudgetView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if self.expire_budget {
            window.test_expire_draw_budget();
        }
        crate::div().child(crate::deferred(
            crate::div().w(self.width).h(px(24.0)).bg(crate::white()),
        ))
    }
}

#[gpui::test]
fn live_resize_commits_new_geometry_after_draw_budget_expires(cx: &mut TestAppContext) {
    let (view, mut cx) = cx.add_window_view(|_, _| ResizeBudgetView {
        width: px(40.0),
        expire_budget: false,
    });
    cx.update(|window, cx| {
        window
            .last_input_timestamp
            .set(Instant::now() - Duration::from_secs(2));
        window.test_expire_draw_budget();
        assert!(window.draw_budget_exhausted());
        window.live_resize_active = true;
        view.update(cx, |view, _cx| {
            view.width = px(80.0);
            view.expire_budget = true;
        });
        window.refresh();
        window.draw(cx).clear();
        assert!(!window.draw_was_degraded());
        assert!(
            window
                .rendered_frame
                .scene()
                .quads
                .iter()
                .any(|quad| { quad.bounds.size.width == px(80.0).scale(window.scale_factor) })
        );
    });
}

struct SceneAnimationSpecRetargetView {
    easing: Easing,
}

impl Render for SceneAnimationSpecRetargetView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        crate::div()
            .w(px(40.0))
            .h(px(24.0))
            .bg(crate::white())
            .with_animation(
                "spec-retarget-opacity",
                Animation::from_spec(
                    AnimationSpec::new(Duration::from_millis(100)).ease(self.easing.clone()),
                )
                .with_property(AnimationProperty::opacity(0.0, 1.0)),
                |element, _| element,
            )
    }
}

struct DirtyScopeRootView {
    child: Entity<EmptyTestView>,
}

#[gpui::test]
fn blinking_quad_shares_translation_and_blink_until_scroll(cx: &mut TestAppContext) {
    struct Caret(bool);

    impl Render for Caret {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let moving = self.0;
            crate::canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    window.paint_blinking_quad_with_translation(
                        "sliding-caret",
                        crate::fill(bounds, crate::white()),
                        Duration::from_millis(500),
                        moving.then(|| (
                            point(px(-10.), px(20.)),
                            AnimationSpec::new(Duration::from_millis(100)),
                        )),
                    );
                },
            )
            .w(px(2.))
            .h(px(20.))
        }
    }

    let (view, visual) = cx.add_window_view(|_, _| Caret(true));
    let id = visual.update(|window, _| {
        let id = window.rendered_frame.scene().quads[0].animation_id.unwrap();
        let now = window.animation_time() + Duration::from_millis(50);
        let values = window.animation_engine.borrow().scene_values(now);
        assert_eq!(values.len(), 2);
        assert!(values.iter().all(|value| value.animation_id == id));
        let offset = values.iter().find(|v| v.property == TransitionProperty::Translation).unwrap();
        assert_eq!(offset.from[0], -10. * window.scale_factor());
        assert_eq!(offset.from[1], 20. * window.scale_factor());
        assert!((offset.progress - 0.5).abs() < 0.001);
        id
    });
    view.update(visual, |view, cx| {
        view.0 = false;
        cx.notify();
    });
    visual.update(|window, _| {
        let values = window.animation_engine.borrow().scene_values(window.animation_time());
        assert_eq!(values.len(), 1);
        assert_eq!(values[0].animation_id, id);
        assert_eq!(values[0].property, TransitionProperty::Opacity);
    });
}

struct HorizontalSpringDecorationView {
    left: Pixels,
}

impl Render for HorizontalSpringDecorationView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        crate::div().child(
            crate::div()
                .absolute()
                .left(self.left)
                .w(px(40.0))
                .h(px(34.0))
                .bg(crate::white())
                .with_animation_group(
                    "horizontal-spring-decoration",
                    crate::AnimationGroup::horizontal_edges(
                        px(-200.0),
                        px(0.0),
                        crate::Spring::default(),
                        crate::Spring::default(),
                    ),
                ),
        )
    }
}

#[gpui::test]
fn horizontal_spring_decoration_binds_painted_quad(cx: &mut TestAppContext) {
    let (_view, cx) = cx.add_window_view(|_, _| HorizontalSpringDecorationView { left: px(200.0) });
    cx.update(|window, _| {
        let quads = &window.rendered_frame.scene().quads;
        assert_eq!(quads.len(), 1);
        assert!(quads[0].animation_id.is_some());
    });
}

#[gpui::test]
fn horizontal_spring_same_distance_retarget_preserves_position(cx: &mut TestAppContext) {
    let (view, visual) =
        cx.add_window_view(|_, _| HorizontalSpringDecorationView { left: px(200.0) });
    let retarget_at =
        visual.update(|window, _| window.animation_time()) + Duration::from_millis(40);
    let (before, old_base) = visual.update(|window, _| {
        window.animation_time.set(retarget_at);
        (
            window.animation_engine.borrow().scene_values(retarget_at),
            window.rendered_frame.scene().quads[0].bounds.origin.x.0,
        )
    });
    view.update(visual, |view, cx| {
        view.left = px(400.0);
        cx.notify();
    });
    visual.update(|window, cx| {
        window.animation_time.set(retarget_at);
        window.draw(cx).clear();
    });
    let (after, new_base) = visual.update(|window, _| {
        (
            window.animation_engine.borrow().scene_values(retarget_at),
            window.rendered_frame.scene().quads[0].bounds.origin.x.0,
        )
    });
    assert_ne!(old_base, new_base);
    assert_eq!(before.len(), 2);
    assert_eq!(after.len(), 2);
    for previous in before {
        let next = after
            .iter()
            .find(|value| value.property == previous.property)
            .unwrap();
        let old_position =
            old_base + previous.from[0] + (previous.to[0] - previous.from[0]) * previous.progress;
        let new_position = new_base + next.from[0] + (next.to[0] - next.from[0]) * next.progress;
        assert!((old_position - new_position).abs() < 0.001);
    }
}

#[gpui::test]
fn horizontal_spring_same_distance_restarts_after_settling(cx: &mut TestAppContext) {
    let (view, visual) =
        cx.add_window_view(|_, _| HorizontalSpringDecorationView { left: px(200.0) });
    let next_at = visual.update(|window, _| window.animation_time()) + Duration::from_secs(60);
    visual.update(|window, _| {
        window.animation_time.set(next_at);
        window.animation_engine.borrow_mut().tick(next_at);
        assert_eq!(window.animation_engine.borrow().active_count(), 0);
    });
    view.update(visual, |view, cx| {
        view.left = px(400.0);
        cx.notify();
    });
    visual.update(|window, cx| {
        window.animation_time.set(next_at);
        window.draw(cx).clear();
        assert_eq!(window.animation_engine.borrow().active_count(), 2);
        let values = window.animation_engine.borrow().scene_values(next_at);
        assert_eq!(values.len(), 2);
        for value in values {
            assert_eq!(value.from[0], -200.0 * window.scale_factor());
            assert_eq!(value.to[0], 0.0);
        }
        assert!(
            window.rendered_frame.scene().quads[0]
                .animation_id
                .is_some()
        );
    });
}

impl Render for DirtyScopeRootView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        crate::div().child(self.child.clone())
    }
}

#[gpui::test]
fn child_invalidation_marks_parent_for_traversal_only(cx: &mut TestAppContext) {
    let (root, child, window) = cx.update(|cx| {
        let child = cx.new(|_| EmptyTestView);
        let window = cx
            .open_window(WindowOptions::default(), |_, cx| {
                cx.new(|_| DirtyScopeRootView {
                    child: child.clone(),
                })
            })
            .unwrap();
        let root = cx.read_window(&window, |root, _| root).unwrap();
        (root, child, AnyWindowHandle::from(window))
    });

    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear();
        window.mark_view_dirty(child.entity_id());
        assert_eq!(
            window.view_dirty_scope(child.entity_id()),
            Some(ViewDirtyScope::Direct)
        );
        assert_eq!(
            window.view_dirty_scope(root.entity_id()),
            Some(ViewDirtyScope::TraversalAncestor)
        );
        let diagnostics = window.dirty_frame_diagnostics.borrow();
        assert_eq!(diagnostics.direct_dirty_views, 1);
        assert_eq!(diagnostics.traversal_ancestor_views, 1);
        drop(diagnostics);

        window.mark_view_dirty(root.entity_id());
        assert_eq!(
            window.view_dirty_scope(root.entity_id()),
            Some(ViewDirtyScope::Direct)
        );
        let diagnostics = window.dirty_frame_diagnostics.borrow();
        assert_eq!(diagnostics.direct_dirty_views, 2);
        assert_eq!(diagnostics.traversal_ancestor_views, 0);
    })
    .unwrap();
}

struct SpliceTestLeaf {
    renders: Rc<Cell<usize>>,
    width: Rc<Cell<Pixels>>,
    changed: Rc<Cell<bool>>,
}

impl Render for SpliceTestLeaf {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        assert_eq!(window.text_style().font_size, px(19.).into());
        self.renders.set(self.renders.get() + 1);
        crate::div().w(self.width.get()).h(px(20.)).bg(if self.changed.get() {
            crate::blue()
        } else {
            crate::red()
        })
    }
}

struct SpliceTestAnchor {
    renders: Rc<Cell<usize>>,
    child: Entity<SpliceTestLeaf>,
}

impl Render for SpliceTestAnchor {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        crate::div().size_full().bg(crate::black()).text_size(px(19.)).child(self.child.clone())
    }
}

#[gpui::test]
fn stable_dirty_leaf_splices_and_changed_layout_adopts_prebuilt(cx: &mut TestAppContext) {
    let anchor_renders = Rc::new(Cell::new(0));
    let leaf_renders = Rc::new(Cell::new(0));
    let width = Rc::new(Cell::new(px(40.)));
    let changed = Rc::new(Cell::new(false));
    let (child, window) = cx.update(|app| {
        let child = app.new(|_| SpliceTestLeaf {
            renders: leaf_renders.clone(), width: width.clone(), changed: changed.clone(),
        });
        let window = app.open_window(WindowOptions::default(), |_, app| {
            app.new(|_| SpliceTestAnchor { renders: anchor_renders.clone(), child: child.clone() })
        }).unwrap();
        (child, AnyWindowHandle::from(window))
    });
    cx.update_window(window, |_, window, app| {
        window.draw(app).clear();
        let anchor_before = anchor_renders.get();
        let leaf_before = leaf_renders.get();
        changed.set(true);
        window.invalidator.set_dirty(false);
        window.force_view_cache_refresh = false;
        window.mark_view_dirty(child.entity_id());
        window.draw(app).clear();
        assert_eq!(anchor_renders.get(), anchor_before, "stable leaf must skip ancestor Render");
        assert_eq!(leaf_renders.get(), leaf_before + 1);

        width.set(px(64.));
        window.invalidator.set_dirty(false);
        window.force_view_cache_refresh = false;
        window.mark_view_dirty(child.entity_id());
        window.draw(app).clear();
        assert_eq!(anchor_renders.get(), anchor_before + 1, "native layout change must rebuild the ancestor");
        assert_eq!(leaf_renders.get(), leaf_before + 2, "fallback must take over the prebuilt gap");
        assert!(window.prebuilt_gaps.is_empty());
        assert!(window.rendered_frame.scene().quads.iter().any(|quad|
            quad.bounds.size.width == px(64.).scale(window.scale_factor)));
    }).unwrap();
}

#[cfg(test)]
#[derive(Default)]
struct PaintedTestView;

#[cfg(test)]
impl Render for PaintedTestView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        crate::div().w(px(1.)).h(px(1.)).bg(crate::white())
    }
}

#[cfg(test)]
struct BackdropBlurTestView {
    show_blur: bool,
}

struct ElementBlurTestView {
    show_blur: bool,
}

impl Render for ElementBlurTestView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        crate::div()
            .size_full()
            .opacity(0.5)
            .child(crate::div().size(px(10.)).bg(crate::rgb(0x00ff00)))
            .when(self.show_blur, |root| {
                root.child(
                    crate::div()
                        .id("element-blur-target")
                        .size(px(40.))
                        .opacity(0.4)
                        .filter_blur(px(3.))
                        .bg(crate::red())
                        .child(
                            crate::div()
                                .size(px(10.))
                                .opacity(0.5)
                                .filter_blur(px(1.))
                                .bg(crate::rgb(0x0000ff)),
                        ),
                )
            })
    }
}

#[cfg(test)]
impl Render for BackdropBlurTestView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let target = crate::div()
            .id("backdrop-blur-target")
            .debug_selector(|| "backdrop-blur-target".to_string())
            .absolute()
            .left(px(10.))
            .top(px(10.))
            .w(px(40.))
            .h(px(20.))
            .opacity(0.4)
            .scale(1.5)
            .bg(crate::red());
        let target = if self.show_blur {
            target.background_blur(px(3.))
        } else {
            target
        };

        let root = crate::div().relative().size_full().opacity(0.5);
        if self.show_blur {
            root.child(target)
        } else {
            root
        }
    }
}

#[cfg(test)]
#[derive(Default)]
struct ClickNotifyTestView {
    clicks: usize,
}

#[cfg(test)]
impl Render for ClickNotifyTestView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::div()
            .id("click-notify-target")
            .debug_selector(|| "click-notify-target".to_string())
            .w(px(100.))
            .h(px(100.))
            .on_click(cx.listener(|view, _, _, cx| {
                view.clicks += 1;
                cx.notify();
            }))
    }
}

fn test_global_element_id(name: &'static str) -> GlobalElementId {
    GlobalElementId::from_path(&[ElementId::from(name)])
}

#[cfg(test)]
impl Window {
    pub(crate) fn test_set_refreshing(&mut self, refreshing: bool) {
        self.refreshing = refreshing;
    }

    pub(crate) fn test_reset_before_first_frame(&mut self) {
        self.has_completed_rendered_frame = false;
        self.rendered_frame.clear();
        self.next_frame.clear();
        self.presentation_state = PresentationState::default();
        *self.frame_clock_state.get_mut() = Default::default();
        self.next_frame_callbacks.borrow_mut().clear();
        self.invalidator.set_phase(DrawPhase::None);
        self.invalidator.set_dirty(false);
        self.refreshing = false;
        self.dirty_frame_scheduled = false;
        self.dirty_frame_throttle_pending = false;
        self.dirty_frame_deferred_pending = false;
        self.needs_present.set(false);
        self.recovering_degraded_draw = false;
        self.last_input_timestamp
            .set(Instant::now() - Duration::from_secs(2));
        self.force_view_cache_refresh = true;
    }

    pub(crate) fn test_has_completed_rendered_frame(&self) -> bool {
        self.has_completed_rendered_frame
    }

    pub(crate) fn test_expire_draw_budget(&mut self) {
        self.has_completed_rendered_frame = true;
        self.recovering_degraded_draw = false;
        self.draw_deadline = Some(Instant::now() - Duration::from_millis(1));
    }

    pub(crate) fn test_inactive_animation_frame_pending(&self) -> bool {
        self.inactive_animation_frame_pending.get()
    }

    pub(crate) fn test_image_animation_frame_pending(&self) -> bool {
        !self.image_animation_deadline_pending.borrow().is_empty()
    }

    pub(crate) fn test_deadline_invalidation_pending(&self) -> bool {
        !self.deadline_invalidation_pending.borrow().is_empty()
    }

    pub(crate) fn test_dirty_frame_throttle_pending(&self) -> bool {
        self.dirty_frame_throttle_pending && self.invalidator.is_dirty()
    }

    pub(crate) fn test_dirty_frame_deferred_pending(&self) -> bool {
        self.dirty_frame_deferred_pending && self.invalidator.is_dirty()
    }

    pub(crate) fn test_dirty_frame_notify_invalidations(&self) -> usize {
        self.dirty_frame_diagnostics.borrow().notify_invalidations
    }

    pub(crate) fn test_dirty_frame_first_notify_entity(&self) -> Option<EntityId> {
        self.dirty_frame_diagnostics.borrow().first_notify_entity
    }

    pub(crate) fn test_complete_frame(
        &mut self,
        _drawn_frame_duration: Option<Duration>,
        _cx: &mut App,
    ) {
        self.complete_frame(FrameCompletion::Normal);
    }

    pub(crate) fn test_set_active_drag(&mut self, cx: &mut App, cursor_offset: Point<Pixels>) {
        cx.active_drag = Some(AnyDrag {
            value: Arc::new(()),
            view: cx.new(|_| EmptyTestView).into(),
            cursor_offset,
            cursor_style: None,
        });
    }

    pub(crate) fn test_schedule_image_frame(
        &mut self,
        entity: EntityId,
        deadline: Instant,
        cx: &App,
    ) {
        self.invalidator.set_phase(DrawPhase::Paint);
        self.with_rendered_view(entity, |window| {
            window.schedule_image_frame(deadline, cx, ImagePipelineConfig::default().animated)
        });
        self.invalidator.set_phase(DrawPhase::None);
    }
}

#[gpui::test]
fn appearance_change_is_deferred_outside_current_app_update(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });
    let observed = Rc::new(Cell::new(None));
    let _subscription = window
        .update(cx, {
            let observed = observed.clone();
            move |_, window, _| {
                window.observe_window_appearance(move |window, _| {
                    observed.set(Some(window.appearance()));
                })
            }
        })
        .unwrap();
    let test_window = cx.test_window(window.into());

    cx.update(|_| {
        test_window.simulate_appearance_change(WindowAppearance::Dark);
        assert_eq!(observed.get(), None);
    });
    cx.run_until_parked();

    assert_eq!(observed.get(), Some(WindowAppearance::Dark));
}

#[gpui::test]
fn repeated_refresh_requests_are_coalesced(cx: &mut TestAppContext) {
    let before = snapshot().coalesced_refresh_count;
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });

    window
        .update(cx, |_, window, _| {
            window.test_set_refreshing(false);
            window.refresh();
            window.refresh();
        })
        .unwrap();

    assert!(snapshot().coalesced_refresh_count > before);
}

#[gpui::test]
fn paint_image_reuses_static_atlas_tile_cache(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });
    let image = Arc::new(
        RenderImage::from_raw_pixels(1, 1, ImagePixelFormat::Rgba8, vec![255, 0, 0, 255]).unwrap(),
    );

    window
        .update(cx, |_, window, _| {
            let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(1.0), px(1.0)));
            window.invalidator.set_phase(DrawPhase::Paint);

            window
                .paint_image(bounds, Corners::all(px(0.0)), image.clone(), 0, false)
                .unwrap();
            assert_eq!(window.image_paint_tile_cache.len(), 1);
            let first_tile = *window.image_paint_tile_cache.values().next().unwrap();

            window
                .paint_image(bounds, Corners::all(px(0.0)), image.clone(), 0, false)
                .unwrap();
            assert_eq!(window.image_paint_tile_cache.len(), 1);
            assert_eq!(
                window.image_paint_tile_cache.values().next().copied(),
                Some(first_tile)
            );

            let atlas_key = crate::AtlasKey::from(RenderImageParams {
                image_id: image.id,
                frame_slot: 0,
                pixel_format: ImagePixelFormat::Rgba8,
            });
            window.drop_image(image).unwrap();

            // The Scene built above still references this tile. Dropping the decoded-image owner
            // must not retire GPU residency before Nova submits that Scene.
            assert_eq!(window.image_paint_tile_cache.len(), 1);
            let build_called = Cell::new(false);
            window
                .sprite_atlas
                .ensure_tile_with(atlas_key.clone(), &mut || {
                    build_called.set(true);
                    Ok(Some((
                        size(DevicePixels(1), DevicePixels(1)),
                        Cow::Borrowed(&[255, 0, 0, 255]),
                    )))
                })
                .unwrap();
            assert!(!build_called.get());

            // Once neither committed generation references the sprite, the ordinary liveness prune
            // owns retirement and removes the stale static-image lookup.
            window.next_frame.painter.clear();
            window.rendered_frame.clear();
            window.prune_static_image_atlas_residency();
            assert!(window.image_paint_tile_cache.is_empty());
            window.invalidator.set_phase(DrawPhase::None);
        })
        .unwrap();
}

#[gpui::test]
fn dropping_unpainted_image_leaves_live_static_atlas_entries_untouched(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });
    let painted = Arc::new(
        RenderImage::from_raw_pixels(1, 1, ImagePixelFormat::Rgba8, vec![255, 0, 0, 255]).unwrap(),
    );
    let unpainted = Arc::new(
        RenderImage::from_raw_pixels(1, 1, ImagePixelFormat::Rgba8, vec![0, 255, 0, 255]).unwrap(),
    );
    window.update(cx, |_, window, _| {
        window.invalidator.set_phase(DrawPhase::Paint);
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1.), px(1.)));
        window.paint_image(bounds, Corners::all(px(0.)), painted.clone(), 0, false).unwrap();
        let tile = *window.image_paint_tile_cache.values().next().unwrap();
        // The scratch set is normally empty; a sentinel proves that this
        // nonresident drop does not even enter the scene-liveness collector.
        window.image_paint_live_tiles_scratch.insert((tile.texture_id, tile.tile_id.0));
        window.drop_image(unpainted).unwrap();
        assert_eq!(window.image_paint_live_tiles_scratch.len(), 1);
        assert_eq!(window.image_paint_tile_cache.len(), 1);
        assert_eq!(window.image_paint_tile_cache.values().next().copied(), Some(tile));
        window.image_paint_live_tiles_scratch.clear();
        window.invalidator.set_phase(DrawPhase::None);
    }).unwrap();
}

#[gpui::test]
fn static_image_atlas_residency_follows_two_committed_scene_generations(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });
    let image = Arc::new(
        RenderImage::from_raw_pixels(1, 1, ImagePixelFormat::Rgba8, vec![255, 0, 0, 255]).unwrap(),
    );

    window
        .update(cx, |_, window, _| {
            let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(1.0), px(1.0)));
            window.invalidator.set_phase(DrawPhase::Paint);
            window
                .paint_image(bounds, Corners::all(px(0.0)), image.clone(), 0, false)
                .unwrap();
            window.invalidator.set_phase(DrawPhase::None);
            assert_eq!(window.image_paint_tile_cache.len(), 1);

            // Commit the image frame. Its tile is live in the current scene.
            std::mem::swap(&mut window.rendered_frame, &mut window.next_frame);
            window.prune_static_image_atlas_residency();
            assert_eq!(window.image_paint_tile_cache.len(), 1);
            window.next_frame.clear_for_reuse(&window.rendered_frame);

            // Commit one image-free frame. The immediately previous scene still grants one
            // generation of residency grace, preventing scroll/transition upload thrash.
            std::mem::swap(&mut window.rendered_frame, &mut window.next_frame);
            window.prune_static_image_atlas_residency();
            assert_eq!(window.image_paint_tile_cache.len(), 1);
            window.next_frame.clear_for_reuse(&window.rendered_frame);

            // A second consecutive image-free frame proves the retained scene no longer references
            // the tile. GPU residency is retired even though the decoded source Arc is still alive.
            std::mem::swap(&mut window.rendered_frame, &mut window.next_frame);
            window.prune_static_image_atlas_residency();
            assert!(window.image_paint_tile_cache.is_empty());
            assert!(Arc::strong_count(&image) >= 1);

            // The still-live CPU image can populate GPU residency again on demand.
            window.invalidator.set_phase(DrawPhase::Paint);
            window
                .paint_image(bounds, Corners::all(px(0.0)), image.clone(), 0, false)
                .unwrap();
            window.invalidator.set_phase(DrawPhase::None);
            assert_eq!(window.image_paint_tile_cache.len(), 1);
        })
        .unwrap();
}

#[gpui::test]
fn paint_svg_skips_zero_sized_bounds(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });

    window
        .update(cx, |_, window, cx| {
            let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(16.0)));
            window.invalidator.set_phase(DrawPhase::Paint);

            window
                .paint_svg(
                    bounds,
                    "missing.svg".into(),
                    TransformationMatrix::unit(),
                    Hsla::default(),
                    cx,
                )
                .unwrap();

            window.invalidator.set_phase(DrawPhase::None);
        })
        .unwrap();
}

#[gpui::test]
fn paint_images_reuses_static_atlas_tile_cache(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });
    let image = Arc::new(
        RenderImage::from_raw_pixels(1, 1, ImagePixelFormat::Rgba8, vec![255, 0, 0, 255]).unwrap(),
    );

    window
        .update(cx, |_, window, _| {
            let first_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(1.0), px(1.0)));
            let second_bounds = Bounds::new(point(px(2.0), px(0.0)), size(px(1.0), px(1.0)));
            window.invalidator.set_phase(DrawPhase::Paint);

            window
                .paint_images([
                    ImagePaintRequest::new(first_bounds, image.as_ref())
                        .with_sampling(ImageSampling::Nearest),
                    ImagePaintRequest::new(second_bounds, image.as_ref()),
                ])
                .unwrap();
            let samples: Vec<_> = window.next_frame.painter.paint_operations.views()
                .filter_map(|operation| match operation {
                    crate::scene::PaintOperationRef::Primitive(crate::scene::PrimitiveRef::PolychromeSprite(sprite)) => Some(sprite.sampling),
                    _ => None,
                }).collect();
            assert_eq!(samples, [1, 0]);
            assert_eq!(window.image_paint_tile_cache.len(), 1);

            window.drop_image(image).unwrap();
            assert_eq!(
                window.image_paint_tile_cache.len(),
                1,
                "scene-live static image residency must survive owner drop until scene replacement"
            );
            window.next_frame.painter.clear();
            window.rendered_frame.clear();
            window.prune_static_image_atlas_residency();
            assert!(window.image_paint_tile_cache.is_empty());
            window.invalidator.set_phase(DrawPhase::None);
        })
        .unwrap();
}

#[gpui::test]
fn paint_images_budgeted_defers_uncached_images_after_the_frame_budget(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });
    let first_image = Arc::new(
        RenderImage::from_raw_pixels(1, 1, ImagePixelFormat::Rgba8, vec![255, 0, 0, 255]).unwrap(),
    );
    let second_image = Arc::new(
        RenderImage::from_raw_pixels(1, 1, ImagePixelFormat::Rgba8, vec![0, 255, 0, 255]).unwrap(),
    );

    window
        .update(cx, |_, window, _| {
            let first_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(1.0), px(1.0)));
            let second_bounds = Bounds::new(point(px(2.0), px(0.0)), size(px(1.0), px(1.0)));
            window.invalidator.set_phase(DrawPhase::Paint);

            let progress = window
                .paint_images_budgeted(
                    [
                        ImagePaintRequest::new(first_bounds, first_image.as_ref()),
                        ImagePaintRequest::new(second_bounds, second_image.as_ref()),
                    ],
                    1,
                )
                .unwrap();

            assert_eq!(progress.painted_requests, 1);
            assert_eq!(progress.deferred_requests, 1);
            assert_eq!(window.image_paint_tile_cache.len(), 1);
            window.invalidator.set_phase(DrawPhase::None);
        })
        .unwrap();
}

#[gpui::test]
fn repeated_refresh_windows_effects_are_coalesced(cx: &mut TestAppContext) {
    let before = snapshot().coalesced_refresh_effect_count;

    cx.update(|cx| {
        cx.refresh_windows();
        cx.refresh_windows();
    });

    assert!(snapshot().coalesced_refresh_effect_count > before);
}

#[gpui::test]
fn windows_are_mapped_before_becoming_visible_in_test_platform(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });

    let is_shown = window
        .update(cx, |_, window, _| {
            assert_eq!(window.visibility, WindowVisibility::Visible);
            window
                .platform_window
                .as_test()
                .expect("test platform window")
                .is_shown()
        })
        .unwrap();

    assert!(is_shown);
}

#[gpui::test]
fn focused_windows_activate_after_map_in_test_platform(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        let mut options = WindowOptions::default();
        options.focus = true;
        options.show = true;
        cx.open_window(options, |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });

    let is_active = window
        .update(cx, |_, window, _| window.platform_window.is_active())
        .unwrap();

    assert!(is_active);
}

#[gpui::test]
fn test_platform_windows_are_mapped_before_becoming_active(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        let mut options = WindowOptions::default();
        options.focus = true;
        options.show = true;
        cx.open_window(options, |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });

    let shown = window
        .update(cx, |_, window, _| {
            window
                .platform_window
                .as_test()
                .expect("test window")
                .is_shown()
        })
        .unwrap();

    assert!(shown);
}

#[gpui::test]
fn inactive_image_animation_deadline_requests_are_coalesced(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });

    window
        .update(cx, |_, window, cx| {
            let entity = cx.entity_id();
            let deadline = Instant::now() + Duration::from_millis(10);
            window.test_schedule_image_frame(entity, deadline, cx);
            window.test_schedule_image_frame(entity, deadline + Duration::from_millis(5), cx);
            assert!(window.test_image_animation_frame_pending());
        })
        .unwrap();
    cx.background_executor.allow_parking();
}

#[gpui::test]
fn active_image_animation_immediate_requests_are_coalesced(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });

    window
        .update(cx, |_, window, cx| {
            window.active.set(true);
            window.last_inactive_animation_frame.set(None);
            let entity = cx.entity_id();
            let test_window = window.platform_window.as_test().unwrap().clone();
            let baseline = test_window.requested_frame_count();
            let deadline = Instant::now();
            window.test_schedule_image_frame(entity, deadline, cx);
            window.test_schedule_image_frame(entity, deadline, cx);

            assert_eq!(test_window.requested_frame_count(), baseline + 1);
        })
        .unwrap();
}

#[gpui::test]
fn active_image_animation_waits_for_media_deadline(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });

    window
        .update(cx, |_, window, cx| {
            window.active.set(true);
            window.last_inactive_animation_frame.set(None);
            let entity = cx.entity_id();
            let test_window = window.platform_window.as_test().unwrap().clone();
            let baseline = test_window.requested_frame_count();

            window.test_schedule_image_frame(
                entity,
                Instant::now() + Duration::from_millis(50),
                cx,
            );

            assert_eq!(
                test_window.requested_frame_count(),
                baseline,
                "a future media frame must not trigger an immediate duplicate redraw"
            );
            assert!(window.test_image_animation_frame_pending());
        })
        .unwrap();
    cx.background_executor.allow_parking();
}

#[gpui::test]
fn minimized_image_animation_does_not_schedule_frames(cx: &mut TestAppContext) {
    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyTestView))
            .unwrap()
    });

    window
        .update(cx, |_, window, cx| {
            let entity = cx.entity_id();
            let test_window = window.platform_window.as_test().unwrap().clone();
            test_window.0.lock().shown = false;
            window.refresh_visibility(cx);
            let baseline = test_window.requested_frame_count();

            window.test_schedule_image_frame(entity, Instant::now(), cx);

            assert_eq!(test_window.requested_frame_count(), baseline);
            assert!(!window.test_image_animation_frame_pending());
        })
        .unwrap();
}

#[gpui::test]
fn drag_mouse_move_keeps_window_dirty(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        window.invalidator.set_dirty(false);
        window.test_set_active_drag(cx, point(px(4.), px(4.)));
        let event = MouseMoveEvent {
            position: point(px(8.), px(8.)),
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        };
        window.dispatch_mouse_event(&event, cx, false);
        assert!(window.invalidator.is_dirty());
    });
}

#[gpui::test]
fn pure_window_move_does_not_dirty_window(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        {
            let test_window = window.platform_window.as_test().unwrap();
            test_window.0.lock().bounds.origin = point(px(64.), px(64.));
        }

        window.invalidator.set_dirty(false);
        window.window_origin_changed(cx);

        assert!(!window.invalidator.is_dirty());
    });
}

#[gpui::test]
fn move_before_resize_reconciles_new_extent_once(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let original = window.viewport_size;
        test_window.0.lock().bounds.size.width += px(17.);
        window.invalidator.set_dirty(false);
        window.window_origin_changed(cx);
        assert_eq!(window.viewport_size.width, original.width + px(17.));
        assert!(window.invalidator.is_dirty());

        window.invalidator.set_dirty(false);
        window.content_bounds_changed(cx);
        assert!(!window.invalidator.is_dirty(), "do not replay the same resize");
    });
}

#[gpui::test]
fn test_window_reports_missing_raw_handles_without_panicking(cx: &mut TestAppContext) {
    use raw_window_handle::HandleError;

    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        assert!(matches!(
            window.platform_window.window_handle(),
            Err(HandleError::NotSupported)
        ));
        assert!(matches!(
            window.platform_window.display_handle(),
            Err(HandleError::NotSupported)
        ));
    });
}

#[gpui::test]
fn set_window_origin_updates_test_window_without_resizing(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let original_size = window.bounds().size;
        let origin = point(px(96.), px(128.));

        assert!(window.set_window_origin(origin));
        assert_eq!(window.bounds().origin, origin);
        assert_eq!(window.bounds().size, original_size);
    });
}

#[gpui::test]
fn scale_factor_change_preserves_logical_bounds_and_viewport(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();

    let (initial_bounds, initial_viewport) = window.update(|window, _cx| {
        assert_eq!(window.scale_factor(), 2.0);
        (window.bounds(), window.viewport_size())
    });
    assert_eq!(initial_bounds.size, initial_viewport);

    for scale_factor in [1.0, 1.25, 2.0] {
        window.simulate_scale_factor_change(scale_factor);
        window.update(|window, _cx| {
            assert_eq!(window.scale_factor(), scale_factor);
            assert_eq!(window.bounds(), initial_bounds);
            assert_eq!(window.viewport_size(), initial_viewport);
        });
    }
}

#[gpui::test]
fn content_bounds_change_still_dirties_window(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        {
            let test_window = window.platform_window.as_test().unwrap();
            test_window.0.lock().bounds.size.width += px(1.);
        }

        window.invalidator.set_dirty(false);
        window.content_bounds_changed(cx);

        assert!(window.invalidator.is_dirty());
    });
}

#[gpui::test]
fn rapid_resize_updates_latest_viewport_without_invalidating_companion_window(
    cx: &mut TestAppContext,
) {
    let mut companion_cx = cx.clone();
    let resized = cx.add_empty_window();
    let companion = companion_cx.add_empty_window();
    let (companion_viewport, companion_frames) = companion.update(|window, _| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        (window.viewport_size(), test_window.requested_frame_count())
    });

    for bounds in [
        size(px(920.0), px(580.0)),
        size(px(1140.0), px(710.0)),
        size(px(1000.0), px(660.0)),
    ] {
        resized.simulate_resize(bounds);
    }
    resized.run_until_parked();

    resized.update(|window, _| {
        assert_eq!(window.viewport_size(), size(px(1000.0), px(660.0)));
        assert_eq!(window.bounds().size, size(px(1000.0), px(660.0)));
    });
    companion.update(|window, _| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        assert_eq!(window.viewport_size(), companion_viewport);
        assert_eq!(test_window.requested_frame_count(), companion_frames);
    });
}

#[gpui::test]
fn reentrant_native_resize_delivers_latest_viewport_after_window_borrow(cx: &mut TestAppContext) {
    let mut visual = cx.add_empty_window();
    let latest = size(px(1216.0), px(752.0));
    visual.update(|window, _| {
        let mut native = window.platform_window.as_test().unwrap().clone();
        // Win32 can send WM_SIZE while the high-level window is still borrowed by
        // a foreground input callback. The geometry event must survive until the
        // callback unwinds instead of being silently discarded.
        native.simulate_resize(size(px(1040.0), px(680.0)));
        native.simulate_resize(latest);
        assert_ne!(window.viewport_size(), latest);
    });
    visual.run_until_parked();
    visual.update(|window, _| {
        assert_eq!(window.viewport_size(), latest);
        assert_eq!(window.bounds().size, latest);
    });
}

#[gpui::test]
fn resize_invalidates_root_layout_boundary_without_forcing_full_refresh(cx: &mut TestAppContext) {
    let (root, window) = cx.add_window_view(|_, _| PaintedTestView);
    let root_id = root.entity_id();
    window.update(|window, cx| {
        assert_eq!(window.root.as_ref().map(AnyView::entity_id), Some(root_id));
        let unrelated_view = EntityId::from(110);
        let dependent_view = EntityId::from(111);
        window
            .viewport_dependent_views
            .borrow_mut()
            .insert(dependent_view);
        window.invalidator.set_dirty(false);
        window.invalidator.take_views();
        window.force_view_cache_refresh = false;

        {
            let native = window.platform_window.as_test().unwrap();
            native.0.lock().bounds.size.width += px(120.);
        }
        window.content_bounds_changed(cx);

        let dirty = window.invalidator.take_views();
        assert!(
            dirty.contains(&root_id),
            "root layout must follow the resized viewport"
        );
        assert!(
            dirty.contains(&dependent_view),
            "explicit viewport dependencies remain dirty"
        );
        assert!(!dirty.contains(&unrelated_view));
        assert!(
            !window.force_view_cache_refresh,
            "geometry invalidation must not force a global retained refresh"
        );
    });
}

#[gpui::test]
fn content_bounds_change_only_invalidates_viewport_dependent_views(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let dependent = EntityId::from(91);
        let independent = EntityId::from(92);
        window
            .viewport_dependent_views
            .borrow_mut()
            .insert(dependent);
        window.invalidator.invalidate_view(independent, cx);
        window.invalidator.take_views();
        window.force_view_cache_refresh = false;

        {
            let test_window = window.platform_window.as_test().unwrap();
            test_window.0.lock().bounds.size.width += px(1.);
        }
        window.content_bounds_changed(cx);

        assert!(!window.force_view_cache_refresh);
        let dirty_views = window.invalidator.take_views();
        assert!(dirty_views.contains(&dependent));
        assert!(!dirty_views.contains(&independent));
    });
}

#[gpui::test]
fn viewport_size_records_the_current_rendered_view(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let view = EntityId::from(93);
        window.with_rendered_view(view, |window| {
            let _ = window.viewport_size();
        });

        assert!(window.viewport_dependent_views.borrow().contains(&view));
    });
}

#[gpui::test]
fn window_geometry_reads_record_viewport_dependencies(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let bounds_view = EntityId::from(94);
        window.with_rendered_view(bounds_view, |window| {
            let _ = window.bounds();
        });

        let window_bounds_view = EntityId::from(95);
        window.with_rendered_view(window_bounds_view, |window| {
            let _ = window.window_bounds();
        });

        let inner_bounds_view = EntityId::from(96);
        window.with_rendered_view(inner_bounds_view, |window| {
            let _ = window.inner_window_bounds();
        });

        let dependent = window.viewport_dependent_views.borrow();
        assert!(dependent.contains(&bounds_view));
        assert!(dependent.contains(&window_bounds_view));
        assert!(dependent.contains(&inner_bounds_view));
    });
}

#[gpui::test]
fn background_pointer_button_does_not_request_frame(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(8.), px(8.)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: point(px(8.), px(8.)),
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );

        assert_eq!(test_window.requested_frame_count(), baseline);
    });
}

#[gpui::test]
fn inert_mouse_click_storm_does_not_invalidate_sibling_window(cx: &mut TestAppContext) {
    let mut sibling_cx = cx.clone();
    let first = cx.add_empty_window();
    let sibling = sibling_cx.add_empty_window();

    sibling.update(|window, _| {
        window.invalidator.set_dirty(false);
        window.force_view_cache_refresh = false;
    });
    let sibling_platform =
        sibling.update(|window, _| window.platform_window.as_test().unwrap().clone());
    let sibling_baseline = sibling_platform.requested_frame_count();

    first.update(|window, cx| {
        window.has_completed_rendered_frame = true;
        window.force_view_cache_refresh = false;
        window.invalidator.set_dirty(false);
        window.refreshing = false;
        window.dirty_frame_scheduled = false;

        // A keyboard-to-pointer switch must not rebuild an entirely inert page.
        window.dispatch_event(
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke::parse("a").unwrap(),
                is_held: false,
            }),
            cx,
        );
        assert!(window.last_input_was_keyboard());
        let platform = window.platform_window.as_test().unwrap().clone();
        let baseline = platform.requested_frame_count();
        for _ in 0..128 {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(px(8.), px(8.)),
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: point(px(8.), px(8.)),
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            );
        }
        assert!(!window.force_view_cache_refresh);
        assert!(!window.invalidator.is_dirty());
        assert_eq!(platform.requested_frame_count(), baseline);
    });

    sibling.update(|window, _| {
        assert!(!window.invalidator.is_dirty());
        assert!(!window.force_view_cache_refresh);
    });
    assert_eq!(sibling_platform.requested_frame_count(), sibling_baseline);
}

#[gpui::test]
fn mouse_down_with_button_listener_refreshes_only_with_hover(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    let dispatched = Rc::new(Cell::new(0_usize));
    window.update(|window, cx| {
        window.has_completed_rendered_frame = true;
        let count = dispatched.clone();
        window
            .rendered_frame
            .mouse_listeners
            .push(MouseListener::new::<MouseDownEvent>(Box::new(
                move |_, _, _, _| {
                    count.set(count.get() + 1);
                },
            )));
        for hover in [false, true] {
            if hover {
                window.rendered_frame.mouse_listeners.push(
                    MouseListener::new_hit_test_transition::<MouseMoveEvent>(Box::new(
                        |_, _, _, _| {},
                    )),
                );
            }
            window.rendered_frame.mouse_listeners.freeze();
            window.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: Keystroke::parse("a").unwrap(),
                    is_held: false,
                }),
                cx,
            );
            window.force_view_cache_refresh = false;
            window.invalidator.set_dirty(false);
            window.refreshing = false;
            window.dirty_frame_scheduled = false;

            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: point(px(8.), px(8.)),
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            assert_eq!(window.force_view_cache_refresh, hover);
            assert_eq!(window.invalidator.is_dirty(), hover);
        }
        assert_eq!(
            dispatched.get(),
            4,
            "capture and bubble listeners must still execute"
        );
    });
}

#[gpui::test]
fn mouse_hit_test_uses_event_position(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();

        {
            let mut lock = test_window.0.lock();
            lock.bounds.size = size(px(120.), px(120.));
        }

        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(12.), px(12.)),
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );

        assert_eq!(window.mouse_hit_test.ids.len(), 0);
    });
}

#[gpui::test]
fn active_drag_mouse_move_replays_overlay_without_full_cache_refresh(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();

    window.update(|window, cx| {
        window.test_set_active_drag(cx, point(px(2.), px(3.)));
        window.force_view_cache_refresh = false;
        window.invalidator.set_dirty(false);
        window.refreshing = false;
        window.dirty_frame_scheduled = false;

        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(20.), px(24.)),
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
            cx,
        );

        assert!(cx.has_active_drag());
        assert!(window.invalidator.is_dirty());
        assert!(
            !window.force_view_cache_refresh,
            "steady-state drag motion should redraw only the overlay and changed drag-over targets"
        );
    });
}

#[gpui::test]
fn steady_drag_does_not_render_a_clean_application_view(cx: &mut TestAppContext) {
    struct Probe(Rc<Cell<usize>>);
    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.0.set(self.0.get() + 1);
            crate::div().size_full().child("inventory")
        }
    }

    let count = Rc::new(Cell::new(0));
    let (root, context) = cx.add_window_view(|_, _| Probe(count.clone()));
    context.update(|window, cx| {
        window.test_set_active_drag(cx, Point::default());
        window.draw(cx).clear();
        let before = count.get();
        for x in 0..12 {
            window.mouse_position = point(px(x as f32), px(4.));
            window.redraw_without_view_cache_refresh();
            window.draw(cx).clear();
        }
        assert_eq!(count.get(), before, "moving the ghost must not rebuild the root");

        // A replacement payload of the same type must invalidate can-drop predicates.
        cx.active_drag.as_mut().unwrap().value = Arc::new(());
        window.draw(cx).clear();
        assert!(count.get() > before);
        let replaced = count.get();
        // Same payload, changed application data: retention must still honor model writes.
        root.update(cx, |_, cx| cx.notify());
        window.draw(cx).clear();
        assert!(count.get() > replaced);
        let dropping = count.get();
        cx.active_drag.take();
        window.draw(cx).clear();
        assert!(count.get() > dropping, "normal hover must return on drop");
    });
}

#[gpui::test]
fn input_modality_change_reconciles_framework_hover_without_full_cache_refresh(
    cx: &mut TestAppContext,
) {
    let window = cx.add_empty_window();
    let transition_calls = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let application_mouse_moves = std::rc::Rc::new(std::cell::Cell::new(0usize));

    window.update(|window, cx| {
        window.has_completed_rendered_frame = true;
        window.force_view_cache_refresh = false;
        window.invalidator.set_dirty(false);
        window.refreshing = false;
        window.dirty_frame_scheduled = false;

        window.mouse_position = point(px(0.), px(0.));
        window.mouse_hit_test = HitTest::default();
        let hitbox = Hitbox {
            id: window.next_hitbox_id,
            bounds: Bounds::new(point(px(60.), px(0.)), size(px(40.), px(40.))),
            content_mask: ContentMask::new(Bounds::new(Point::default(), window.viewport_size)),
            behavior: HitboxBehavior::Normal,
        };
        window.next_hitbox_id = window.next_hitbox_id.next();
        window.rendered_frame.hitboxes.push(hitbox);

        let transition_calls_for_listener = transition_calls.clone();
        window
            .rendered_frame
            .mouse_listeners
            .push(MouseListener::new_hit_test_transition::<MouseMoveEvent>(
                Box::new(move |_, _, _, _| {
                    transition_calls_for_listener
                        .set(transition_calls_for_listener.get().saturating_add(1));
                }),
            ));

        let application_mouse_moves_for_listener = application_mouse_moves.clone();
        window
            .rendered_frame
            .mouse_listeners
            .push(MouseListener::new::<MouseMoveEvent>(Box::new(
                move |_, _, _, _| {
                    application_mouse_moves_for_listener
                        .set(application_mouse_moves_for_listener.get().saturating_add(1));
                },
            )));

        window.dispatch_event(
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke::parse("a").unwrap(),
                is_held: false,
            }),
            cx,
        );

        assert!(window.last_input_was_keyboard());
        assert_eq!(
            transition_calls.get(),
            2,
            "framework transition listener should run once in capture and once in bubble"
        );
        assert_eq!(
            application_mouse_moves.get(),
            0,
            "keyboard modality reconciliation must not synthesize application MouseMove events"
        );
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(80.), px(20.)),
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );
        assert_eq!(transition_calls.get(), 4,
            "one real move reconciles geometry and modality in the same two phases");
        assert_eq!(application_mouse_moves.get(), 2);
        window.dispatch_event(PlatformInput::TextPreedit("拼".into()), cx);
        assert!(window.last_input_was_keyboard());
        assert_eq!(transition_calls.get(), 6);
        assert_eq!(application_mouse_moves.get(), 2);
        assert!(
            !window.force_view_cache_refresh,
            "input modality changes must not invalidate every cached view"
        );
    });
}

#[gpui::test]
fn dirty_window_key_event_requests_frame_without_synchronous_draw(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        window.set_frame_clock(FrameClock::System);
        window.run_platform_frame(PlatformFrameRequest::ui_commit(), cx);
        assert!(window.has_completed_rendered_frame);
        let baseline = test_window.requested_frame_count();
        window.invalidator.set_dirty(true);

        for input in [
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke::parse("a").unwrap(),
                is_held: false,
            }),
            PlatformInput::TextPreedit("拼".into()),
            PlatformInput::TextInput("拼".into()),
        ] {
            window.dispatch_event(input, cx);
        }

        assert!(
            window.invalidator.is_dirty(),
            "key input should not synchronously redraw a dirty window"
        );
        assert_eq!(test_window.requested_frame_count(), baseline + 1);
        assert_eq!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::ui_commit())
        );
    });
}

#[gpui::test]
fn input_before_first_frame_requests_initial_frame_without_dispatch(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        window.test_reset_before_first_frame();
        let baseline = test_window.requested_frame_count();

        let result = window.dispatch_event(
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke::parse("a").unwrap(),
                is_held: false,
            }),
            cx,
        );

        assert!(result.propagate);
        assert!(!result.default_prevented);
        assert!(window.invalidator.is_dirty());
        assert!(!window.test_has_completed_rendered_frame());
        assert_eq!(test_window.requested_frame_count(), baseline + 1);
        assert_eq!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::ui_commit())
        );
    });
}

#[gpui::test]
fn minimized_initial_frame_is_deferred(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        window.test_reset_before_first_frame();
        window.active.set(false);
        test_window.0.lock().shown = false;
        window.invalidator.set_dirty(true);
        window.refreshing = true;
        window.dirty_frame_scheduled = true;

        window.run_platform_frame(PlatformFrameRequest::ui_commit(), cx);
        assert!(window.invalidator.is_dirty());
        assert!(!window.refreshing);
        assert!(!window.test_has_completed_rendered_frame());
        assert_eq!(window.rendered_frame.scene().len(), 0);
    });
}

#[gpui::test]
fn window_control_drag_waits_for_drag_threshold(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let hitbox = Hitbox {
            id: window.next_hitbox_id,
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(120.), px(32.))),
            content_mask: ContentMask {
                bounds: Bounds::new(Point::default(), window.viewport_size),
                ..Default::default()
            },
            behavior: HitboxBehavior::Normal,
        };
        window.next_hitbox_id = window.next_hitbox_id.next();
        window.rendered_frame.hitboxes.push(hitbox.clone());
        window
            .rendered_frame
            .window_control_hitboxes
            .push((WindowControlArea::Drag, hitbox));

        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(10.), px(10.)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        assert_eq!(test_window.start_window_move_count(), 0);

        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(13.), px(10.)),
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
            cx,
        );
        assert_eq!(test_window.start_window_move_count(), 1);
    });
}

#[gpui::test]
fn covered_window_control_drag_does_not_steal_mouse_down(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let drag_hitbox = Hitbox {
            id: window.next_hitbox_id,
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(120.), px(32.))),
            content_mask: ContentMask {
                bounds: Bounds::new(Point::default(), window.viewport_size),
                ..Default::default()
            },
            behavior: HitboxBehavior::Normal,
        };
        window.next_hitbox_id = window.next_hitbox_id.next();
        let foreground_hitbox = Hitbox {
            id: window.next_hitbox_id,
            bounds: Bounds::new(point(px(8.), px(4.)), size(px(48.), px(24.))),
            content_mask: ContentMask {
                bounds: Bounds::new(Point::default(), window.viewport_size),
                ..Default::default()
            },
            behavior: HitboxBehavior::BlockMouse,
        };
        window.next_hitbox_id = window.next_hitbox_id.next();
        window.rendered_frame.hitboxes.push(drag_hitbox.clone());
        window.rendered_frame.hitboxes.push(foreground_hitbox);
        window
            .rendered_frame
            .window_control_hitboxes
            .push((WindowControlArea::Drag, drag_hitbox));

        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(10.), px(10.)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );

        assert_eq!(test_window.start_window_move_count(), 0);
        assert!(
            cx.propagate_event,
            "foreground controls should receive mouse down instead of the drag area"
        );
    });
}

#[gpui::test]
fn client_window_control_area_overrides_parent_drag_area(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let drag_hitbox = Hitbox {
            id: window.next_hitbox_id,
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(120.), px(32.))),
            content_mask: ContentMask {
                bounds: Bounds::new(Point::default(), window.viewport_size),
                ..Default::default()
            },
            behavior: HitboxBehavior::Normal,
        };
        window.next_hitbox_id = window.next_hitbox_id.next();
        let client_hitbox = Hitbox {
            id: window.next_hitbox_id,
            bounds: Bounds::new(point(px(8.), px(4.)), size(px(48.), px(24.))),
            content_mask: ContentMask {
                bounds: Bounds::new(Point::default(), window.viewport_size),
                ..Default::default()
            },
            behavior: HitboxBehavior::Normal,
        };
        window.next_hitbox_id = window.next_hitbox_id.next();
        window.rendered_frame.hitboxes.push(drag_hitbox.clone());
        window.rendered_frame.hitboxes.push(client_hitbox.clone());
        window
            .rendered_frame
            .window_control_hitboxes
            .push((WindowControlArea::Drag, drag_hitbox));
        window
            .rendered_frame
            .window_control_hitboxes
            .push((WindowControlArea::Client, client_hitbox));

        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(10.), px(10.)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        assert!(cx.propagate_event);

        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(16.), px(10.)),
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
            cx,
        );
        assert_eq!(test_window.start_window_move_count(), 0);
    });
}

#[gpui::test]
fn transparent_caption_drag_uses_configured_height_without_hitbox(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        window.transparent_caption_height = Some(px(66.));

        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(300.), px(12.)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        assert_eq!(test_window.start_window_move_count(), 0);

        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(304.), px(12.)),
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
            cx,
        );

        assert_eq!(test_window.start_window_move_count(), 1);
    });
}

#[gpui::test]
fn transparent_caption_double_click_toggles_maximize_without_hitbox(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        window.transparent_caption_height = Some(px(66.));
        assert!(!window.is_maximized());

        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(300.), px(12.)),
                modifiers: Modifiers::default(),
                click_count: 2,
                first_mouse: false,
            }),
            cx,
        );

        assert!(window.is_maximized());
    });
}

#[gpui::test]
fn transparent_caption_double_click_restores_after_maximize_without_hitbox(
    cx: &mut TestAppContext,
) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        window.transparent_caption_height = Some(px(66.));
        assert!(!window.is_maximized());

        let double_click = || {
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(300.), px(12.)),
                modifiers: Modifiers::default(),
                click_count: 2,
                first_mouse: false,
            })
        };

        window.dispatch_event(double_click(), cx);
        assert!(window.is_maximized());

        window.dispatch_event(double_click(), cx);
        assert!(!window.is_maximized());
    });
}

#[gpui::test]
fn transparent_caption_uses_observed_height_without_hitbox(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        window.transparent_caption_enabled = true;
        let hitbox = Hitbox {
            id: window.next_hitbox_id,
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(360.), px(60.))),
            content_mask: ContentMask {
                bounds: Bounds::new(Point::default(), window.viewport_size),
                ..Default::default()
            },
            behavior: HitboxBehavior::Normal,
        };
        window.next_hitbox_id = window.next_hitbox_id.next();
        window
            .rendered_frame
            .window_control_hitboxes
            .push((WindowControlArea::Drag, hitbox));
        window.observe_caption_height();
        window.rendered_frame.window_control_hitboxes.clear();

        assert!(!window.is_maximized());
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(300.), px(12.)),
                modifiers: Modifiers::default(),
                click_count: 2,
                first_mouse: false,
            }),
            cx,
        );

        assert!(window.is_maximized());
    });
}

#[gpui::test]
fn transparent_caption_drag_ignores_positions_below_configured_height(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        window.transparent_caption_height = Some(px(66.));

        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(300.), px(80.)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(304.), px(80.)),
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
            cx,
        );

        assert_eq!(test_window.start_window_move_count(), 0);
        assert!(
            cx.propagate_event,
            "content below the transparent caption should receive mouse events"
        );
    });
}

#[gpui::test]
fn refresh_requests_dirty_frame(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        window.refreshing = false;
        window.invalidator.set_phase(DrawPhase::None);
        window.refresh();

        assert_eq!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::ui_commit())
        );
    });
}

#[gpui::test]
fn inactive_visible_dirty_frames_refresh_after_background_delay(cx: &mut TestAppContext) {
    let (_view, cx) = cx.add_window_view(|_, _| PaintedTestView);
    let (test_window, baseline) = cx.update(|window, _| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        window.active.set(false);
        window.needs_present.set(false);
        let last_input = Instant::now() - Duration::from_millis(100);
        window.last_input_timestamp.set(last_input);
        window
            .animation_time
            .set(last_input + Duration::from_millis(50));
        window.invalidator.set_dirty(false);
        (test_window, baseline)
    });

    cx.update(|window, _| {
        window.refresh();
        window.refresh();

        assert!(window.test_dirty_frame_deferred_pending());
        assert_eq!(test_window.requested_frame_count(), baseline);
        let retry_generation = window.frame_watchdog.get().generation;
        window.retry_deferred_dirty_frame(retry_generation);

        assert!(!window.test_dirty_frame_deferred_pending());
    });

    assert_eq!(test_window.requested_frame_count(), baseline + 1);
    assert_eq!(
        test_window.last_requested_frame(),
        Some(PlatformFrameRequest::ui_commit_and_presentation())
    );
}

#[gpui::test]
fn active_status_callback_defers_window_update_until_app_borrow_released(cx: &mut TestAppContext) {
    let mut cx = cx.add_empty_window();
    let test_window = cx.update(|window, _| window.platform_window.as_test().unwrap().clone());

    cx.update(|window, _| {
        window.active.set(false);
        test_window.simulate_active_status_change(true);
        assert!(!window.active.get());
    });

    cx.run_until_parked();
    cx.update(|window, _| assert!(window.active.get()));
}

#[gpui::test]
fn inactive_dirty_redraw_opt_in_bypasses_background_defer(cx: &mut TestAppContext) {
    let (_view, cx) = cx.add_window_view(|_, _| PaintedTestView);
    cx.update(|window, _| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();

        window.active.set(false);
        window.needs_present.set(false);
        window
            .last_input_timestamp
            .set(Instant::now() - Duration::from_secs(2));
        window.invalidator.set_dirty(false);
        window.set_inactive_dirty_redraw_enabled(true);
        window.refresh();

        assert!(
            !window.test_dirty_frame_deferred_pending(),
            "opted-in visible inactive window should not enter the defer/retry path"
        );
        assert_eq!(test_window.requested_frame_count(), baseline + 1);
        assert_eq!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::ui_commit())
        );
    });
}

#[gpui::test]
fn notify_on_rendered_view_requests_dirty_frame(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, _| EmptyTestView);
    let (test_window, baseline) = cx.update(|window, _| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        (test_window, baseline)
    });

    view.update(cx, |_, cx| cx.notify());

    assert!(test_window.requested_frame_count() > baseline);
    assert_eq!(
        test_window.last_requested_frame(),
        Some(PlatformFrameRequest::ui_commit())
    );
}

#[gpui::test]
fn dirty_frame_diagnostics_record_notify_and_reset_on_complete(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, _| EmptyTestView);
    let entity_id = view.entity_id();

    view.update(cx, |_, cx| cx.notify());

    cx.update(|window, cx| {
        assert_eq!(window.test_dirty_frame_notify_invalidations(), 1);
        assert_eq!(
            window.test_dirty_frame_first_notify_entity(),
            Some(entity_id)
        );

        window.test_complete_frame(None, cx);

        assert_eq!(window.test_dirty_frame_notify_invalidations(), 0);
        assert_eq!(window.test_dirty_frame_first_notify_entity(), None);
    });
}

#[derive(Clone)]
struct TestUseAssetLoader;

impl Asset for TestUseAssetLoader {
    type Source = u64;
    type Output = u64;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let executor = cx.background_executor().clone();
        async move {
            executor.timer(Duration::from_millis(1)).await;
            source
        }
    }
}

struct UseAssetView {
    source: u64,
    load_asset: bool,
    asset_ready: Rc<Cell<bool>>,
    retained_target: Rc<RefCell<Option<u64>>>,
}

impl Render for UseAssetView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        crate::div()
            .id("root")
            .child(AssetUseElement {
                source: self.source,
                load_asset: self.load_asset,
                asset_ready: self.asset_ready.clone(),
                retained_target: self.retained_target.clone(),
            })
            .child(crate::div().id("asset-sibling").child("sibling"))
    }
}

struct AssetUseElement {
    source: u64,
    load_asset: bool,
    asset_ready: Rc<Cell<bool>>,
    retained_target: Rc<RefCell<Option<u64>>>,
}

impl IntoElement for AssetUseElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for AssetUseElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some("asset-target".into())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        *self.retained_target.borrow_mut() = crate::fast::layout_key::current_layout_key(window);
        if self.load_asset {
            self.asset_ready.set(
                window
                    .use_asset::<TestUseAssetLoader>(&self.source, cx)
                    .is_some(),
            );
        }
        (window.request_layout(Style::default(), [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

#[gpui::test]
fn completed_asset_load_requests_dirty_frame(cx: &mut TestAppContext) {
    let (_view, cx) = cx.add_window_view(|_, _| UseAssetView {
        source: 1,
        load_asset: true,
        asset_ready: Rc::default(),
        retained_target: Rc::default(),
    });
    let (test_window, baseline) = cx.update(|window, _| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        (test_window, baseline)
    });

    cx.background_executor
        .advance_clock(Duration::from_millis(1));
    cx.run_until_parked();

    assert!(test_window.requested_frame_count() > baseline);
}

#[gpui::test]
fn completed_preloaded_asset_load_requests_dirty_frame(cx: &mut TestAppContext) {
    let mut preload = None;
    cx.update(|cx| {
        preload = Some(cx.fetch_asset::<TestUseAssetLoader>(&2));
    });
    let (_view, cx) = cx.add_window_view(|_, _| UseAssetView {
        source: 2,
        load_asset: true,
        asset_ready: Rc::default(),
        retained_target: Rc::default(),
    });
    let (test_window, baseline) = cx.update(|window, _| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        (test_window, baseline)
    });

    cx.background_executor
        .advance_clock(Duration::from_millis(1));
    cx.run_until_parked();

    drop(preload);
    assert!(test_window.requested_frame_count() > baseline);
}

#[gpui::test]
fn completed_asset_load_invalidates_its_retained_subtree(cx: &mut TestAppContext) {
    let retained_target = Rc::new(RefCell::new(None));
    let asset_ready = Rc::new(Cell::new(false));
    let test_asset_ready = asset_ready.clone();
    let (view, cx) = cx.add_window_view({
        let retained_target = retained_target.clone();
        move |_, _| UseAssetView {
            source: 42,
            load_asset: false,
            asset_ready: test_asset_ready,
            retained_target,
        }
    });
    cx.update(|window, _| window.invalidator.set_dirty(false));
    view.update(cx, |view, cx| {
        view.load_asset = true;
        cx.notify();
    });
    cx.update(|window, app| {
        window.draw(app).clear();
    });
    cx.update(|window, _| window.invalidator.set_dirty(false));
    assert!(retained_target.borrow().is_some());
    cx.background_executor
        .advance_clock(Duration::from_millis(1));
    cx.run_until_parked();

    if !asset_ready.get() {
        cx.update(|window, app| {
            window.draw(app).clear();
        });
    }
    assert!(asset_ready.get());
}

#[gpui::test]
fn click_notify_requests_dirty_frame_without_animation(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, _| ClickNotifyTestView::default());
    let bounds = cx
        .debug_bounds("click-notify-target")
        .expect("click target should render");
    let (test_window, baseline) = cx.update(|window, _| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        (test_window, baseline)
    });

    cx.simulate_click(bounds.center(), Modifiers::default());

    view.read_with(cx, |view, _| assert_eq!(view.clicks, 1));
    assert!(test_window.requested_frame_count() > baseline);
    assert_eq!(
        test_window.last_requested_frame(),
        Some(PlatformFrameRequest::ui_commit())
    );
}

#[gpui::test]
fn click_is_cancelled_when_pointer_is_released_outside(cx: &mut TestAppContext) {
    let (view, mut cx) = cx.add_window_view(|_, _| ClickNotifyTestView::default());
    let bounds = cx
        .debug_bounds("click-notify-target")
        .expect("click target should render");
    let outside = point(bounds.right() + px(20.0), bounds.bottom() + px(20.0));

    cx.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(outside, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::default());

    view.read_with(cx, |view, _| assert_eq!(view.clicks, 0));
}

#[gpui::test]
fn on_next_frame_requests_animation_frame(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        window.on_next_frame(|_, _| {});

        assert_eq!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::animation_tick())
        );
    });
}

#[gpui::test]
fn scene_animation_metadata_changes_require_commit(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _| {
        let element_id = test_global_element_id("scene-metadata-commit");
        let property = TransitionProperty::Opacity;
        let animation_id = window.start_scene_animation(
            &element_id,
            property,
            AnimationSpec::new(Duration::from_secs(1)),
            Bounds::default(),
            [0.0; 4],
            [1.0; 4],
        );
        assert!(window.scene_animation_needs_commit.replace(false));

        window.set_grouped_visual_scene_animation(&element_id, property, animation_id, false);
        assert!(!window.scene_animation_needs_commit.get());
        window.set_grouped_visual_scene_animation(&element_id, property, animation_id, true);
        assert!(window.scene_animation_needs_commit.replace(false));
        window.set_grouped_visual_scene_animation(&element_id, property, animation_id, true);
        assert!(!window.scene_animation_needs_commit.get());

        window.cancel_scene_animation_track(&element_id, property, animation_id);
        assert!(window.scene_animation_needs_commit.replace(false));
        window.cancel_scene_animation_track(&element_id, property, animation_id);
        assert!(!window.scene_animation_needs_commit.get());

        window.start_scene_animation(
            &element_id,
            property,
            AnimationSpec::new(Duration::from_secs(1)),
            Bounds::default(),
            [0.0; 4],
            [1.0; 4],
        );
        let mut engine = window.animation_engine.borrow_mut();
        assert!(engine.retain_scene_animation_cache(&crate::scene::Painter::default()));
        assert!(!engine.retain_scene_animation_cache(&crate::scene::Painter::default()));
    });
}

#[gpui::test]
fn animation_engine_frame_requests_are_coalesced_and_merge_drivers(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        let element_id = test_global_element_id("animation-engine-coalesced");

        window.animation_engine.borrow_mut().start_transition(
            &element_id,
            TransitionProperty::Opacity,
            AnimationSpec::new(Duration::from_millis(100))
                .repeat(RepeatMode::Forever)
                .driver(AnimationDriver::Paint),
            window.animation_time(),
        );
        window.request_animation_engine_frame(AnimationDriver::Gpu);
        window.request_animation_engine_frame(AnimationDriver::Paint);

        assert_eq!(test_window.requested_frame_count(), baseline + 1);
        assert_eq!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::animation_tick())
        );
        assert_eq!(
            window.animation_engine_frame_driver.get(),
            Some(AnimationDriver::Paint)
        );
    });
}

#[gpui::test]
fn scene_animation_spec_retarget_preserves_the_presented_value(cx: &mut TestAppContext) {
    let (view, visual) = cx.add_window_view(|_, _| SceneAnimationSpecRetargetView {
        easing: Easing::Linear,
    });
    let start = visual.update(|window, _| window.animation_time());
    let retarget_at = start + Duration::from_millis(40);

    let before = visual.update(|window, _| {
        window.animation_time.set(retarget_at);
        window.scene_animation_needs_commit.set(false);
        window
            .animation_engine
            .borrow()
            .scene_values(retarget_at)
            .into_iter()
            .next()
            .expect("the first scene animation remains active before retarget")
    });
    let presented_before = before.from[0] + (before.to[0] - before.from[0]) * before.progress;

    view.update(visual, |view, cx| {
        view.easing = Easing::InCubic;
        cx.notify();
    });
    visual.update(|window, cx| {
        window.animation_time.set(retarget_at);
        window.draw(cx).clear();
        assert!(window.scene_animation_needs_commit.get());
        assert!(window.needs_present.get());
    });

    let (after, progressed) = visual.update(|window, _| {
        let after = window
            .animation_engine
            .borrow()
            .scene_values(retarget_at)
            .into_iter()
            .next()
            .expect("the retargeted scene animation remains active");
        let progressed_at = retarget_at + Duration::from_millis(20);
        window.animation_time.set(progressed_at);
        let progressed = window
            .animation_engine
            .borrow()
            .scene_values(progressed_at)
            .into_iter()
            .next()
            .expect("the retargeted scene animation continues");
        (after, progressed)
    });
    let presented_after = after.from[0] + (after.to[0] - after.from[0]) * after.progress;
    let presented_progressed =
        progressed.from[0] + (progressed.to[0] - progressed.from[0]) * progressed.progress;

    assert_eq!(after.animation_id, before.animation_id);
    assert!((presented_after - presented_before).abs() < 0.001);
    assert!(presented_progressed > presented_after);

    drop(view);
    visual.update(|window, _| window.remove_window());
}

#[gpui::test]
fn window_animation_group_api_starts_samples_and_cancels(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        window.visibility = WindowVisibility::Visible;
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();

        let group_id = window.start_animation_sequence(AnimationSequence::new(vec![
            AnimationSpec::new(Duration::from_millis(100)).driver(AnimationDriver::Paint),
        ]));

        assert!(window.sample_animation_group(group_id).is_some());
        assert_eq!(test_window.requested_frame_count(), baseline + 1);
        assert_eq!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::animation_tick())
        );
        assert!(window.cancel_animation_group(group_id));
        assert!(window.sample_animation_group(group_id).is_none());
    });
    window.update(|window, _cx| window.remove_window());
}

#[gpui::test]
fn paint_animation_engine_frame_does_not_notify_view(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    let (test_window, baseline_requests, baseline_notify_invalidations) =
        window.update(|window, _cx| {
            let test_window = window.platform_window.as_test().unwrap().clone();
            let baseline_requests = test_window.requested_frame_count();
            let baseline_notify_invalidations = window.test_dirty_frame_notify_invalidations();
            let element_id = test_global_element_id("animation-engine-paint");

            window.animation_engine.borrow_mut().start_transition(
                &element_id,
                TransitionProperty::Opacity,
                AnimationSpec::new(Duration::ZERO).driver(AnimationDriver::Paint),
                window.animation_time(),
            );
            window.request_animation_engine_frame(AnimationDriver::Paint);

            (
                test_window,
                baseline_requests,
                baseline_notify_invalidations,
            )
        });

    assert_eq!(test_window.requested_frame_count(), baseline_requests + 1);
    test_window.simulate_request_frame(PlatformFrameRequest::animation_tick());
    window.run_until_parked();

    window.update(|window, _cx| {
        assert_eq!(
            window.test_dirty_frame_notify_invalidations(),
            baseline_notify_invalidations
        );
        assert_eq!(window.animation_engine.borrow().active_count(), 0);
        assert_eq!(test_window.requested_frame_count(), baseline_requests + 1);
    });
}

#[gpui::test]
fn paint_animation_engine_frame_marks_precise_dirty_region(cx: &mut TestAppContext) {
    let (_view, window) = cx.add_window_view(|_, _| PaintedTestView);
    let startup_window =
        window.update(|window, _cx| window.platform_window.as_test().unwrap().clone());
    startup_window.simulate_request_frame(PlatformFrameRequest::presentation());
    window.run_until_parked();
    window.update(|window, _cx| assert!(!window.needs_present.get()));

    let dirty_bounds = Bounds::new(point(px(4.0), px(5.0)), size(px(10.0), px(12.0)));
    let (test_window, baseline_requests, baseline_notify_invalidations) =
        window.update(|window, _cx| {
            let test_window = window.platform_window.as_test().unwrap().clone();
            let baseline_requests = test_window.requested_frame_count();
            let baseline_notify_invalidations = window.test_dirty_frame_notify_invalidations();
            let element_id = test_global_element_id("animation-engine-dirty-region");

            window.animation_engine.borrow_mut().start_transition(
                &element_id,
                TransitionProperty::Opacity,
                AnimationSpec::new(Duration::from_millis(100))
                    .repeat(RepeatMode::Forever)
                    .driver(AnimationDriver::Paint),
                window.animation_time(),
            );
            assert!(window.animation_engine.borrow_mut().set_transition_bounds(
                &element_id,
                TransitionProperty::Opacity,
                dirty_bounds
            ));
            window.request_animation_engine_frame(AnimationDriver::Paint);

            (
                test_window,
                baseline_requests,
                baseline_notify_invalidations,
            )
        });

    test_window.simulate_request_frame(PlatformFrameRequest::animation_tick());
    window.run_until_parked();

    window.update(|window, _cx| {
        assert_eq!(
            window.test_dirty_frame_notify_invalidations(),
            baseline_notify_invalidations
        );
        assert_eq!(window.render_present_mode, PartialPresentMode::Partial);
        assert_eq!(window.render_dirty_region.rect_count(), 1);
        assert_eq!(
            window.render_dirty_region.union_bounds(),
            Some(dirty_bounds.scale(window.scale_factor))
        );
        assert_eq!(test_window.requested_frame_count(), baseline_requests + 2);
    });
}

#[gpui::test]
fn gpu_scene_animation_updates_values_without_notifying_view(cx: &mut TestAppContext) {
    let (_view, window) = cx.add_window_view(|_, _| PaintedTestView);
    let startup_window =
        window.update(|window, _cx| window.platform_window.as_test().unwrap().clone());
    startup_window.simulate_request_frame(PlatformFrameRequest::presentation());
    window.run_until_parked();
    window.update(|window, _cx| assert!(!window.needs_present.get()));

    let dirty_bounds = Bounds::new(point(px(7.0), px(9.0)), size(px(16.0), px(18.0)));
    let (test_window, animation_id, baseline_notify_invalidations) =
        window.update(|window, _cx| {
            let test_window = window.platform_window.as_test().unwrap().clone();
            let baseline_notify_invalidations = window.test_dirty_frame_notify_invalidations();
            let element_id = test_global_element_id("scene-animation-rotation");
            let animation_id = window.start_scene_animation(
                &element_id,
                TransitionProperty::Rotation,
                AnimationSpec::new(Duration::from_millis(100))
                    .repeat(RepeatMode::Forever)
                    .driver(AnimationDriver::Gpu),
                dirty_bounds,
                [0.0; 4],
                [std::f32::consts::TAU, 0.0, 0.0, 0.0],
            );
            (test_window, animation_id, baseline_notify_invalidations)
        });

    test_window.simulate_request_frame(PlatformFrameRequest::animation_tick());
    window.run_until_parked();

    window.update(|window, _cx| {
        assert_eq!(
            window.test_dirty_frame_notify_invalidations(),
            baseline_notify_invalidations
        );
        assert_eq!(window.render_present_mode, PartialPresentMode::Partial);
        assert_eq!(window.render_dirty_region.rect_count(), 1);
        assert_eq!(
            window
                .presentation_state
                .active_engine_animation_values()
                .len(),
            1
        );
        assert!(
            std::ptr::eq(
                window
                    .presentation_state
                    .active_scene()
                    .expect("completed window frame must publish an active presentation scene"),
                &*window.rendered_frame.scene(),
            ),
            "presentation must sample the exact immutable scene commit exposed by the UI frame"
        );
        assert!(
            !window.presentation_state.has_pending_scene(),
            "synchronous presentation currently activates the latest pending commit before reuse"
        );
        assert!(
            window.rendered_frame.scene().animation_values.is_empty(),
            "engine presentation ticks must not mutate the committed Scene"
        );
        assert_eq!(
            window.presentation_state.active_engine_animation_values()[0].animation_id,
            animation_id
        );
        assert_eq!(
            window.presentation_state.active_engine_animation_values()[0].property,
            TransitionProperty::Rotation
        );
    });
}

#[gpui::test]
fn blur_auto_driver_advances_scene_values_without_notifying_view(cx: &mut TestAppContext) {
    let (_view, window) = cx.add_window_view(|_, _| PaintedTestView);
    // A newly committed scene still owes its first full presentation. A partial animation tick
    // can only be asserted after that startup damage has actually been acknowledged.
    let startup_window =
        window.update(|window, _cx| window.platform_window.as_test().unwrap().clone());
    startup_window.simulate_request_frame(PlatformFrameRequest::presentation());
    window.run_until_parked();
    window.update(|window, _cx| assert!(!window.needs_present.get()));
    let dirty_bounds = Bounds::new(point(px(7.0), px(9.0)), size(px(160.0), px(120.0)));
    let (test_window, animation_id, baseline_notify_invalidations) =
        window.update(|window, _cx| {
            let test_window = window.platform_window.as_test().unwrap().clone();
            let baseline_notify_invalidations = window.test_dirty_frame_notify_invalidations();
            let element_id = test_global_element_id("scene-animation-blur-auto");
            let animation_id = window.start_scene_animation(
                &element_id,
                TransitionProperty::FilterBlur,
                AnimationSpec::new(Duration::from_millis(100)).repeat(RepeatMode::Forever),
                dirty_bounds,
                [4.0, 0.0, 0.0, 0.0],
                [20.0, 0.0, 0.0, 0.0],
            );
            assert_eq!(
                window
                    .animation_engine
                    .borrow()
                    .transition_driver(&element_id, TransitionProperty::FilterBlur),
                Some(AnimationDriver::Gpu)
            );
            assert_eq!(
                window.animation_engine_frame_driver.get(),
                Some(AnimationDriver::Gpu)
            );
            (test_window, animation_id, baseline_notify_invalidations)
        });

    test_window.simulate_request_frame(PlatformFrameRequest::animation_tick());
    window.run_until_parked();

    window.update(|window, _cx| {
        assert_eq!(
            window.test_dirty_frame_notify_invalidations(),
            baseline_notify_invalidations,
            "GPU Blur animation must not notify or rebuild the owning view"
        );
        assert_eq!(window.render_present_mode, PartialPresentMode::Partial);
        assert_eq!(
            window
                .presentation_state
                .active_engine_animation_values()
                .len(),
            1
        );
        assert!(
            std::ptr::eq(
                window
                    .presentation_state
                    .active_scene()
                    .expect("completed window frame must publish an active presentation scene"),
                &*window.rendered_frame.scene(),
            ),
            "presentation must sample the exact immutable scene commit exposed by the UI frame"
        );
        assert!(
            !window.presentation_state.has_pending_scene(),
            "synchronous presentation currently activates the latest pending commit before reuse"
        );
        assert!(
            window.rendered_frame.scene().animation_values.is_empty(),
            "engine presentation ticks must not mutate the committed Scene"
        );
        assert_eq!(
            window.presentation_state.active_engine_animation_values()[0].animation_id,
            animation_id
        );
        assert_eq!(
            window.presentation_state.active_engine_animation_values()[0].property,
            TransitionProperty::FilterBlur
        );
    });
}

#[gpui::test]
fn background_blur_material_queries_preserve_requests_after_fallback(cx: &mut TestAppContext) {
    let (_view, window) = cx.add_window_view(|_, _| PaintedTestView);
    window.update(|window, _cx| {
        assert_eq!(
            window.background_appearance(),
            WindowBackgroundAppearance::Opaque
        );
        for requested in [
            WindowBackgroundAppearance::Blurred,
            WindowBackgroundAppearance::Mica,
            WindowBackgroundAppearance::MicaAlt,
            WindowBackgroundAppearance::Transparent,
        ] {
            window.set_background_appearance(requested);
            assert_eq!(window.background_appearance(), requested);
            assert_eq!(
                window.effective_background_appearance(),
                WindowBackgroundAppearance::Transparent
            );
            assert!(!window.background_capabilities().blurred);
        }
        window.set_background_appearance(WindowBackgroundAppearance::Opaque);
        assert_eq!(
            window.effective_background_appearance(),
            WindowBackgroundAppearance::Opaque
        );
    });
}

#[gpui::test]
fn inactive_gpu_animation_does_not_request_platform_frames(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        window.active.set(false);
        window.request_animation_engine_frame(AnimationDriver::Gpu);

        assert_eq!(test_window.requested_frame_count(), baseline);
        assert_eq!(
            window.animation_engine_frame_driver.get(),
            Some(AnimationDriver::Gpu)
        );
    });
}

#[gpui::test]
fn opted_in_inactive_gpu_animation_requests_presentation_frame(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        window.active.set(false);
        window.set_inactive_animation_engine_enabled(true);
        window.request_animation_engine_frame(AnimationDriver::Gpu);

        assert_eq!(test_window.requested_frame_count(), baseline + 1);
        assert_eq!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::animation_tick())
        );
        assert_eq!(
            window.animation_engine_frame_driver.get(),
            Some(AnimationDriver::Gpu)
        );
    });
}

#[gpui::test]
fn enabling_inactive_animation_resumes_pending_engine_frame(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        window.active.set(false);
        window.request_animation_engine_frame(AnimationDriver::Paint);
        let baseline = test_window.requested_frame_count();

        window.set_inactive_animation_engine_enabled(true);

        assert_eq!(test_window.requested_frame_count(), baseline + 1);
        assert_eq!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::animation_tick())
        );
    });
}

#[gpui::test]
fn layout_animation_engine_frame_uses_view_animation_frame(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();

        window.request_animation_engine_frame(AnimationDriver::Layout);

        assert_eq!(test_window.requested_frame_count(), baseline + 1);
        assert_eq!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::ui_commit_and_presentation())
        );
    });
}

#[gpui::test]
fn inactive_request_animation_frame_requests_animation_frame(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        window.active.set(false);

        window.request_animation_frame();
        window.request_animation_frame();

        assert!(window.test_inactive_animation_frame_pending());
        assert_eq!(test_window.requested_frame_count(), baseline + 1);
        assert_eq!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::animation_tick())
        );
    });
}

#[gpui::test]
fn repeated_on_next_frame_requests_are_coalesced(cx: &mut TestAppContext) {
    let callbacks_ran = Rc::new(Cell::new(0));
    let window = cx.add_empty_window();
    let test_window =
        window.update(|window, _cx| window.platform_window.as_test().unwrap().clone());
    let baseline = test_window.requested_frame_count();

    window.update(|window, _cx| {
        for _ in 0..3 {
            let callbacks_ran = callbacks_ran.clone();
            window.on_next_frame(move |_, _| {
                callbacks_ran.set(callbacks_ran.get() + 1);
            });
        }
    });

    assert_eq!(test_window.requested_frame_count(), baseline + 1);
    test_window.simulate_request_frame(PlatformFrameRequest::animation_tick());
    cx.run_until_parked();
    assert_eq!(callbacks_ran.get(), 3);
}

#[gpui::test]
fn deadline_invalidation_does_not_request_immediate_frame(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();

        window.request_invalidation_at(Instant::now() + Duration::from_secs(1), cx);

        assert!(window.test_deadline_invalidation_pending());
        assert_eq!(test_window.requested_frame_count(), baseline);
    });
}

#[gpui::test]
fn deadline_invalidation_notifies_after_deadline(cx: &mut TestAppContext) {
    let (_view, cx) = cx.add_window_view(|_, _| EmptyTestView);
    cx.update(|window, cx| {
        window.request_invalidation_at(Instant::now() + Duration::from_millis(50), cx);
    });

    cx.executor().advance_clock(Duration::from_millis(50));
    cx.run_until_parked();

    let test_window = cx.update(|window, _| window.platform_window.as_test().unwrap().clone());
    assert!(!cx.update(|window, _| window.test_deadline_invalidation_pending()));
    assert_eq!(
        test_window.last_requested_frame(),
        Some(PlatformFrameRequest::ui_commit())
    );
}

#[gpui::test]
fn passive_mouse_move_does_not_extend_recent_input_present(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let stale_timestamp = Instant::now() - Duration::from_secs(2);
        window.last_input_timestamp.set(stale_timestamp);

        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(8.), px(8.)),
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );

        assert_eq!(window.last_input_timestamp.get(), stale_timestamp);
    });
}

#[gpui::test]
fn dragging_mouse_move_extends_recent_input_present(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let stale_timestamp = Instant::now() - Duration::from_secs(2);
        window.last_input_timestamp.set(stale_timestamp);

        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(8.), px(8.)),
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
            cx,
        );

        assert!(window.last_input_timestamp.get() > stale_timestamp);
        assert_ne!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::presentation())
        );
    });
}

#[gpui::test]
fn background_pointer_button_does_not_extend_recent_input_present(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let stale_timestamp = Instant::now() - Duration::from_secs(2);
        window.last_input_timestamp.set(stale_timestamp);

        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(8.), px(8.)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: point(px(8.), px(8.)),
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );

        assert_eq!(window.last_input_timestamp.get(), stale_timestamp);
    });
}

#[gpui::test]
fn inert_hitbox_pointer_button_does_not_extend_recent_input_present(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let stale_timestamp = Instant::now() - Duration::from_secs(2);
        window.last_input_timestamp.set(stale_timestamp);

        let hitbox = Hitbox {
            id: window.next_hitbox_id,
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(16.), px(16.))),
            content_mask: ContentMask {
                bounds: Bounds::new(Point::default(), window.viewport_size),
                ..Default::default()
            },
            behavior: HitboxBehavior::Normal,
        };
        window.next_hitbox_id = window.next_hitbox_id.next();
        window.rendered_frame.hitboxes.push(hitbox);

        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(8.), px(8.)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: point(px(8.), px(8.)),
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );

        assert_eq!(window.last_input_timestamp.get(), stale_timestamp);
    });
}

#[gpui::test]
fn handled_pointer_button_does_not_extend_recent_input_present(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let stale_timestamp = Instant::now() - Duration::from_secs(2);
        window.last_input_timestamp.set(stale_timestamp);

        let hitbox = Hitbox {
            id: window.next_hitbox_id,
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(16.), px(16.))),
            content_mask: ContentMask {
                bounds: Bounds::new(Point::default(), window.viewport_size),
                ..Default::default()
            },
            behavior: HitboxBehavior::Normal,
        };
        window.next_hitbox_id = window.next_hitbox_id.next();
        window.rendered_frame.hitboxes.push(hitbox);
        window
            .rendered_frame
            .mouse_listeners
            .push(MouseListener::new::<MouseDownEvent>(Box::new(
                move |event, _, _, cx| {
                    if event.is::<MouseDownEvent>() {
                        cx.stop_propagation();
                    }
                },
            )));

        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(8.), px(8.)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );

        assert_eq!(window.last_input_timestamp.get(), stale_timestamp);
    });
}

#[gpui::test]
fn passive_mouse_move_over_empty_area_skips_listener_dispatch(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let listener_calls = Rc::new(Cell::new(0));
        let listener_calls_clone = listener_calls.clone();
        window
            .rendered_frame
            .mouse_listeners
            .push(MouseListener::new::<MouseMoveEvent>(Box::new(
                move |event, _, _, _| {
                    if event.is::<MouseMoveEvent>() {
                        listener_calls_clone.set(listener_calls_clone.get() + 1);
                    }
                },
            )));

        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(8.), px(8.)),
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );

        assert_eq!(listener_calls.get(), 0);
    });
}

#[gpui::test]
fn passive_mouse_move_entering_hitbox_still_dispatches(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let listener_calls = Rc::new(Cell::new(0));
        let listener_calls_clone = listener_calls.clone();
        let hitbox = Hitbox {
            id: window.next_hitbox_id,
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(16.), px(16.))),
            content_mask: ContentMask {
                bounds: Bounds::new(Point::default(), window.viewport_size),
                ..Default::default()
            },
            behavior: HitboxBehavior::Normal,
        };
        window.next_hitbox_id = window.next_hitbox_id.next();
        window.rendered_frame.hitboxes.push(hitbox);
        window
            .rendered_frame
            .mouse_listeners
            .push(MouseListener::new::<MouseMoveEvent>(Box::new(
                move |event, _, _, _| {
                    if event.is::<MouseMoveEvent>() {
                        listener_calls_clone.set(listener_calls_clone.get() + 1);
                    }
                },
            )));

        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(8.), px(8.)),
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );

        assert_eq!(listener_calls.get(), 2);
    });
}

#[gpui::test]
fn mouse_dispatch_skips_unrelated_listener_types(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let listener_calls = Rc::new(Cell::new(0));
        let listener_calls_clone = listener_calls.clone();
        let hitbox = Hitbox {
            id: window.next_hitbox_id,
            bounds: Bounds::new(point(px(0.), px(0.)), size(px(16.), px(16.))),
            content_mask: ContentMask {
                bounds: Bounds::new(Point::default(), window.viewport_size),
                ..Default::default()
            },
            behavior: HitboxBehavior::Normal,
        };
        window.next_hitbox_id = window.next_hitbox_id.next();
        window.rendered_frame.hitboxes.push(hitbox);
        window
            .rendered_frame
            .mouse_listeners
            .push(MouseListener::new::<MouseMoveEvent>(Box::new(
                move |_, _, _, _| {
                    listener_calls_clone.set(listener_calls_clone.get() + 1);
                },
            )));

        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(8.), px(8.)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );

        assert_eq!(listener_calls.get(), 0);
    });
}

#[gpui::test]
fn refresh_requests_ui_commit(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        window.refreshing = false;
        window.invalidator.set_phase(DrawPhase::None);
        window.refresh();

        assert_eq!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::ui_commit())
        );
    });
}

#[gpui::test]
fn present_framebuffer_only_clears_needs_present(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        window.needs_present.set(true);

        window.present_framebuffer_only();

        assert!(!window.needs_present.get());
        assert_eq!(test_window.present_framebuffer_only_count(), 1);
    });
}

#[gpui::test]
fn deferred_platform_draw_preserves_needs_present_and_active_snapshot(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        test_window.set_frame_result(PlatformFrameResult::Deferred);

        let mut scene = crate::scene::Painter::default();
        scene.insert_primitive(Quad::default());
        scene.finish();
        let pending_scene = std::sync::Arc::new(crate::window::Paint::new(
            scene.into_scene(),
            crate::window::PaintGeometry {
                layout_extent: Some((1200, 700)),
                layout_epoch: 1,
                scale_factor: 1.0,
            },
        ));
        window
            .presentation_state
            .publish_pending(Arc::clone(&pending_scene), []);
        assert!(window.presentation_state.has_pending_scene());
        window.needs_present.set(true);
        window.scene_animation_needs_commit.set(true);

        let result = window.present();

        assert_eq!(result, PlatformFrameResult::Deferred);
        assert!(window.needs_present.get());
        assert!(window.scene_animation_needs_commit.get());
        assert!(!window.presentation_state.has_pending_scene());
        assert!(Arc::ptr_eq(
            &window
                .presentation_state
                .active_paint()
                .expect("deferred submission must retain the publication"),
            &pending_scene,
        ));
        assert_eq!(test_window.draw_count(), 1);
    });
}

#[gpui::test]
fn queued_platform_draw_transfers_present_ownership(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        test_window.set_frame_result(PlatformFrameResult::Queued);
        window.needs_present.set(true);
        window.scene_animation_needs_commit.set(true);

        assert_eq!(window.present(), PlatformFrameResult::Queued);
        assert!(!window.needs_present.get());
        assert!(!window.scene_animation_needs_commit.get());
        assert!(PlatformFrameResult::Queued.is_accepted());
        assert!(!PlatformFrameResult::Deferred.is_accepted());
    });
}

#[gpui::test]
fn clean_active_window_frame_skips_present(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        window.active.set(true);
        window.needs_present.set(false);
        window.invalidator.set_dirty(false);
        window.test_complete_frame(None, _cx);
    });
}

#[gpui::test]
fn clean_completed_frame_releases_dirty_frame_schedule_gate(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        window.dirty_frame_scheduled = true;
        window.invalidator.set_dirty(false);

        window.test_complete_frame(None, cx);

        assert!(!window.dirty_frame_scheduled);
        let baseline = test_window.requested_frame_count();
        window.invalidator.set_dirty(true);
        window.schedule_dirty_frame();
        assert_eq!(test_window.requested_frame_count(), baseline + 1);
    });
}

#[gpui::test]
fn retained_prepaint_reuse_rejects_invalid_frame_range(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let mut start = PrepaintStateIndex::default();
        start.hitboxes_index = 1;
        let end = start.clone();

        assert!(!window.reuse_prepaint(start..end));
    });
}

#[gpui::test]
fn retained_paint_reuse_rejects_invalid_frame_range(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let mut start = PaintIndex::default();
        start.scene_index = 1;
        let end = start.clone();

        assert!(!window.reuse_paint(start..end));
    });
}

#[gpui::test]
fn over_budget_completed_dirty_frame_schedules_next_frame(cx: &mut TestAppContext) {
    let visual = cx.add_empty_window();
    let (test_window, baseline) = visual.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        window.invalidator.set_dirty(true);
        window.refreshing = false;
        window.test_complete_frame(Some(DIRTY_FRAME_BACKPRESSURE_BUDGET), cx);
        assert!(!window.test_dirty_frame_throttle_pending());
        (test_window, baseline)
    });

    assert_eq!(test_window.requested_frame_count(), baseline + 1);
    assert_eq!(
        test_window.last_requested_frame(),
        Some(PlatformFrameRequest::ui_commit())
    );
}

#[gpui::test]
fn slow_platform_draw_does_not_trigger_generation_backpressure(cx: &mut TestAppContext) {
    let visual = cx.add_empty_window();
    let test_window = visual.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        test_window.set_draw_delay(DIRTY_FRAME_BACKPRESSURE_BUDGET.saturating_mul(2));
        window.invalidator.set_dirty(true);
        window.refreshing = true;
        test_window
    });

    test_window.simulate_request_frame(PlatformFrameRequest::ui_commit());

    assert!(!visual.update(|window, _| window.test_dirty_frame_throttle_pending()));
}

#[gpui::test]
fn deferred_dirty_frame_retry_rechecks_until_frame_can_schedule(cx: &mut TestAppContext) {
    let (_view, visual) = cx.add_window_view(|_, _| PaintedTestView);
    let (test_window, baseline) = visual.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        window.active.set(false);
        window.needs_present.set(false);
        window
            .last_input_timestamp
            .set(Instant::now() - Duration::from_secs(2));
        window.invalidator.set_dirty(false);
        window.refreshing = false;
        window.dirty_frame_scheduled = false;
        window.dirty_frame_throttle_pending = false;
        window.dirty_frame_deferred_pending = false;
        window.frame_watchdog.set(FrameWatchdog::default());
        (test_window, baseline)
    });

    visual.update(|window, _cx| {
        window.refresh();
        assert!(window.test_dirty_frame_deferred_pending());
        assert!(window.frame_watchdog.get().pending);

        let retry_generation = window.frame_watchdog.get().generation;
        window.active.set(true);
        window.retry_deferred_dirty_frame(retry_generation);

        assert!(!window.frame_watchdog.get().pending);
        assert!(!window.dirty_frame_deferred_pending);
        assert!(window.refreshing);
    });

    assert_eq!(test_window.requested_frame_count(), baseline + 1);
    assert_eq!(
        test_window.last_requested_frame(),
        Some(PlatformFrameRequest::ui_commit())
    );
}

#[gpui::test]
fn deferred_dirty_frame_retry_rearms_while_a_frame_is_running(cx: &mut TestAppContext) {
    let (_view, visual) = cx.add_window_view(|_, _| PaintedTestView);
    let (test_window, baseline) = visual.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        window.active.set(false);
        window.needs_present.set(false);
        window
            .last_input_timestamp
            .set(Instant::now() - Duration::from_secs(2));
        window.invalidator.set_dirty(false);
        window.refreshing = false;
        window.dirty_frame_scheduled = false;
        window.dirty_frame_throttle_pending = false;
        window.dirty_frame_deferred_pending = false;
        window.frame_watchdog.set(FrameWatchdog::default());
        (test_window, baseline)
    });

    visual.update(|window, _cx| {
        window.refresh();
        assert!(window.test_dirty_frame_deferred_pending());
        let first_retry_generation = window.frame_watchdog.get().generation;

        window.refreshing = true;
        window.retry_deferred_dirty_frame(first_retry_generation);

        assert!(window.test_dirty_frame_deferred_pending());
        assert!(window.frame_watchdog.get().pending);
        let rearmed_generation = window.frame_watchdog.get().generation;
        assert_ne!(rearmed_generation, first_retry_generation);

        window.refreshing = false;
        window.complete_frame(FrameCompletion::DeferredInactiveDirty);
        assert!(window.invalidator.is_dirty());
        assert!(window.test_dirty_frame_deferred_pending());
        assert!(window.frame_watchdog.get().pending);

        window.retry_deferred_dirty_frame(rearmed_generation);

        assert!(!window.test_dirty_frame_deferred_pending());
        assert!(!window.frame_watchdog.get().pending);
        assert!(window.refreshing);
    });

    assert_eq!(test_window.requested_frame_count(), baseline + 1);
    assert_eq!(
        test_window.last_requested_frame(),
        Some(PlatformFrameRequest::ui_commit_and_presentation())
    );
}

#[gpui::test]
fn deferred_dirty_frame_retry_does_not_self_rearm_while_still_deferred(cx: &mut TestAppContext) {
    let (_view, visual) = cx.add_window_view(|_, _| PaintedTestView);
    let (test_window, baseline) = visual.update(|window, _cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        window.active.set(false);
        window.needs_present.set(false);
        window
            .last_input_timestamp
            .set(Instant::now() - Duration::from_secs(2));
        window.platform_window.minimize();
        window.invalidator.set_dirty(false);
        window.refreshing = false;
        window.dirty_frame_scheduled = false;
        window.dirty_frame_throttle_pending = false;
        window.dirty_frame_deferred_pending = false;
        window.frame_watchdog.set(FrameWatchdog::default());
        (test_window, baseline)
    });

    visual.update(|window, _cx| {
        window.refresh();
        assert!(window.test_dirty_frame_deferred_pending());
        assert!(window.frame_watchdog.get().pending);
        assert!(window.platform_window.is_minimized());

        let retry_generation = window.frame_watchdog.get().generation;
        window.retry_deferred_dirty_frame(retry_generation);

        assert!(window.test_dirty_frame_deferred_pending());
        assert!(!window.frame_watchdog.get().pending);
        assert!(!window.refreshing);
        assert!(!window.dirty_frame_scheduled);
    });

    assert_eq!(test_window.requested_frame_count(), baseline);
}

#[gpui::test]
fn stalled_platform_frame_request_retries_through_platform_scheduler(cx: &mut TestAppContext) {
    let visual = cx.add_empty_window();
    visual.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        window.active.set(true);
        window.invalidator.set_dirty(true);
        window.refreshing = false;
        window.dirty_frame_scheduled = false;
        window.dirty_frame_throttle_pending = false;
        window.dirty_frame_deferred_pending = false;
        window.frame_throttle.clear_delay();
        window.frame_watchdog.set(FrameWatchdog::default());
        window.frame_clock_state.borrow_mut().platform_request_pending = false;
        window.frame_clock_state.borrow_mut().pending_request = None;

        window.schedule_dirty_frame();

        assert!(window.refreshing);
        assert!(window.dirty_frame_scheduled);
        assert!(window.frame_watchdog.get().platform_pending);
        assert!(window.platform_frame_watchdog_task.borrow().is_some());
        assert_eq!(test_window.requested_frame_count(), baseline + 1);
        let stalled_generation = window.frame_watchdog.get().platform_generation;

        window.recover_stalled_platform_frame(stalled_generation, cx);

        assert!(window.refreshing);
        assert!(window.dirty_frame_scheduled);
        assert!(window.invalidator.is_dirty());
        assert!(window.frame_watchdog.get().platform_pending);
        assert!(window.platform_frame_watchdog_task.borrow().is_some());
        assert_eq!(
            window.frame_watchdog.get().platform_generation,
            stalled_generation + 1
        );
        assert_eq!(test_window.requested_frame_count(), baseline + 2);
        assert_eq!(
            test_window.last_requested_frame(),
            Some(PlatformFrameRequest::ui_commit())
        );
    });
}

#[gpui::test]
fn repeated_stalled_platform_frame_runs_through_ui_owner(cx: &mut TestAppContext) {
    let (_view, visual) = cx.add_window_view(|_, _| PaintedTestView);
    visual.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline_requests = test_window.requested_frame_count();
        let baseline_draws = test_window.draw_count();
        window.active.set(true);
        window.invalidator.set_dirty(true);
        window.refreshing = false;
        window.dirty_frame_scheduled = false;
        window.dirty_frame_throttle_pending = false;
        window.dirty_frame_deferred_pending = false;
        window.frame_throttle.clear_delay();
        window.frame_watchdog.set(FrameWatchdog::default());
        window.frame_clock_state.borrow_mut().platform_request_pending = false;
        window.frame_clock_state.borrow_mut().pending_request = None;

        window.schedule_dirty_frame();
        let first = window.frame_watchdog.get().platform_generation;
        window.recover_stalled_platform_frame(first, cx);
        assert!(window.frame_watchdog.get().platform_pending);
        assert_eq!(test_window.requested_frame_count(), baseline_requests + 2);

        let second = window.frame_watchdog.get().platform_generation;
        window.recover_stalled_platform_frame(second, cx);
        assert!(!window.frame_watchdog.get().platform_pending);
        assert!(!window.dirty_frame_scheduled);
        assert!(!window.refreshing);
        assert!(test_window.draw_count() > baseline_draws);
        assert_eq!(test_window.requested_frame_count(), baseline_requests + 2);
    });
}

#[gpui::test]
fn stalled_animation_engine_frame_retries_through_platform_scheduler(cx: &mut TestAppContext) {
    let visual = cx.add_empty_window();
    visual.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        let element_id = test_global_element_id("stalled-animation-engine-frame");
        window.active.set(true);
        window.invalidator.set_dirty(false);
        window.refreshing = false;
        window.dirty_frame_scheduled = false;
        window.frame_watchdog.set(FrameWatchdog::default());
        window.frame_clock_state.borrow_mut().platform_request_pending = false;
        window.frame_clock_state.borrow_mut().pending_request = None;

        window.animation_engine.borrow_mut().start_transition(
            &element_id,
            TransitionProperty::Opacity,
            AnimationSpec::new(Duration::ZERO).driver(AnimationDriver::Paint),
            window.animation_time(),
        );
        window.request_animation_engine_frame(AnimationDriver::Paint);

        assert!(!window.invalidator.is_dirty());
        assert!(window.frame_watchdog.get().platform_pending);
        assert_eq!(test_window.requested_frame_count(), baseline + 1);
        let stalled_generation = window.frame_watchdog.get().platform_generation;

        window.recover_stalled_platform_frame(stalled_generation, cx);

        assert_eq!(
            window.animation_engine_frame_driver.get(),
            Some(AnimationDriver::Paint)
        );
        assert_eq!(window.animation_engine.borrow().active_count(), 1);
        assert!(window.frame_watchdog.get().platform_pending);
        assert!(window.platform_frame_watchdog_task.borrow().is_some());
        assert_eq!(test_window.requested_frame_count(), baseline + 2);
    });
}

#[gpui::test]
fn stalled_hidden_platform_frame_waits_until_window_activation(cx: &mut TestAppContext) {
    let visual = cx.add_empty_window();
    visual.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        window.active.set(true);
        window.visibility = WindowVisibility::Hidden;
        window.has_completed_rendered_frame = true;
        window.invalidator.set_dirty(true);
        window.refreshing = false;
        window.dirty_frame_scheduled = false;
        window.dirty_frame_throttle_pending = false;
        window.dirty_frame_deferred_pending = false;
        window.frame_throttle.clear_delay();
        window.frame_watchdog.set(FrameWatchdog::default());
        window.frame_clock_state.borrow_mut().platform_request_pending = false;
        window.frame_clock_state.borrow_mut().pending_request = None;

        window.schedule_dirty_frame();
        let stalled_generation = window.frame_watchdog.get().platform_generation;
        window.active.set(false);
        window.recover_stalled_platform_frame(stalled_generation, cx);

        assert!(window.refreshing);
        assert!(window.dirty_frame_scheduled);
        assert!(window.invalidator.is_dirty());
        assert!(!window.frame_watchdog.get().platform_pending);
        assert!(window.platform_frame_watchdog_task.borrow().is_none());
        assert_eq!(test_window.requested_frame_count(), baseline + 1);

        window.active.set(true);
        window.visibility = WindowVisibility::Visible;
        window.rearm_platform_frame_watchdog();

        assert!(window.frame_watchdog.get().platform_pending);
        assert!(window.platform_frame_watchdog_task.borrow().is_some());
        assert_eq!(test_window.requested_frame_count(), baseline + 1);
    });
}

#[gpui::test]
fn completed_dirty_frame_does_not_arm_generation_backpressure(cx: &mut TestAppContext) {
    let visual = cx.add_empty_window();
    let (test_window, baseline) = visual.update(|window, cx| {
        let test_window = window.platform_window.as_test().unwrap().clone();
        let baseline = test_window.requested_frame_count();
        window.invalidator.set_dirty(true);
        window.refreshing = false;
        window.test_complete_frame(Some(DIRTY_FRAME_BACKPRESSURE_BUDGET), cx);
        window.invalidator.set_dirty(false);
        (test_window, baseline)
    });

    visual.run_until_parked();

    assert_eq!(test_window.requested_frame_count(), baseline + 1);
    assert!(!visual.update(|window, _| window.test_dirty_frame_throttle_pending()));
}

#[gpui::test]
fn dirty_region_full_redraw_for_large_area(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, _cx| {
        let viewport =
            Bounds::new(Point::default(), window.viewport_size).scale(window.scale_factor);
        let mut region = DirtyRegion::empty();
        region.push(viewport);

        region.coalesce_if_large(viewport, DIRTY_REGION_FULL_REDRAW_RATIO);

        assert!(region.is_full());
    });
}

#[gpui::test]
fn backdrop_blur_scene_preserves_opacity_scale_and_order(cx: &mut TestAppContext) {
    let (_view, cx) = cx.add_window_view(|_, _| BackdropBlurTestView { show_blur: true });
    let logical_bounds = cx
        .debug_bounds("backdrop-blur-target")
        .expect("backdrop blur target should render");
    assert_eq!(logical_bounds.size.width, px(40.));
    assert_eq!(logical_bounds.size.height, px(20.));

    let (
        blur_bounds,
        blur_radius,
        blur_opacity,
        blur_index,
        blur_order,
        background_index,
        background_order,
        window_scale,
    ) = cx.update(|window, _cx| {
        let scene = &window.rendered_frame.scene();
        assert_eq!(scene.backdrop_blurs.len(), 1);
        let blur = scene
            .backdrop_blurs
            .first()
            .expect("backdrop blur should be emitted into the scene");
        let (blur_index, blur_bounds, blur_radius, blur_opacity, blur_order) = scene
            .paint_operations
            .views()
            .enumerate()
            .find_map(|(index, operation)| match operation {
                crate::scene::PaintOperationRef::Primitive(crate::scene::PrimitiveRef::BackdropBlur(blur)) => {
                    Some((index, blur.bounds, blur.radius, blur.opacity, blur.order))
                }
                _ => None,
            })
            .expect("backdrop blur operation should be present");
        assert_eq!(blur.bounds, blur_bounds);

        let (background_index, background_order) = scene
            .paint_operations
            .views()
            .enumerate()
            .skip(blur_index + 1)
            .find_map(|(index, operation)| match operation {
                crate::scene::PaintOperationRef::Primitive(crate::scene::PrimitiveRef::Quad(quad)) if quad.bounds == blur_bounds => {
                    Some((index, quad.order))
                }
                _ => None,
            })
            .expect("same-element background should be emitted after backdrop blur");

        (
            blur_bounds,
            blur_radius,
            blur_opacity,
            blur_index,
            blur_order,
            background_index,
            background_order,
            window.scale_factor,
        )
    });

    let visual_scale = 1.5 * window_scale;
    assert!((blur_bounds.size.width.0 - logical_bounds.size.width.0 * visual_scale).abs() < 0.001);
    assert!(
        (blur_bounds.size.height.0 - logical_bounds.size.height.0 * visual_scale).abs() < 0.001
    );
    let logical_center_x = logical_bounds.origin.x.0 + logical_bounds.size.width.0 / 2.0;
    let logical_center_y = logical_bounds.origin.y.0 + logical_bounds.size.height.0 / 2.0;
    let blur_center_x = blur_bounds.origin.x.0 + blur_bounds.size.width.0 / 2.0;
    let blur_center_y = blur_bounds.origin.y.0 + blur_bounds.size.height.0 / 2.0;
    assert!((blur_center_x - logical_center_x * window_scale).abs() < 0.001);
    assert!((blur_center_y - logical_center_y * window_scale).abs() < 0.001);
    assert!((blur_radius.0 - 3.0 * visual_scale).abs() < 0.001);
    assert!((blur_opacity - 0.2).abs() < 0.001);
    assert!(blur_index < background_index);
    assert!(blur_order < background_order);
}

#[gpui::test]
fn backdrop_blur_unmount_clears_next_frame(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, _| BackdropBlurTestView { show_blur: true });
    cx.update(|window, _cx| {
        assert_eq!(window.rendered_frame.scene().backdrop_blurs.len(), 1);
    });

    view.update(cx, |view, cx| {
        view.show_blur = false;
        cx.notify();
    });
    cx.update(|window, cx| {
        window.draw(cx).clear();
        assert!(window.rendered_frame.scene().backdrop_blurs.is_empty());
    });
}

#[gpui::test]
fn element_blur_isolates_nested_content_and_group_opacity(cx: &mut TestAppContext) {
    let (_view, cx) = cx.add_window_view(|_, _| ElementBlurTestView { show_blur: true });
    cx.update(|window, _| {
        let scene = &window.rendered_frame.scene();
        assert_eq!(scene.blurs.len(), 1);
        // The outside sibling stays in the main scene; neither filtered fill leaks into it.
        assert_eq!(scene.quads.len(), 1);
        let outer = &scene.blurs[0];
        assert!((outer.opacity - 0.2).abs() < 0.001);
        assert_eq!(outer.content.quads.len(), 1);
        assert_eq!(outer.content.quads[0].background.solid.a, 1.0);
        assert_eq!(outer.content.blurs.len(), 1);
        let inner = &outer.content.blurs[0];
        assert_eq!(inner.opacity, 0.5);
        assert_eq!(inner.content.quads.len(), 1);
        assert_eq!(inner.content.quads[0].background.solid.a, 1.0);
        assert!(outer.bounds.size.width.0 > 40.0 * window.scale_factor());
    });
}

#[gpui::test]
fn element_blur_unmount_clears_nested_filters(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, _| ElementBlurTestView { show_blur: true });
    view.update(cx, |view, cx| {
        view.show_blur = false;
        cx.notify();
    });
    cx.update(|window, cx| {
        window.draw(cx).clear();
        assert!(window.rendered_frame.scene().blurs.is_empty());
        assert_eq!(window.rendered_frame.scene().quads.len(), 1);
    });
}

struct OrdinaryRetainedChildView {
    label: SharedString,
    renders: Rc<Cell<usize>>,
}

impl Render for OrdinaryRetainedChildView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        crate::div()
            .w(px(100.))
            .h(px(30.))
            .id("ordinary-retained-child")
            .cursor_pointer()
            .child(self.label.clone())
    }
}

struct OrdinaryRetainedParentView {
    child: Entity<OrdinaryRetainedChildView>,
    renders: Rc<Cell<usize>>,
}

impl Render for OrdinaryRetainedParentView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        crate::div().size_full().child(self.child.clone())
    }
}

#[gpui::test]
fn ordinary_view_is_drawn_again_when_nothing_it_read_changed(cx: &mut TestAppContext) {
    let child_renders = Rc::new(Cell::new(0));
    let parent_renders = Rc::new(Cell::new(0));
    let (child, parent, window) = cx.update(|cx| {
        let child = cx.new(|_| OrdinaryRetainedChildView {
            label: "child".into(),
            renders: child_renders.clone(),
        });
        let window = cx
            .open_window(WindowOptions::default(), |_, cx| {
                cx.new(|_| OrdinaryRetainedParentView {
                    child: child.clone(),
                    renders: parent_renders.clone(),
                })
            })
            .unwrap();
        let parent = cx.read_window(&window, |parent, _| parent).unwrap();
        (child, parent, AnyWindowHandle::from(window))
    });

    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear();
        let child_baseline = child_renders.get();
        let parent_baseline = parent_renders.get();
        assert!(child_baseline > 0, "the child view renders once");
        let hitboxes = window.rendered_frame.hitboxes.len();
        assert!(hitboxes > 0, "the child view registered its hitbox");

        // The parent is rebuilt, but the child view and everything inside it are unchanged.
        parent.update(cx, |_, cx| cx.notify());
        window.draw(cx).clear();
        assert_eq!(parent_renders.get(), parent_baseline + 1);
        assert_eq!(
            child_renders.get(),
            child_baseline,
            "an unchanged view must not run Render again"
        );
        assert_eq!(
            window.rendered_frame.hitboxes.len(),
            hitboxes,
            "a reused view keeps its committed hitboxes"
        );
        assert!(
            !window
                .rendered_frame
                .hit_test(point(px(10.), px(10.)))
                .ids
                .is_empty(),
            "a reused view still answers hit tests"
        );

        // A successful replay must stay eligible, not poison the next record
        // as if it contained an explicitly cached view.
        for _ in 0..5 {
            parent.update(cx, |_, cx| cx.notify());
            window.draw(cx).clear();
            assert_eq!(child_renders.get(), child_baseline);
            assert_eq!(window.rendered_frame.hitboxes.len(), hitboxes);
        }

        // Notifying the child view itself has to rebuild it.
        child.update(cx, |_, cx| cx.notify());
        window.draw(cx).clear();
        assert_eq!(child_renders.get(), child_baseline + 1);
    })
    .unwrap();
}

struct AutoRetainedDependencyTestView {
    model: Entity<u32>,
    renders: Rc<Cell<usize>>,
}

impl Render for AutoRetainedDependencyTestView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        let value = *self.model.read(cx);
        crate::div().w_full().h_full().child(format!("{value}"))
    }
}

struct AutoRetainedDependencyTestRoot {
    child: Entity<AutoRetainedDependencyTestView>,
}

impl Render for AutoRetainedDependencyTestRoot {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        crate::div().w(px(100.)).h(px(30.)).child(self.child.clone())
    }
}

#[gpui::test]
fn automatic_view_retention_rebuilds_on_dependency_notify(cx: &mut TestAppContext) {
    let renders = Rc::new(Cell::new(0));
    let (model, root, window) = cx.update(|cx| {
        let model = cx.new(|_| 1u32);
        let child = cx.new(|_| AutoRetainedDependencyTestView { model: model.clone(), renders: renders.clone() });
        let window = cx.open_window(WindowOptions::default(), |_, cx| {
            cx.new(|_| AutoRetainedDependencyTestRoot { child: child.clone() })
        }).unwrap();
        let root = cx.read_window(&window, |root, _| root).unwrap();
        (model, root, AnyWindowHandle::from(window))
    });
    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear();
        let baseline = renders.get();
        assert!(baseline > 0);
        root.update(cx, |_, cx| cx.notify());
        window.draw(cx).clear();
        assert_eq!(renders.get(), baseline);
        root.update(cx, |_, cx| cx.notify());
        window.draw(cx).clear();
        assert_eq!(renders.get(), baseline, "dependency must survive repeated automatic replay");
        model.update(cx, |value, cx| { *value = 2; cx.notify(); });
        window.draw(cx).clear();
        assert_eq!(renders.get(), baseline + 1);
    }).unwrap();
}

#[gpui::test]
fn pointer_exit_stays_outside_across_frame_hit_testing(cx: &mut TestAppContext) {
    let context = cx.add_empty_window();
    context.update(|window, cx| {
        let position = point(px(1.), px(1.));
        let hitbox = Hitbox {
            id: window.next_hitbox_id,
            bounds: Bounds::new(Point::default(), size(px(32.), px(32.))),
            content_mask: ContentMask::new(Bounds::new(Point::default(), window.viewport_size)),
            behavior: HitboxBehavior::Normal,
        };
        window.next_hitbox_id = window.next_hitbox_id.next();
        window.rendered_frame.hitboxes.push(hitbox.clone());
        window.next_frame.hitboxes.push(hitbox.clone());
        window.has_completed_rendered_frame = true;
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );
        assert!(window.mouse_hit_test.ids.contains(&hitbox.id));

        window.dispatch_event(
            PlatformInput::MouseExited(MouseExitEvent {
                position,
                ..Default::default()
            }),
            cx,
        );
        assert!(window.mouse_hit_test.ids.is_empty());
        assert!(window.next_frame.hit_test(position).ids.contains(&hitbox.id));
        assert!(window.pointer_hit_test(&window.next_frame, position).ids.is_empty());
        assert!(window.pointer_hit_test(&window.rendered_frame, position).ids.is_empty());

        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );
        assert!(window.mouse_hit_test.ids.contains(&hitbox.id));
        assert!(window.pointer_hit_test(&window.next_frame, position).ids.contains(&hitbox.id));
    });
}

#[gpui::test]
fn scroll_layer_input_matches_flat_hit_testing(cx: &mut TestAppContext) {
    let context = cx.add_empty_window();
    context.update(|window, _| {
        let frame = &mut window.next_frame;
        frame.hitboxes.clear();
        frame.layer_inputs.clear();
        let viewport = Bounds::new(point(px(10.), px(10.)), size(px(40.), px(40.)));
        let inner = Bounds::new(point(px(20.), px(20.)), size(px(10.), px(10.)));
        let make = |id, bounds, behavior| Hitbox {
            id: HitboxId(id),
            bounds,
            content_mask: ContentMask::new(bounds),
            behavior,
        };
        frame.hitboxes.push(make(1, viewport, HitboxBehavior::Normal));
        for id in 2..10 {
            frame.hitboxes.push(make(id, inner, HitboxBehavior::Normal));
        }
        frame.record_layer_input(1, inner);
        for id in 10..18 {
            frame.hitboxes.push(make(id, viewport, if id == 13 {
                HitboxBehavior::BlockMouseExceptScroll
            } else { HitboxBehavior::Normal }));
        }
        frame.record_layer_input(1, viewport);
        assert_eq!(frame.layer_inputs.len(), 2);
        let points = [point(px(0.), px(0.)), point(px(15.), px(15.)), point(px(25.), px(25.))];
        let indexed = points.map(|point| frame.hit_test(point));
        let groups = std::mem::take(&mut frame.layer_inputs);
        for (point, expected) in points.into_iter().zip(indexed) {
            let actual = frame.hit_test(point);
            assert_eq!(actual.ids, expected.ids);
            assert_eq!(actual.hover_hitbox_count, expected.hover_hitbox_count);
        }
        frame.layer_inputs = groups;
    });
}

#[gpui::test]
fn scroll_layer_input_carries_complete_ranges_and_rolls_back(cx: &mut TestAppContext) {
    let context = cx.add_empty_window();
    context.update(|window, _| {
        let viewport = Bounds::new(point(px(10.), px(10.)), size(px(40.), px(40.)));
        window.rendered_frame.hitboxes.clear();
        window.rendered_frame.layer_inputs.clear();
        window.next_frame.hitboxes.clear();
        window.next_frame.layer_inputs.clear();
        for id in 1..=16 {
            window.rendered_frame.hitboxes.push(Hitbox {
                id: HitboxId(id),
                bounds: viewport,
                content_mask: ContentMask::new(viewport),
                behavior: HitboxBehavior::Normal,
            });
        }
        // Nested groups close inside-out, at the same ending index.
        window.rendered_frame.record_layer_input(8, viewport);
        window.rendered_frame.record_layer_input(0, viewport);
        let baseline = window.prepaint_index();
        window.next_frame.carry_layer_inputs(&window.rendered_frame, 8..16);
        window.next_frame.hitboxes.share(&window.rendered_frame.hitboxes, 8..16, Point::default());
        assert_eq!(window.next_frame.layer_inputs.len(), 1);
        assert_eq!(window.next_frame.layer_inputs[0].hitboxes, 0..8);
        window.truncate_prepaint_to(baseline);
        assert!(window.next_frame.layer_inputs.is_empty());
        assert!(window.next_frame.hitboxes.is_empty());
    });
}

#[gpui::test]
fn scroll_input_projection_preserves_fixed_rounded_viewport(cx: &mut TestAppContext) {
    let context = cx.add_empty_window();
    context.update(|window, _| {
        let viewport = Bounds::new(point(px(10.), px(10.)), size(px(40.), px(40.)));
        let mask = ContentMask {
            bounds: viewport,
            corner_bounds: viewport,
            corner_radii: crate::Corners::from(px(4.)),
        };
        window.rendered_frame.hitboxes.clear();
        window.rendered_frame.layer_inputs.clear();
        window.next_frame.hitboxes.clear();
        window.next_frame.layer_inputs.clear();
        for id in 1..=8 {
            window.rendered_frame.hitboxes.push(Hitbox {
                id: HitboxId(id),
                bounds: Bounds::new(point(px(20.), px(55.)), size(px(10.), px(10.))),
                content_mask: mask,
                behavior: HitboxBehavior::Normal,
            });
        }
        let epoch = window.rendered_frame.input_clip_epoch;
        window.rendered_frame.record_scroll_layer_input(
            0, mask, Point::default(), 2.0, epoch,
        );
        assert!(window.next_frame.carry_input_span(
            &window.rendered_frame, 0..8, Some(point(px(0.), px(-10.))),
        ));
        let position = point(px(25.), px(40.));
        assert_eq!(window.next_frame.hit_test(position).ids.len(), 8);
        assert!(window.rendered_frame.hit_test(position).ids.is_empty());
        assert_eq!(window.next_frame.hitboxes.iter().next().unwrap().content_mask, mask);
        assert_eq!(window.next_frame.hitboxes.iter().next().unwrap().bounds.origin.y, px(35.));
        assert_eq!(window.rendered_frame.hitboxes.iter().next().unwrap().bounds.origin.y, px(55.));

        // No mutation if a nested clip invalidated the proof.
        window.rendered_frame.layer_inputs.clear();
        window.rendered_frame.input_clip_epoch = epoch.wrapping_add(1);
        window.rendered_frame.record_scroll_layer_input(
            0, mask, Point::default(), 2.0, epoch,
        );
        let before = window.next_frame.hitboxes.len();
        assert!(!window.next_frame.carry_input_span(
            &window.rendered_frame, 0..8, Some(point(px(0.), px(-10.))),
        ));
        assert_eq!(window.next_frame.hitboxes.len(), before);
    });
}
