//! A full (non-virtual) 1024-cell view differential, independent of the stress benchmark.
use super::*;
use crate::{
    DevicePixels, Div, Font, FontId, FontMetrics, FontRun, GlyphId, GlyphRasterization, Hsla,
    LayoutId, LineLayout, NoopTextSystem, PlatformTextSystem, RenderGlyphParams, SharedString,
    TextSystem, WindowTextSystem,
    primitives::{MonochromeSprite, Quad},
    scene::{PaintOperationRef, PrimitiveRef, Scene},
};
use std::path::PathBuf;

const CELL_COUNT: usize = 1024;
const TEXT_TARGET: usize = 35;
const STYLE_TARGET: usize = 513;
const REMOVED: usize = 208;

// The default test text backend produces no bitmap. Supply deterministic masks so
// real GPUI text layout/paint and Scene sprite placement remain observable on CI,
// without any platform font or GPU dependency.
struct OracleTextSystem;

impl PlatformTextSystem for OracleTextSystem {
    fn add_fonts(&self, _: Vec<Cow<'static, [u8]>>) -> crate::Result<()> {
        Ok(())
    }

    fn add_font_paths(&self, _: Vec<PathBuf>) -> crate::Result<()> {
        Ok(())
    }

    fn platform_font_family(&self) -> SharedString {
        "Oracle Sans".into()
    }

    fn all_font_names(&self) -> Vec<String> {
        vec!["Oracle Sans".into(), "Oracle Alternate".into()]
    }

    fn font_id(&self, font: &Font) -> crate::Result<FontId> {
        Ok(FontId(usize::from(
            font.family.as_ref() == "Oracle Alternate",
        )))
    }

    fn font_metrics(&self, font: FontId) -> FontMetrics {
        NoopTextSystem.font_metrics(font)
    }

    fn typographic_bounds(&self, font: FontId, glyph: GlyphId) -> crate::Result<Bounds<f32>> {
        NoopTextSystem.typographic_bounds(font, glyph)
    }

    fn advance(&self, _: FontId, _: GlyphId) -> crate::Result<Size<f32>> {
        Ok(size(600., 0.))
    }

    fn glyph_for_char(&self, _: FontId, ch: char) -> Option<GlyphId> {
        Some(GlyphId(ch as u32))
    }

