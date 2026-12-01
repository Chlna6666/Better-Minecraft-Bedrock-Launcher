//! CPU-only native window publication benchmark. Run explicitly in release mode.
//! The test platform acknowledges presentation but never measures GPU work.

use std::{cell::Cell, rc::Rc, time::Instant};

use crate::{
    AppContext as _, Context, Entity, IntoElement, ParentElement, PlatformInput, Render,
    ScrollDelta, ScrollWheelEvent, Styled, TestAppContext, UniformListScrollHandle,
    VisualTestContext, Window, div, point, px, uniform_list_each,
};

const WARMUP: usize = 16;
const PREFIX: &str = "GPUI_FRAME_SCALING ";

struct Flat {
    nodes: usize,
    renders: Rc<Cell<usize>>,
}

impl Render for Flat {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        div().size_full().flex().flex_col().children((0..self.nodes).map(|index| {
            div().h(px(1.)).flex_shrink_0().w_full()
                .bg(if index % 2 == 0 { crate::red() } else { crate::blue() })
        }))
    }
}

struct Leaf {
    height: f32,
    renders: Rc<Cell<usize>>,
}

impl Render for Leaf {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        div().h(px(self.height)).w_full().bg(crate::blue())
    }
}

struct Rows {
    children: Rc<[Entity<Leaf>]>,
    scroll: UniformListScrollHandle,
    height: f32,
    renders: Rc<Cell<usize>>,
}

impl Render for Rows {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        let children = self.children.clone();
        uniform_list_each("frame-scaling-rows", children.len(), move |row, _, _| {
            children[row].clone()
        })
        .with_item_height(px(self.height))
        .with_row_revision(|_| 0)
        .track_scroll(self.scroll.clone())
        .w(px(200.))
        .h(px(120.))
        .flex_shrink_0()
    }
}

struct Pair {
    left: Entity<Rows>,
    right: Entity<Rows>,
    renders: Rc<Cell<usize>>,
}

impl Render for Pair {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        div().flex().flex_row().child(self.left.clone()).child(self.right.clone())
    }
}

#[derive(Default)]
struct Samples {
    draw_ns: Vec<u64>,
    dispatch_ns: Vec<u64>,
    retained_capacity: Vec<usize>,
    captured_rows: Vec<usize>,
}

impl Samples {
    fn push(&mut self, window: &Window, draw_ns: u64, dispatch_ns: u64) {
        self.draw_ns.push(draw_ns);
        self.dispatch_ns.push(dispatch_ns);
        self.retained_capacity.push(window.last_generation_stats.frame_retained_capacity);
        self.captured_rows.push(window.rendered_frame.scroll_rows.rows.len());
    }

    fn report(&self, scenario: &str, scale: usize) {
        let mut ordered = self.draw_ns.clone();
        ordered.sort_unstable();
        let percentile = |p: usize| ordered[(ordered.len() * p).div_ceil(100) - 1];
        println!("{PREFIX}{}", serde_json::json!({
            "scenario": scenario,
            "scale": scale,
            "samples": ordered.len(),
            "p50_ns": percentile(50),
            "p95_ns": percentile(95),
            "p99_ns": percentile(99),
            "max_ns": ordered.last().unwrap(),
            "draw_ns": self.draw_ns,
            "dispatch_ns": self.dispatch_ns,
            "frame_retained_capacity": self.retained_capacity,
            "captured_rows": self.captured_rows,
        }));
    }
}

fn ordinary(nodes: usize, samples: usize) {
    let mut app = TestAppContext::single();
    let renders = Rc::new(Cell::new(0));
    let (_, cx) = app.add_window_view(|_, _| Flat { nodes, renders: renders.clone() });
    let mut result = Samples::default();
    cx.update(|window, app| {
        for iteration in 0..WARMUP + samples {
            window.refresh();
            let before = renders.get();
            let started = Instant::now();
            window.draw(app).clear();
            let elapsed = started.elapsed().as_nanos() as u64;
            assert!(renders.get() > before, "ordinary frame did not render its root");
            assert!(window.rendered_frame.scroll_rows.rows.is_empty());
            if iteration >= WARMUP {
                result.push(window, elapsed, 0);
            }
            assert!(window.test_present().is_accepted());
        }
    });
    result.report("ordinary-full-frame", nodes);
    app.quit();
}

