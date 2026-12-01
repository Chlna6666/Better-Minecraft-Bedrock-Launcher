//! CPU-only native window publication benchmark. Run explicitly in release mode.
//! The test platform acknowledges presentation but never measures GPU work.

use std::{cell::Cell, rc::Rc, time::{Duration, Instant}};

use crate::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement, PlatformInput, Render,
    ScrollDelta, ScrollWheelEvent, Styled, TestAppContext, UniformListScrollHandle,
    VisualTestContext, Window, div, point, px, uniform_list_each,
};

const WARMUP: usize = 16;
const PREFIX: &str = "GPUI_FRAME_SCALING ";

// The existing optional DHAT dependency is used only in the unit test
// executable. Never compare profiled latency with the normal allocator.
#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

#[derive(Default)]
struct DrawSample {
    draw_ns: Option<u64>,
    #[cfg(feature = "dhat-heap")]
    allocation_blocks: u64,
    #[cfg(feature = "dhat-heap")]
    allocation_bytes: u64,
    #[cfg(feature = "dhat-heap")]
    scoped_peak_bytes: usize,
    #[cfg(feature = "dhat-heap")]
    scoped_live_bytes: usize,
}

fn measure_draw(window: &mut Window, app: &mut App) -> DrawSample {
    #[cfg(not(feature = "dhat-heap"))]
    {
        let started = Instant::now();
        window.draw(app).clear();
        DrawSample { draw_ns: Some(started.elapsed().as_nanos() as u64) }
    }
    #[cfg(feature = "dhat-heap")]
    {
        // Track only allocations made during this draw. Existing live
        // allocations, native allocations and process RSS are not included.
        let _profiler = dhat::Profiler::builder().testing().build();
        window.draw(app).clear();
        let stats = dhat::HeapStats::get();
        DrawSample {
            draw_ns: None,
            allocation_blocks: stats.total_blocks,
            allocation_bytes: stats.total_bytes,
            scoped_peak_bytes: stats.max_bytes,
            scoped_live_bytes: stats.curr_bytes,
        }
    }
}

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
    allocation_blocks: Vec<u64>,
    allocation_bytes: Vec<u64>,
    scoped_peak_bytes: Vec<usize>,
    scoped_live_bytes: Vec<usize>,
}

impl Samples {
    fn push(&mut self, window: &Window, sample: DrawSample, dispatch_ns: u64) {
        if let Some(draw_ns) = sample.draw_ns {
            self.draw_ns.push(draw_ns);
            self.dispatch_ns.push(dispatch_ns);
        }
        #[cfg(feature = "dhat-heap")]
        {
            self.allocation_blocks.push(sample.allocation_blocks);
            self.allocation_bytes.push(sample.allocation_bytes);
            self.scoped_peak_bytes.push(sample.scoped_peak_bytes);
            self.scoped_live_bytes.push(sample.scoped_live_bytes);
        }
        self.retained_capacity.push(window.last_generation_stats.frame_retained_capacity);
        self.captured_rows.push(window.rendered_frame.scroll_rows.rows.len());
    }

    fn report(&self, scenario: &str, scale: usize) {
        let mut ordered = self.draw_ns.clone();
        ordered.sort_unstable();
        let percentile = |p: usize| {
            if ordered.is_empty() { None } else {
                Some(ordered[(ordered.len() * p).div_ceil(100) - 1])
            }
        };
        println!("{PREFIX}{}", serde_json::json!({
            "scenario": scenario,
            "scale": scale,
            "samples": self.captured_rows.len(),
            "mode": if cfg!(feature = "dhat-heap") { "allocation" } else { "latency" },
            "p50_ns": percentile(50),
            "p95_ns": percentile(95),
            "p99_ns": percentile(99),
            "max_ns": ordered.last(),
            "draw_ns": self.draw_ns,
            "dispatch_ns": self.dispatch_ns,
            "frame_retained_capacity": self.retained_capacity,
            "captured_rows": self.captured_rows,
            "allocation_blocks": self.allocation_blocks,
            "allocation_bytes": self.allocation_bytes,
            "scoped_peak_bytes": self.scoped_peak_bytes,
            "scoped_live_bytes": self.scoped_live_bytes,
        }));
    }
}