    fn glyph_raster_bounds(
        &self,
        params: &RenderGlyphParams,
    ) -> crate::Result<Bounds<DevicePixels>> {
        let em = params.font_size.0 * params.scale_factor;
        let w = DevicePixels((em * 0.45).ceil() as i32);
        let h = DevicePixels((em * 0.7).ceil() as i32);
        Ok(Bounds::new(
            point(DevicePixels(0), DevicePixels(-h.0)),
            size(w, h),
        ))
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        bounds: Bounds<DevicePixels>,
    ) -> crate::Result<GlyphRasterization> {
        let len = (bounds.size.width.0 * bounds.size.height.0) as usize;
        Ok(GlyphRasterization::Bitmap {
            size: bounds.size,
            bytes: vec![64 + (params.glyph_id.0 % 128) as u8; len],
        })
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        let mut layout = NoopTextSystem.layout_line(text, font_size, runs);
        for run in &mut layout.runs {
            if let Some(font) = runs.first() {
                run.font_id = font.font_id;
            }
            for glyph in &mut run.glyphs {
                glyph.id = GlyphId(text[glyph.index..].chars().next().unwrap() as u32);
            }
        }
        layout
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CellWork {
    rebuilt: usize,
    requested_layout: usize,
    prepainted: usize,
    repainted: usize,
}

type Counter = Rc<Cell<CellWork>>;

fn record(counter: &Counter, bump: impl FnOnce(&mut CellWork)) {
    let mut value = counter.get();
    bump(&mut value);
    counter.set(value);
}

// Count direct lifecycle callbacks without replacing the actual Div or text
// implementation. These counters do not count visits to retained nodes which
// never enter a callback.
struct CountedCell {
    inner: Div,
    counter: Counter,
}

impl IntoElement for CountedCell {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for CountedCell {
    type RequestLayoutState = <Div as Element>::RequestLayoutState;
    type PrepaintState = <Div as Element>::PrepaintState;

    fn id(&self) -> Option<ElementId> {
        Element::id(&self.inner)
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.inner.source_location()
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        record(&self.counter, |work| work.requested_layout += 1);
        self.inner.request_layout(id, inspector, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        record(&self.counter, |work| work.prepainted += 1);
        self.inner
            .prepaint(id, inspector, bounds, layout, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        record(&self.counter, |work| work.repainted += 1);
        self.inner
            .paint(id, inspector, bounds, layout, prepaint, window, cx);
    }
}

struct GridCell {
    text: SharedString,
    highlighted: bool,
    counter: Counter,
}

impl Render for GridCell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        record(&self.counter, |work| work.rebuilt += 1);
        CountedCell {
            inner: crate::div()
                .flex_none()
                .w(px(30.))
                .h(px(20.))
                .bg(if self.highlighted {
                    crate::blue()
                } else {
                    crate::white()
                })
                .rounded(px(if self.highlighted { 4. } else { 0. }))
                .child(self.text.clone()),
            counter: self.counter.clone(),
        }
    }
}

struct FullGrid {
    cells: Vec<Entity<GridCell>>,
    width: Pixels,
    ink: Hsla,
    font: &'static str,
    font_size: Pixels,
}

impl Render for FullGrid {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        crate::div()
            .flex()
            .flex_wrap()
            .w(self.width)
            .text_color(self.ink)
            .font_family(self.font)
            .text_size(self.font_size)
            .children(self.cells.iter().cloned())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum VisualOp {
    Quad(Quad),
    Glyph(MonochromeSprite),
    StartLayer(Bounds<ScaledPixels>),
    EndLayer,
}

fn visual_operations(scene: &Scene) -> Vec<VisualOp> {
    // Preserve painter order, clipping, glyph atlas identity within this
    // window, and all visual parameters. Ignore the derived numeric batch
    // order and physical Scene/operation identities, not the stream order.
    scene
        .paint_operations
        .views()
        .map(|op| match op {
            PaintOperationRef::Primitive(PrimitiveRef::Quad(quad)) => {
                VisualOp::Quad(Quad { order: 0, ..*quad })
            }
            PaintOperationRef::Primitive(PrimitiveRef::MonochromeSprite(sprite)) => {
                VisualOp::Glyph(MonochromeSprite {
                    order: 0,
                    ..*sprite
                })
            }
            PaintOperationRef::StartLayer(bounds) => VisualOp::StartLayer(*bounds),
            PaintOperationRef::EndLayer => VisualOp::EndLayer,
            _ => panic!("grid emitted an unexpected Scene operation"),
        })
        .collect()
}

fn total(counters: &[Counter]) -> CellWork {
    counters
        .iter()
        .map(|counter| counter.get())
        .fold(CellWork::default(), |mut a, b| {
            a.rebuilt += b.rebuilt;
            a.requested_layout += b.requested_layout;
            a.prepainted += b.prepainted;
            a.repainted += b.repainted;
            a
        })
}

fn draw_grid(window: &mut Window, cx: &mut App, counters: &[Counter]) -> (Vec<VisualOp>, CellWork) {
    for counter in counters {
        counter.set(CellWork::default());
    }
    // Measure committed frames, not the progressive work that can be aborted by
    // wall-clock budget when the test runner is loaded.
    window.last_input_timestamp.set(Instant::now());
    window.with_critical_draw(|window| window.draw(cx).clear());
    assert!(
        !window.draw_was_degraded(),
        "oracle requires a committed candidate"
    );
    (
        visual_operations(window.rendered_frame.scene()),
        total(counters),
    )
}

#[gpui::test]
fn full_grid_incremental_frames_match_forced_full_scene(cx: &mut TestAppContext) {
    let counters = (0..CELL_COUNT)
        .map(|_| Counter::default())
        .collect::<Vec<_>>();
    let mut cells = Vec::new();
    let (root, visual) = cx.add_window_view(|_, cx| {
        cells = counters
            .iter()
            .map(|counter| {
                cx.new(|_| GridCell {
                    text: "abc".into(),
                    highlighted: false,
                    counter: counter.clone(),
                })
            })
            .collect();
        FullGrid {
            cells: cells.clone(),
            width: px(960.),
            ink: crate::black(),
            font: "Oracle Sans",
            font_size: px(10.),
        }
    });
    visual.simulate_resize(size(px(1200.), px(800.)));
    visual.update(|window, cx| {
        window.text_system = Rc::new(WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(
            OracleTextSystem,
        )))));
        window.refresh();
        let (mut previous, _) = draw_grid(window, cx, &counters);
        let counts = |ops: &[VisualOp]| {
            let quads = ops
                .iter()
                .filter(|op| matches!(op, VisualOp::Quad(_)))
                .count();
            let glyphs = ops
                .iter()
                .filter(|op| matches!(op, VisualOp::Glyph(_)))
                .count();
            (quads, glyphs)
        };
        assert_eq!(counts(&previous), (CELL_COUNT, CELL_COUNT * 3));
        for (step, name) in [
            "text",
            "element-style",
            "parent-width",
            "parent-theme",
            "parent-font",
            "remove",
        ]
        .into_iter()
        .enumerate()
        {
            match step {
                0 => cells[TEXT_TARGET].update(cx, |view, cx| {
                    view.text = "xyz".into(); // Same length; checks glyph identity, not just bounds.
                    cx.notify();
                }),
                1 => cells[STYLE_TARGET].update(cx, |view, cx| {
                    view.highlighted = true;
                    cx.notify();
                }),
                _ => root.update(cx, |view, cx| {
                    match step {
                        2 => view.width = px(900.),
                        3 => view.ink = crate::red(),
                        4 => {
                            view.font = "Oracle Alternate";
                            view.font_size = px(12.);
                        }
                        5 => {
                            view.cells.remove(REMOVED);
                        }
                        _ => unreachable!(),
                    }
                    cx.notify();
                }),
            }

            let (retained, incremental) = draw_grid(window, cx, &counters);
            let incremental_layout = window.last_generation_stats.layout;
            let target_work = match step {
                0 => Some(counters[TEXT_TARGET].get()),
                1 => Some(counters[STYLE_TARGET].get()),
                _ => None,
            };
            // refresh() disables view-cache admission/replay; force_full_redraw
            // also makes the presentation reference independent of damage.
            window.refresh();
            window.force_full_redraw.set(true);
            let (full, forced) = draw_grid(window, cx, &counters);
            let full_layout = window.last_generation_stats.layout;
            eprintln!(
                "{name}: incremental {incremental:?}, layout {incremental_layout:?}; \
                 forced {forced:?}, layout {full_layout:?}; total visits and actual \
                 per-cell layout recomputes are not exposed"
            );

            let expected = CELL_COUNT - usize::from(step == 5);
            assert_eq!(
                counts(&full),
                (expected, expected * 3),
                "{name}: fixture incomplete"
            );
            assert_eq!(
                forced,
                CellWork {
                    rebuilt: expected,
                    requested_layout: expected,
                    prepainted: expected,
                    repainted: expected,
                },
                "{name}: reference did not rebuild all mounted cells"
            );
            assert!(
                previous != full,
                "{name}: edit failed to change the reference Scene"
            );
            assert_eq!(retained.len(), full.len(), "{name}: Scene operation count");
            for (index, (candidate, reference)) in retained.iter().zip(&full).enumerate() {
                assert_eq!(candidate, reference, "{name}: Scene operation {index}");
            }
            if let Some(target) = target_work {
                assert!(
                    target.rebuilt > 0 && target.repainted > 0,
                    "{name}: target was skipped"
                );
                assert!(
                    incremental.rebuilt < forced.rebuilt,
                    "{name}: full view rebuild"
                );
                assert!(
                    incremental.requested_layout < forced.requested_layout,
                    "{name}: full layout request"
                );
                assert!(
                    incremental.repainted < forced.repainted,
                    "{name}: full paint"
                );
            }
            previous = full;
        }
    });
}

#[gpui::test]
fn passive_siblings_follow_native_layout_without_rebuilding(cx: &mut TestAppContext) {
    use crate::prelude::*;
    struct Row(usize, Pixels, Counter);
    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            record(&self.2, |work| work.rebuilt += 1);
            crate::div().flex_none().flex().items_center().h(self.1).rounded(px(3.))
                .bg(if self.0 % 2 == 0 { crate::blue() } else { crate::white() })
                .child(crate::div().w(px(38.)).child(format!("{:03}", self.0)))
                .child("native sibling")
        }
    }
    struct Rows(Vec<Entity<Row>>, Pixels, Hsla);
    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            crate::div().w(self.1).flex().flex_col().text_color(self.2)
                .text_size(px(12.)).children(self.0.iter().cloned())
        }
    }
    let counters = [Counter::default()];
    let (root, visual) = cx.add_window_view(|_, cx| {
        Rows((0..128).map(|i| cx.new(|_| Row(i, px(20.), counters[0].clone()))).collect(),
            px(320.), crate::black())
    });
    visual.simulate_resize(size(px(380.), px(194.)));
    visual.update(|window, cx| {
        window.text_system = Rc::new(WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(OracleTextSystem)))));
        window.refresh();
        let (mut previous, _) = draw_grid(window, cx, &counters);
        let first = root.read(cx).0[0].clone();
        // Keep the previous Paint alive while both a visible and a clipped
        // leaf change. Check the GPU-facing streams as well as logical Paint.
        let last = root.read(cx).0[127].clone();
        for step in 1..=32 {
            let old = window.rendered_frame.published_paint();
            for row in [&first, &last] {
                row.update(cx, |row, cx| { row.0 += 1; cx.notify(); });
            }
            let (ops, work) = draw_grid(window, cx, &counters);
            assert_eq!(work.rebuilt, 2);
            assert_eq!(visual_operations(&old.scene), previous);
            assert_ne!(ops, previous);
            let scene = window.rendered_frame.scene();
            assert_eq!(window.last_generation_stats.layout.roots, 0, "patch {step}");
            assert_eq!(scene.len(), old.scene.len());
            for i in 0..scene.len() {
                assert_eq!(old.scene.paint_operations.logical_identity(i),
                    scene.paint_operations.logical_identity(i), "patch {step}, slot {i}");
            }
            previous = ops;
        }
        let retained = window.rendered_frame.published_paint();
        window.refresh();
        window.force_full_redraw.set(true);
        let (full, _) = draw_grid(window, cx, &counters);
        assert_eq!(previous, full);
        let reference = window.rendered_frame.scene();
        assert!(retained.scene.quads.iter().eq(reference.quads.iter()));
        assert!(retained.scene.monochrome_sprites.iter().eq(reference.monochrome_sprites.iter()));
        assert_eq!(retained.scene.prepared_batches.as_slice(), reference.prepared_batches.as_slice());
        for step in 0..6 {
            if step < 2 {
                first.update(cx, |row, cx| { row.1 += px(7.); cx.notify(); });
            } else {
                root.update(cx, |rows, cx| {
                    match step {
                        2 => rows.0.rotate_left(1),
                        3 => rows.1 = px(128.),
                        4 => rows.0.swap(0, 125),
                        _ => rows.2 = crate::red(),
                    }
                    cx.notify();
                });
            }
            let (ops, work) = draw_grid(window, cx, &counters);
            assert_ne!(ops, previous, "mutation {step} must affect the visible scene");
            assert_eq!(work.rebuilt, match step { 0 | 1 => 1, 5 => 128, _ => 0 }, "mutation {step}");
            if step != 0 {
                window.refresh();
                window.force_full_redraw.set(true);
                let (full, forced) = draw_grid(window, cx, &counters);
                assert_eq!(forced.rebuilt, 128);
                assert_eq!(ops, full, "mutation {step} differs from full paint");
            }
            previous = ops;
        }
    });
}

