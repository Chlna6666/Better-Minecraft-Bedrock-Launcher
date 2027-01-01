use gpui::{
    Context, Easing, IntoElement, Render, SvgLabels, SvgStep, TestAppContext, Window, div, point,
    prelude::*, px, rgb, size,
};
use std::time::{Duration, Instant};

struct Fixture {
    start: Option<Instant>,
}
impl Render for Fixture {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self
            .start
            .map(|start| (cx.background_executor().now() - start).as_secs_f32() / 0.120)
            .unwrap_or(0.)
            .clamp(0., 1.);
        div()
            .id("page")
            .size_full()
            .bg(rgb(0xf1f4f8))
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(20.))
                    .text_color(rgb(0x142039))
                    .child("GPUI visual fixture"),
            )
            .child(
                div()
                    .id("card")
                    .bg(rgb(0xffffff))
                    .rounded(px(8.))
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("toggle")
                            .debug_selector(|| "toggle".into())
                            .w(px(180.))
                            .h(px(36.))
                            .bg(rgb(0x315b9c))
                            .text_color(rgb(0xffffff))
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .px(px(8.))
                            .child(if self.start.is_some() {
                                "Clicked <&>"
                            } else {
                                "Click <&>"
                            })
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.start = Some(cx.background_executor().now());
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("track")
                            .w(px(166.))
                            .h(px(10.))
                            .overflow_hidden()
                            .rounded(px(4.))
                            .bg(rgb(0xe5eaf2))
                            .child(
                                div()
                                    .id("progress")
                                    .flex_none()
                                    .w(px(18. + 164. * Easing::OutCubic.sample(t)))
                                    .h(px(10.))
                                    .bg(rgb(0x26a17b)),
                            ),
                    ),
            )
    }
}
fn main() {
    let stage = std::env::args().nth(1).unwrap_or_else(|| "before".into());
    if !matches!(
        stage.as_str(),
        "before" | "clicked" | "mid" | "end" | "redacted"
    ) {
        eprintln!("usage: gpui-svg-fixture [before|clicked|mid|end|redacted]");
        std::process::exit(2);
    }
    let mut app = TestAppContext::single();
    let (_, cx) = app.add_window_view(|_, _| Fixture { start: None });
    cx.simulate_resize(size(px(360.), px(176.)));
    cx.run_until_parked();
    let first = cx.snapshot_svg(SvgLabels::FixtureText);
    assert!(first.contains("Click &lt;&amp;&gt;") && first.contains("data-id=\"track\""));
    let b = cx
        .debug_bounds("toggle")
        .expect("button has committed hit geometry");
    use SvgStep::{Advance, Click, Frame, Move};
    let frame = Duration::from_millis(60);
    let mut frames = std::collections::BTreeMap::new();
    cx.replay_svg(
        SvgLabels::FixtureText,
        &[
            Click(point(px(340.), px(164.))),
            Frame("outside"),
            Move(b.center()),
            Click(b.center()),
            Frame("clicked"),
            Advance(frame),
            Frame("mid"),
            Advance(frame),
            Frame("end"),
        ],
        |name, elapsed, svg| {
            frames.insert(name, (elapsed, svg));
        },
    );
    assert_eq!(
        first, frames["outside"].1,
        "outside click must not activate"
    );
    assert!(frames["clicked"].1.contains("Clicked &lt;&amp;&gt;"));
    assert_eq!(frames["mid"].0, frame);
    assert_eq!(frames["end"].0, frame * 2);
    assert!(frames["clicked"].1 != frames["mid"].1 && frames["mid"].1 != frames["end"].1);
    let hidden = cx.snapshot_svg(SvgLabels::Redacted);
    assert!(!hidden.contains("Clicked") && !hidden.contains("data-id="));
    print!(
        "{}",
        match stage.as_str() {
            "before" => first,
            "redacted" => hidden,
            other => frames.remove(other).unwrap().1,
        }
    );
}