fn ordinary(nodes: usize, samples: usize, warmup: usize) {
    let mut app = TestAppContext::single();
    let renders = Rc::new(Cell::new(0));
    let (_, cx) = app.add_window_view(|_, _| Flat { nodes, renders: renders.clone() });
    let mut result = Samples::default();
    cx.update(|window, app| {
        for iteration in 0..warmup + samples {
            window.refresh();
            let before = renders.get();
            let sample = measure_draw(window, app);
            assert!(renders.get() > before, "ordinary frame did not render its root");
            assert!(window.rendered_frame.scroll_rows.rows.is_empty());
            if iteration >= warmup {
                result.push(window, sample, 0);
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
        let sample = measure_draw(window, app);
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
            result.push(window, sample, dispatch_ns);
        }
        assert!(window.test_present().is_accepted());
    });
}

fn row_frames(right_height: f32, samples: usize, warmup: usize) {
    let mut app = TestAppContext::single();
    let roots = std::array::from_fn::<_, 3, _>(|_| Rc::new(Cell::new(0)));
    let leaves = std::array::from_fn::<_, 2, _>(|_| Rc::new(Cell::new(0)));
    // Reset offsets before each sample. Logical item count is independent
    // of sample count and does not inflate the application's live entities.
    let row_count = 256;
    let handles = [UniformListScrollHandle::new(), UniformListScrollHandle::new()];
    let (_, cx) = app.add_window_view(|window, cx| {
        window.platform_window.as_test().unwrap().set_deferred_scroll_support(true);
        let mut make_rows = |index: usize, height: f32| {
            let children: Rc<[Entity<Leaf>]> = (0..row_count)
                .map(|_| cx.new(|_| Leaf { height, renders: leaves[index].clone() }))
                .collect::<Vec<_>>().into();
            cx.new(|_| Rows {
                children,
                scroll: handles[index].clone(),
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
    let mut full = Samples::default();
    let mut cold = Samples::default();
    let mut warm = Samples::default();
    let mut mixed = Samples::default();
    for iteration in 0..warmup + samples {
        let record = iteration >= warmup;
        cx.update(|window, app| {
            for handle in &handles {
                handle.base_handle().set_offset(point(px(0.), px(0.)));
            }
            // An explicit refresh disables row capture. It resets the
            // fixture, but is NOT a qualified-frame timing sample.
            window.refresh();
            window.draw(app).clear();
            assert!(window.test_present().is_accepted());
            assert_eq!(window.rendered_frame.scroll_rows.retained_uniform_builder_count(), 0);

            // The native gate requires a scoped placement draw with
            // previously captured rows. Re-admit through real wheel
            // events and measure the draw that first publishes factories.
            for _ in 0..16 {
                let started = Instant::now();
                window.dispatch_event(wheel(8., -1.), app);
                window.dispatch_event(wheel(208., -right_height / 8.), app);
                let dispatch_ns = started.elapsed().as_nanos() as u64;
                let sample = measure_draw(window, app);
                let admitted = window.rendered_frame.scroll_rows.retained_uniform_builder_count() == 2;
                assert!(window.test_present().is_accepted());
                if admitted {
                    assert!(window.last_generation_stats.prepaint_elapsed > Duration::ZERO,
                        "factory admission must be a full traversal, not retained placement");
                    if record {
                        full.push(window, sample, dispatch_ns);
                    }
                    return;
                }
            }
            panic!("qualified frame failed to publish both independent factories");
        });
        // No certificate/prepare call between admission and this first
        // independent boundary. Subsequent operations use the same frame.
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
    let minimum = if cfg!(feature = "dhat-heap") { 1 } else { 100 };
    assert!((minimum..=10_000).contains(&samples));
    run_scaling(samples, WARMUP);
}

// CI verifies the actual benchmark fixture without pretending that one
// sample on a shared runner establishes a performance baseline.
#[test]
fn frame_scaling_smoke() {
    run_scaling(1, 0);
}

fn run_scaling(samples: usize, warmup: usize) {
    for nodes in [128, 1024, 4096] {
        ordinary(nodes, samples, warmup);
    }
    for height in [24., 4., 1.] {
        row_frames(height, samples, warmup);
    }
}