#[gpui::test]
fn regional_notification_keeps_native_sibling_patch_and_consumes_damage(cx: &mut TestAppContext) {
    use crate::prelude::*;
    struct Row(usize, Counter);
    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            record(&self.1, |work| work.rebuilt += 1);
            crate::div().w(px(120.)).h(px(10.)).flex_none()
                .bg(if self.0 % 2 == 0 { crate::red() } else { crate::blue() })
                .child(format!("{:03}", self.0))
        }
    }
    struct Rows(Vec<Entity<Row>>, Rc<Cell<usize>>);
    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.1.set(self.1.get() + 1);
            crate::div().flex().flex_col().children(self.0.iter().cloned())
        }
    }
    let counters = [Counter::default()];
    let builds = Rc::new(Cell::new(0));
    let (root, visual) = cx.add_window_view(|_, cx| {
        Rows((0..128).map(|i| cx.new(|_| Row(i, counters[0].clone()))).collect(), builds.clone())
    });
    visual.simulate_resize(size(px(380.), px(194.)));
    visual.update(|window, cx| {
        window.text_system = Rc::new(WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(OracleTextSystem)))));
        window.refresh();
        let (mut previous, _) = draw_grid(window, cx, &counters);
        let owned = root.read(cx).0[0].clone();
        let hint = Bounds::new(point(px(290.), px(130.)), size(px(9.), px(8.)));
        for step in 0..4 {
            let index = window.rendered_frame.unique_view_position(owned.entity_id()).unwrap();
            let owned_bounds = window.rendered_frame.view_retention_records[index].record
                .as_ref().unwrap().bounds;
            owned.update(cx, |row, _| row.0 += 1);
            window.needs_present.set(false);
            window.notify_interactive_region(owned.entity_id(), owned_bounds, cx);
            window.notify_interactive_region(owned.entity_id(), hint, cx);
            let before = builds.get();
            if step == 3 {
                window.animation_dirty_region.push(hint.scale(window.scale_factor));
                assert!(window.animation_dirty_region.blocks_view_patch());
            }
            let (scene, work) = draw_grid(window, cx, &counters);
            assert_eq!(work.rebuilt, 1, "only the named owner may be rebuilt");
            if step == 3 {
                // The ordinary splice is also allowed to retain the root's
                // render callback. Its root traversal metric is distinct
                // from the transaction that publishes a patch in place.
                assert_ne!(window.last_generation_stats.prepaint_breakdown.root, Duration::ZERO,
                    "external damage must take the ordinary splice/traversal path");
            } else {
                assert_eq!(builds.get(), before, "regional hint must not visit its stable ancestors");
                assert_eq!(window.last_generation_stats.layout.roots, 0,
                    "regional hint must not require ancestor traversal on step {step}");
            }
            assert_ne!(scene, previous);
            assert!(window.render_dirty_region.rects().iter()
                .any(|rect| rect.bounds.contains(&hint.center().scale(window.scale_factor))));
            assert!(window.animation_dirty_region.is_empty());
            previous = scene;
        }
        let retained = window.rendered_frame.published_paint();
        window.refresh();
        window.force_full_redraw.set(true);
        let (full, work) = draw_grid(window, cx, &counters);
        assert_eq!(work.rebuilt, 128);
        assert_eq!(previous, full);
        let reference = window.rendered_frame.scene();
        assert!(retained.scene.quads.iter().eq(reference.quads.iter()));
        assert!(retained.scene.monochrome_sprites.iter().eq(reference.monochrome_sprites.iter()));
    });
}