fn wheel(x: f32, dy: f32) -> PlatformInput {
    PlatformInput::ScrollWheel(ScrollWheelEvent {
        position: point(px(x), px(48.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
        ..Default::default()
    })
}

fn boundary(
    cx: &mut VisualTestContext,
    roots: &[Rc<Cell<usize>>; 3],
    leaves: &[Rc<Cell<usize>>; 2],
    right_height: f32,
    both: bool,
    result: Option<&mut Samples>,
) {
    cx.update(|window, app| {
        let before = roots.each_ref().map(|count| count.get());
        let leaf_before = leaves.each_ref().map(|count| count.get());
        let started = Instant::now();
        window.dispatch_event(wheel(8., -24.), app);
        if both {
            window.dispatch_event(wheel(208., -right_height), app);
        }
        let dispatch_ns = started.elapsed().as_nanos() as u64;
        // Inspect the intended delta, not its coverage certificate. Never
        // call prepare_* or certificate before timing the actual draw.
        let expected = window.rendered_frame.scroll_rows.uniform_boundary_entered_counts();
        assert_eq!(expected.len(), if both { 2 } else { 1 });
        assert!(expected.iter().all(|&count| count > 0));
        let started = Instant::now();
        window.draw(app).clear();
        let draw_ns = started.elapsed().as_nanos() as u64;
        assert_eq!(roots.each_ref().map(|count| count.get()), before,
            "boundary fell back to root/list rendering");
        let after = leaves.each_ref().map(|count| count.get());
        assert!(after[0] > leaf_before[0]);
        assert_eq!(after[1] > leaf_before[1], both);
        assert_eq!(after[0] - leaf_before[0] + after[1] - leaf_before[1],
            expected.iter().sum::<usize>(), "unexpected row materialization");
        assert!(window.rendered_frame.scroll_rows.uniform_boundary_entered_counts().is_empty());
        assert!(!window.invalidator.is_dirty());
        if let Some(result) = result {
            result.push(window, draw_ns, dispatch_ns);
        }
        assert!(window.test_present().is_accepted());
    });
}

fn row_frames(right_height: f32, samples: usize) {
    let mut app = TestAppContext::single();
    let roots = std::array::from_fn::<_, 3, _>(|_| Rc::new(Cell::new(0)));
    let leaves = std::array::from_fn::<_, 2, _>(|_| Rc::new(Cell::new(0)));
    let row_count = (samples + WARMUP) * 3 + 256;
    let (_, cx) = app.add_window_view(|window, cx| {
        window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
        let mut make_rows = |index: usize, height: f32| {
            let children: Rc<[Entity<Leaf>]> = (0..row_count)
                .map(|_| cx.new(|_| Leaf { height, renders: leaves[index].clone() }))
                .collect::<Vec<_>>().into();
            cx.new(|_| Rows {
                children,
                scroll: UniformListScrollHandle::new(),
                height,
                renders: roots[index + 1].clone(),
            })
        };
        Pair {
            left: make_rows(0, 24.),
            right: make_rows(1, right_height),
            renders: roots[0].clone(),
        }
    });
    // Establish the same nonaligned viewport and accepted presentation
    // as the native independent-boundary correctness fixtures.
    cx.update(|window, app| {
        window.draw(app).clear();
        assert!(window.test_present().is_accepted());
        for _ in 0..2 {
            window.dispatch_event(wheel(8., -1.), app);
            window.dispatch_event(wheel(208., -0.25), app);
            window.draw(app).clear();
            assert!(window.test_present().is_accepted());
        }
    });
    let mut full = Samples::default();
    let mut cold = Samples::default();
    let mut warm = Samples::default();
    let mut mixed = Samples::default();
    for iteration in 0..WARMUP + samples {
        cx.update(|window, app| {
            // Force ordinary publication, so cold means the first boundary
            // after a new full frame, not a previously certified boundary.
            window.refresh();
            let before = roots.each_ref().map(|count| count.get());
            let started = Instant::now();
            window.draw(app).clear();
            let draw_ns = started.elapsed().as_nanos() as u64;
            assert!(roots.iter().zip(before).all(|(count, old)| count.get() > old));
            assert_eq!(window.rendered_frame.scroll_rows.retained_uniform_builder_count(), 2);
            if iteration >= WARMUP {
                full.push(window, draw_ns, 0);
            }
            assert!(window.test_present().is_accepted());
        });
        let record = iteration >= WARMUP;
        boundary(cx, &roots, &leaves, right_height, false, record.then_some(&mut cold));
        boundary(cx, &roots, &leaves, right_height, false, record.then_some(&mut warm));
        boundary(cx, &roots, &leaves, right_height, true, record.then_some(&mut mixed));
    }
    let scale = (120. / right_height) as usize;
    full.report("qualified-full-frame", scale);
    cold.report("first-boundary-after-full-frame", scale);
    warm.report("warm-boundary", scale);
    mixed.report("two-list-boundary", scale);
    app.quit();
}

#[test]
#[ignore = "explicit release-mode performance benchmark; not a timing assertion"]
fn full_frame_scaling() {
    let samples = std::env::var("GPUI_FRAME_SCALING_SAMPLES")
        .map(|value| value.parse::<usize>().expect("integer sample count"))
        .unwrap_or(256);
    assert!((100..=10_000).contains(&samples));
    for nodes in [128, 1024, 4096] {
        ordinary(nodes, samples);
    }
    // Same target list, different amounts of captured sibling membership.
    for height in [24., 4., 1.] {
        row_frames(height, samples);
    }
}
