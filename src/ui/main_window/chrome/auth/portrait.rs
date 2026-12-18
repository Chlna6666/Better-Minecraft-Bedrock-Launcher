use gpui::*;
use std::path::PathBuf;

#[derive(IntoElement)]
pub(super) struct Portrait {
    pub(super) path: Option<PathBuf>,
    pub(super) color: Hsla,
    pub(super) size: Pixels,
}

impl RenderOnce for Portrait {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let edge = self.size;
        let radius = if edge <= px(27.) { edge / 2. } else { px(7.) };
        let frame = div()
            .size(edge)
            .flex_none()
            .rounded(radius)
            .overflow_hidden();
        // Choose exactly one visual, even for translucent images and hover opacity.
        let image = self.path.and_then(|path| {
            let request = cx.image_render_request(
                path.into(),
                size(edge, edge),
                window.scale_factor(),
                ObjectFit::Cover,
            )?;
            window.use_asset::<SizedImageLoader>(&request, cx)?.ok()
        });

        if let Some(image) = image {
            frame.child(
                img(image)
                    .debug_selector(|| "account-portrait-ready".into())
                    .size_full()
                    .rounded(radius)
                    .object_fit(ObjectFit::Cover),
            )
        } else {
            frame
                .bg(self.color.opacity(0.08))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .debug_selector(|| "account-portrait-placeholder".into())
                        .path(lucide_gpui::icon!(user_round))
                        .size(edge * 0.6)
                        .text_color(self.color),
                )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct AvatarProbe(Option<PathBuf>);

    impl Render for AvatarProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("avatar-probe-target")
                .size(px(36.))
                .group("avatar-probe")
                .child(
                    div()
                        .group_hover("avatar-probe", |style| style.opacity(0.82))
                        .child(Portrait {
                            path: self.0.clone(),
                            color: black(),
                            size: px(27.),
                        }),
                )
        }
    }

    #[gpui::test]
    fn placeholder_and_ready_portrait_remain_exclusive_on_hover(cx: &mut TestAppContext) {
        let (probe, visual) = cx.add_window_view(|_, _| AvatarProbe(None));
        let assert_ready = |visual: &mut VisualTestContext, ready: bool| {
            assert_eq!(
                visual.debug_bounds("account-portrait-ready").is_some(),
                ready
            );
            assert_eq!(
                visual
                    .debug_bounds("account-portrait-placeholder")
                    .is_some(),
                !ready
            );
        };
        assert_ready(visual, false);
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/icons/32x32.png");
        assert!(
            path.is_file(),
            "the offline avatar fixture must be available"
        );
        probe.update(visual, |probe, cx| {
            probe.0 = Some(path.clone());
            cx.notify();
        });
        visual.run_until_parked();
        assert_ready(visual, true);
        for point in [
            point(px(10.), px(10.)),
            point(px(100.), px(100.)),
            point(px(8.), px(8.)),
        ] {
            visual.simulate_mouse_move(point, None, Modifiers::default());
            assert_ready(visual, true);
        }
        probe.update(visual, |probe, cx| {
            probe.0 = Some(path.with_file_name("missing-avatar-regression-fixture.png"));
            cx.notify();
        });
        visual.run_until_parked();
        assert_ready(visual, false);
    }
}