#[gpui::test]
fn damage_hint_is_not_authority_to_skip_owner_children(cx: &mut TestAppContext) {
    use crate::prelude::*;
    struct Unsplit(bool);
    impl Render for Unsplit {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            crate::div().flex()
                .child(crate::div().w(px(80.)).h(px(40.))
                    .bg(if self.0 { crate::red() } else { crate::blue() }))
                .child(crate::div().w(px(80.)).h(px(40.)).bg(crate::white()))
        }
    }
    let (root, visual) = cx.add_window_view(|_, _| Unsplit(false));
    visual.update(|window, cx| {
        window.refresh();
        let (old, _) = draw_grid(window, cx, &[]);
        root.update(cx, |root, _| root.0 = true);
        // Damage points at the unchanged right child, but the owner changed
        // the left. Skipping by rectangle would leave the old blue Scene.
        let hint = Bounds::new(point(px(126.), px(4.)), size(px(8.), px(8.)));
        window.notify_interactive_region(root.entity_id(), hint, cx);
        let (next, _) = draw_grid(window, cx, &[]);
        assert_ne!(old, next);
        window.refresh();
        window.force_full_redraw.set(true);
        assert_eq!(next, draw_grid(window, cx, &[]).0);
    });
}

#[gpui::test]
fn clipped_column_tracks_membership_wrapping_and_dirty_owners(cx: &mut TestAppContext) {
    use crate::prelude::*;

    struct Row(usize, Pixels, Counter, Option<Entity<usize>>);
    impl Render for Row {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            record(&self.2, |work| work.rebuilt += 1);
            let value = self.3.as_ref().map_or(self.0, |v| *v.read(cx));
            crate::div().flex_none().flex().items_center().h(self.1)
                .bg(if value % 2 == 0 { crate::blue() } else { crate::white() })
                .child(crate::div().w(px(48.)).child(format!("{value:03}")))
                .child(crate::div().flex_1().min_w_0().child("a long line of words that wraps"))
        }
    }
    struct Rows(Vec<Entity<Row>>, f32);
    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            crate::div().flex().flex_col().w(crate::relative(self.1)).children(self.0.iter().cloned())
        }
    }
    struct Root(Entity<Rows>);
    impl Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            crate::div().size_full().overflow_hidden().child(self.0.clone())
        }
    }
    let counters = [Counter::default()];
    let row = |i| Row(i, px(18.), counters[0].clone(), None);
    let (root, visual) = cx.add_window_view(|_, cx| {
        Root(cx.new(|cx| Rows((0..96).map(|i| cx.new(|_| row(i))).collect(), 1.)))
    });
    // This oracle exercises the native clipped-column path, which is only certified at 1x.
    visual.simulate_scale_factor_change(1.);
    visual.simulate_resize(size(px(380.), px(194.)));
    visual.update(|window, cx| {
        window.text_system = Rc::new(WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(OracleTextSystem)))));
        window.refresh();
        let (mut previous, _) = draw_grid(window, cx, &counters);
        let rows = root.read(cx).0.clone();
        let first = rows.read(cx).0[0].clone();
        let changed = rows.read(cx).0[2].clone();
        let stable = rows.read(cx).0[3].clone();
        let previous_rebuild = |owner| {
            let slot = window.rendered_frame.unique_view_position(owner).unwrap();
            Rc::downgrade(window.rendered_frame.view_retention_records[slot].record
                .as_ref().unwrap().rebuild.as_ref().unwrap())
        };
        let retired_rebuild = previous_rebuild(first.entity_id());
        let changed_rebuild = previous_rebuild(changed.entity_id());
        let stable_rebuild = previous_rebuild(stable.entity_id());
        let value = cx.new(|_| 130usize);
        let added = cx.new(|_| Row(99, px(24.), counters[0].clone(), Some(value.clone())));
        for (step, expected) in [1, 1, 1, 1, 1, 0, 1, 0, 0].into_iter().enumerate() {
            let old = window.rendered_frame.published_paint();
            match step {
                0 => {
                    changed.update(cx, |row, cx| { row.0 += 1; cx.notify(); });
                    rows.update(cx, |rows, cx| { rows.0.remove(0); rows.1 = 0.28; cx.notify(); });
                }
                1 => {
                    first.update(cx, |r, _| { r.0 = 125; r.1 = px(35.); });
                    rows.update(cx, |rows, cx| { rows.0.insert(2, first.clone()); cx.notify(); });
                }
                2 => rows.update(cx, |rows, cx| { rows.0[1] = added.clone(); cx.notify(); }),
                3 => added.update(cx, |r, cx| { r.1 = px(25.); cx.notify(); }),
                4 => value.update(cx, |v, cx| { *v += 1; cx.notify(); }),
                5 => rows.update(cx, |rows, cx| { rows.0.swap(0, 90); cx.notify(); }),
                6 => first.update(cx, |r, cx| { r.1 = px(18.); cx.notify(); }),
                7 => rows.update(cx, |rows, cx| { rows.1 = 0.96; cx.notify(); }),
                _ => rows.update(cx, |rows, cx| { rows.0.rotate_left(1); rows.1 = 0.28; cx.notify(); }),
            }
            let (ops, work) = draw_grid(window, cx, &counters);
            assert_eq!(visual_operations(&old.scene), previous);
            assert_eq!(work.rebuilt, expected, "step {step}");
            assert!(window.active_column.is_some(), "full traversal on step {step}");
            assert!(retired_rebuild.upgrade().is_none(), "removed row kept its old draw payload");
            assert!(changed_rebuild.upgrade().is_none(), "updated row kept its original draw payload");
            assert!(stable_rebuild.upgrade().is_some(), "unaffected row lost its draw payload");
            assert_ne!(ops, previous, "no visible change on step {step}");
            previous = ops;
        }
        let retained = window.rendered_frame.published_paint();
        window.refresh();
        window.force_full_redraw.set(true);
        let (full, forced) = draw_grid(window, cx, &counters);
        assert_eq!(forced.rebuilt, 96);
        assert_eq!(previous, full);
        let reference = window.rendered_frame.scene();
        assert!(retained.scene.quads.iter().eq(reference.quads.iter()));
        assert!(retained.scene.monochrome_sprites.iter().eq(reference.monochrome_sprites.iter()));
        assert_eq!(retained.scene.prepared_batches.as_slice(), reference.prepared_batches.as_slice());
    });
    visual.simulate_scale_factor_change(2.);
    visual.update(|window, cx| {
        let rows = root.read(cx).0.clone();
        rows.update(cx, |rows, cx| { rows.0.swap(0, 1); cx.notify(); });
        let (scaled, _) = draw_grid(window, cx, &counters);
        assert!(window.active_column.is_none(), "unexpected 2x column admission");
        window.refresh();
        window.force_full_redraw.set(true);
        assert_eq!(scaled, draw_grid(window, cx, &counters).0);
    });
}

struct SiblingInteraction {
    serial: usize,
    focus: FocusHandle,
    clicks: Rc<RefCell<Vec<usize>>>,
    tall: bool,
}

impl Render for SiblingInteraction {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        use crate::prelude::*;
        let serial = self.serial;
        let clicks = self.clicks.clone();
        crate::div()
            .id(("native-sibling", serial))
            .debug_selector(move || format!("native-sibling-{serial}"))
            .when(serial == 4, |row| row.track_focus(&self.focus))
            .w(px(222.))
            .h(px(if self.tall { 33. } else { 17. }))
            .flex_none()
            .bg(crate::rgb(if self.tall { 0x364d63 } else { 0x233549 }))
            .on_click(move |_, _, _| clicks.borrow_mut().push(serial))
    }
}

struct SiblingInteractionParent(Vec<Entity<SiblingInteraction>>);

impl Render for SiblingInteractionParent {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        use crate::prelude::*;
        crate::div().flex().flex_col().children(self.0.iter().cloned())
    }
}

#[gpui::test]
fn sibling_replacement_reorder_and_geometry_keep_exact_focus_and_hit_targets(cx: &mut TestAppContext) {
    let clicks = Rc::new(RefCell::new(Vec::new()));
    let (view, visual) = cx.add_window_view(|_, cx| {
        SiblingInteractionParent((0..1024).map(|serial| {
            cx.new(|cx| SiblingInteraction { serial, focus: cx.focus_handle(), clicks: clicks.clone(), tall: false })
        }).collect())
    });
    visual.simulate_resize(size(px(1100.), px(760.)));
    let draw = |window: &mut Window, cx: &mut App| {
        window.last_input_timestamp.set(Instant::now());
        window.with_critical_draw(|window| window.draw(cx).clear());
        assert!(!window.draw_was_degraded());
        visual_operations(window.rendered_frame.scene())
    };
    let focus = view.read_with(visual, |view, cx| view.0[4].read(cx).focus.clone());
    visual.update(|window, cx| {
        focus.focus(window, cx);
        draw(window, cx);
        assert!(focus.is_focused(window));
    });
    let stable_before = visual.debug_bounds("native-sibling-4").unwrap();
    let replaced_before = visual.debug_bounds("native-sibling-1").unwrap();
    let swapped_before = visual.debug_bounds("native-sibling-8").unwrap();

    let original = view.update(visual, |view, cx| {
        let old = std::mem::replace(&mut view.0[1], cx.new(|cx| SiblingInteraction {
            serial: 2048, focus: cx.focus_handle(), clicks: clicks.clone(), tall: false
        }));
        view.0.swap(8, 10);
        cx.notify();
        old
    });
    let compare_frame = |visual: &mut crate::VisualTestContext| {
        visual.update(|window, cx| {
            let retained = draw(window, cx);
            assert!(focus.is_focused(window));
            window.refresh();
            window.force_full_redraw.set(true);
            assert_eq!(retained, draw(window, cx));
        });
    };
    compare_frame(visual);
    assert_eq!(visual.debug_bounds("native-sibling-4"), Some(stable_before));
    assert_eq!(visual.debug_bounds("native-sibling-2048"), Some(replaced_before));
    visual.simulate_click(replaced_before.center(), Modifiers::default());
    assert_eq!(clicks.borrow_mut().pop(), Some(2048));
    assert_eq!(visual.debug_bounds("native-sibling-10"), Some(swapped_before));
    visual.simulate_click(swapped_before.center(), Modifiers::default());
    assert_eq!(clicks.borrow_mut().pop(), Some(10));

    view.update(&mut visual.clone(), |view, cx| {
        view.0.remove(1);
        cx.notify();
    });
    compare_frame(visual);
    assert_ne!(visual.debug_bounds("native-sibling-4"), Some(stable_before));
    visual.simulate_click(replaced_before.center(), Modifiers::default());
    assert_eq!(clicks.borrow_mut().pop(), Some(2));

    view.update(&mut visual.clone(), |view, cx| {
        view.0.insert(1, original);
        cx.notify();
    });
    let first = view.read_with(visual, |view, _| view.0[0].clone());
    first.update(visual, |row, cx| { row.tall = true; cx.notify(); });
    compare_frame(visual);
    let stable_after = visual.debug_bounds("native-sibling-4").unwrap();
    assert_eq!(stable_after.origin.y, stable_before.origin.y + px(16.));
    visual.simulate_click(stable_after.center(), Modifiers::default());
    assert_eq!(clicks.borrow_mut().pop(), Some(4));
    let reinserted = visual.debug_bounds("native-sibling-1").unwrap();
    visual.simulate_click(reinserted.center(), Modifiers::default());
    assert_eq!(clicks.borrow_mut().pop(), Some(1));
    assert!(clicks.borrow().is_empty());
}


#[derive(Clone)]
struct SiblingTextInput(Rc<RefCell<String>>);

impl crate::InputHandler for SiblingTextInput {
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut App) -> Option<crate::Utf16Selection> { None }

    fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> { None }

    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut App) -> Option<String> { None }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, _: &mut App) {
        self.0.borrow_mut().push_str(text);
    }

    fn replace_and_mark_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: Option<Range<usize>>, _: &mut Window, _: &mut App) {
        self.0.borrow_mut().push_str(text);
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut App) {}

    fn bounds_for_range(&mut self, _: Range<usize>, _: &mut Window, _: &mut App) -> Option<Bounds<Pixels>> { None }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut App) -> Option<usize> { None }
}

struct BatchedLeaf {
    serial: usize,
    changed: bool,
    selection: Option<(FocusHandle, SiblingTextInput)>,
    clicks: Rc<RefCell<Vec<usize>>>,
}

impl Render for BatchedLeaf {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        use crate::prelude::*;
        let serial = self.serial;
        let clicks = self.clicks.clone();
        crate::div()
            .id(("batch-leaf", serial))
            .debug_selector(move || format!("batch-leaf-{serial}"))
            .flex_none()
            .h(px(18.))
            .w(px(210.))
            .bg(crate::rgb(if self.changed { 0x365799 } else { 0x1a344d }))
            .on_click(move |_, _, _| clicks.borrow_mut().push(serial))
            .when_some(self.selection.clone(), |row, (focus, input)| {
                row.track_focus(&focus)
                    .child(crate::canvas(|_, _, _| (), move |_, (), window, cx| {
                        window.set_input_handler(&focus, input, cx);
                    }).absolute().inset_0())
            })
    }
}

struct BatchedLeafParent(Vec<Entity<BatchedLeaf>>);

impl Render for BatchedLeafParent {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        use crate::prelude::*;
        crate::div().flex().flex_col()
            .children(self.0.iter().cloned())
    }
}

// The window root is rendered directly. Put the list below it, as the stress
// lab does, so an entity boundary can retain and splice the list's children.
struct BatchedLeafRoot(Entity<BatchedLeafParent>);

impl Render for BatchedLeafRoot {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        use crate::prelude::*;
        crate::div().h(px(190.)).w(px(220.)).overflow_hidden().child(self.0.clone())
    }
}

#[gpui::test]
fn batched_prepaint_leaf_replay_preserves_clip_focus_and_ime(cx: &mut TestAppContext) {
    let edits = SiblingTextInput(Rc::new(RefCell::new(String::new())));
    let clicks = Rc::new(RefCell::new(Vec::new()));
    let (parent, visual) = cx.add_window_view(|_, cx| {
        BatchedLeafRoot(cx.new(|cx| {
            BatchedLeafParent((0..1024).map(|serial| cx.new(|cx| BatchedLeaf {
                serial, changed: false, clicks: clicks.clone(),
                selection: (serial == 5).then(|| (cx.focus_handle(), edits.clone())),
            })).collect())
        }))
    });
    visual.simulate_resize(size(px(900.), px(650.)));
    let (focus, dirty) = parent.read_with(visual, |root, cx| {
        let view = root.0.read(cx);
        let focus = view.0[5].read(cx).selection.as_ref().unwrap().0.clone();
        (focus, [1, 7, 300, 940].map(|n| view.0[n].clone()))
    });
    let draw = |window: &mut Window, cx: &mut App| {
        window.last_input_timestamp.set(Instant::now());
        window.with_critical_draw(|window| window.draw(cx).clear());
        assert!(!window.draw_was_degraded());
        visual_operations(window.rendered_frame.scene())
    };
    let previous = visual.update(|window, cx| {
        focus.focus(window, cx);
        window.activate_window();
        draw(window, cx)
    });
    let visible = visual.debug_bounds("batch-leaf-5").unwrap();
    let clipped = visual.debug_bounds("batch-leaf-12").unwrap();
    super::super::view_splice::take_batched_leaves();
    for leaf in &dirty {
        leaf.update(visual, |leaf, cx| { leaf.changed = true; cx.notify(); });
    }
    visual.update(|window, cx| {
        let retained = draw(window, cx);
        assert!(super::super::view_splice::take_batched_leaves() >= 1000,
            "fixture must actually exercise the batched clean range, not a full fallback");
        assert_ne!(retained, previous, "visible same-size mutation must repaint");
        assert!(focus.is_focused(window));
        retained
    });
    let ime = |visual: &mut crate::VisualTestContext, text: &str, marked: bool| {
        use crate::PlatformWindow;
        let mut platform = visual.test_window(visual.window_handle());
        let mut handler = platform.take_input_handler().expect("focused descendant IME handler");
        if marked {
            handler.replace_and_mark_text_in_range(None, text, Some(0..text.encode_utf16().count()));
        } else {
            handler.replace_text_in_range(None, text);
        }
        platform.set_input_handler(handler);
    };
    ime(visual, "中🙂", true);
    assert_eq!(edits.0.borrow().as_str(), "中🙂");
    visual.simulate_click(visible.center(), Modifiers::default());
    visual.simulate_click(clipped.center(), Modifiers::default());
    assert_eq!(clicks.borrow().as_slice(), &[5]);

    visual.update(|window, cx| {
        let retained = draw(window, cx);
        window.refresh();
        window.force_full_redraw.set(true);
        assert_eq!(retained, draw(window, cx));
        assert!(focus.is_focused(window));
    });
    ime(visual, "文", false);
    assert_eq!(edits.0.borrow().as_str(), "中🙂文");
}


#[gpui::test]
fn shared_sibling_context_requires_exact_clip_offsets_and_text_inheritance(cx: &mut TestAppContext) {
    struct ContextProbe(Rc<Cell<bool>>);
    impl Render for ContextProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let ran = self.0.clone();
            crate::canvas(move |_, window, _| {
                let a = window.shared_view_context();
                assert!(Rc::ptr_eq(&a, &window.shared_view_context()));
                assert_eq!(a.as_ref(), &window.current_retained_paint_context());

                let mask = crate::ContentMask::new(Bounds::new(point(px(3.), px(4.)), size(px(14.), px(18.))));
                window.with_content_mask(Some(mask), |window| {
                    let b = window.shared_view_context();
                    assert!(!Rc::ptr_eq(&a, &b));
                    assert_ne!(a.content_mask, b.content_mask);
                    assert!(Rc::ptr_eq(&b, &window.shared_view_context()));
                });
                window.with_element_offset(point(px(0.), px(5.)), |window| {
                    let shifted = window.shared_view_context();
                    assert_ne!(a.element_offset, shifted.element_offset);
                    assert_eq!(shifted.as_ref(), &window.current_retained_paint_context());
                });
                let refined = crate::TextStyleRefinement {
                    color: Some(crate::rgb(0xa0ddff).into()),
                    ..Default::default()
                };
                window.with_text_style(Some(refined), |window| {
                    let b = window.shared_view_context();
                    assert_ne!(a.text_style, b.text_style);
                    assert!(Rc::ptr_eq(&b, &window.shared_view_context()));
                });
                window.with_element_opacity(Some(0.75), |window| {
                    assert_ne!(a.opacity, window.shared_view_context().opacity);
                });
                assert_eq!(a.as_ref(), window.shared_view_context().as_ref());
                ran.set(true);
            }, |_, (), _, _| ()).size_full()
        }
    }
    let ran = Rc::new(Cell::new(false));
    let (_, visual) = cx.add_window_view(|_, _| ContextProbe(ran.clone()));
    visual.simulate_resize(size(px(610.), px(440.)));
    visual.update(|window, cx| window.with_critical_draw(|window| window.draw(cx).clear()));
    assert!(ran.get(), "inherited contexts checked during real prepaint");
}


// A centered disclosure moves its existing descendants by fractions of a
// device pixel. Even when the rounded root bounds do not change, a child
// edge or glyph can cross a rounding threshold. Retention must be identical
// to rebuilding at every intermediate sample, including the reverse motion.
#[gpui::test]
fn fractional_vertical_disclosure_matches_full_scene(cx: &mut TestAppContext) {
    use crate::{div, relative};
    struct FractionalLeaf;
    impl Render for FractionalLeaf {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().relative().w(px(180.)).h(px(75.)).flex_none()
                .bg(crate::rgb(0xe7e9ed))
                .child(
                    div().absolute().left(px(12.)).top(px(3.3))
                        .w(px(90.)).h(px(12.4)).bg(crate::rgb(0x1565ff)),
                )
                .child(
                    div().absolute().left(px(14.)).top(px(20.3))
                        .size(px(38.4)).rounded(px(7.)).overflow_hidden()
                        .bg(crate::rgb(0xff8800))
                        .child(div().size_full().bg(crate::rgb(0x22aa66))),
                )
                .child(
                    div().absolute().left(px(64.)).top(px(23.3))
                        .text_size(px(13.5)).line_height(relative(1.3))
                        .child("GPUI layout"),
                )
        }
    }

    struct Disclosure {
        leaf: Entity<FractionalLeaf>,
        reveal: f32,
        clip: bool,
    }
    impl Render for Disclosure {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().flex().items_center().justify_center()
                .child(
                    div().w(px(220.)).h(px(174. + self.reveal))
                        .flex().flex_col().bg(crate::white())
                        .border_1().border_color(crate::black())
                        .rounded(px(12.)).pt(px(6.)).px(px(18.))
                        .when(self.clip, |panel| panel.overflow_hidden())
                        .child(div().h(px(19.3)).flex_none())
                        .child(div().h(px(self.reveal)).flex_none().overflow_hidden())
                        .child(self.leaf.clone())
                        .child(div().flex_1().min_h(px(0.)))
                        .child(div().h(px(24.4)).flex_none().bg(crate::rgb(0xebedf0))),
                )
        }
    }

    let (root, visual) = cx.add_window_view(|_, cx| Disclosure {
        leaf: cx.new(|_| FractionalLeaf),
        reveal: 0.,
        clip: false,
    });
    visual.simulate_resize(size(px(540.), px(360.)));
    for scale in [1., 1.25, 1.5, 2.] {
        visual.simulate_scale_factor_change(scale);
        visual.update(|window, cx| {
            window.text_system = Rc::new(WindowTextSystem::new(Arc::new(TextSystem::new(
                Arc::new(OracleTextSystem),
            ))));
            for clip in [false, true] {
                root.update(cx, |view, cx| {
                    view.clip = clip;
                    view.reveal = 0.;
                    cx.notify();
                });
                let _ = draw_grid(window, cx, &[]);
                for step in (0..=32).chain((0..32).rev()) {
                    root.update(cx, |view, cx| {
                        view.reveal = step as f32 * 0.25;
                        cx.notify();
                    });
                    let (retained, _) = draw_grid(window, cx, &[]);
                    window.refresh();
                    window.force_full_redraw.set(true);
                    let (full, _) = draw_grid(window, cx, &[]);
                    assert_eq!(retained, full, "scale={scale} clip={clip} step={step}");
                }
            }
        });
    }
}
