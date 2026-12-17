use super::state::{DownloadPageState, DownloadTab};
use crate::ui::{
    components::{
        button::command,
        input::{Input, InputEvent, InputSize, InputState},
        slider::Slider,
    },
    state::theme::ThemeState,
    theme::ThemeColors,
};
use gpui::prelude::FluentBuilder as _;
use gpui::*;

pub(super) const TRIGGER_WIDTH: f32 = 154.;
pub(super) const CAPSULE_HEIGHT: f32 = 36.;
pub(super) const FOOTER_INSET: f32 = 13.;
const POPUP_WIDTH: f32 = 348.;
const POPUP_GAP: f32 = 8.;

#[derive(Clone, Copy)]
struct Jump {
    tab: DownloadTab,
    page: usize,
    count: usize,
    known: bool,
    go_to: fn(usize, &mut App),
}

pub(crate) struct PageJumpView {
    input: Entity<InputState>,
    pub(super) trigger_focus: FocusHandle,
    jump: Option<Jump>,
    _events: Subscription,
}

impl PageJumpView {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let events = cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => this.submit(cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        Self {
            input,
            trigger_focus: cx.focus_handle(),
            jump: None,
            _events: events,
        }
    }

    pub(super) fn toggle(
        &mut self,
        tab: DownloadTab,
        page: usize,
        count: usize,
        known: bool,
        go_to: fn(usize, &mut App),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.close(cx) {
            window.focus(&self.trigger_focus, cx);
            return;
        }
        self.jump = Some(Jump {
            tab,
            page,
            count,
            known,
            go_to,
        });
        self.input
            .update(cx, |input, cx| input.set_text((page + 1).to_string(), cx));
        window.focus(&self.input.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.jump.take().is_none() {
            return false;
        }
        cx.notify();
        true
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(jump) = self.jump else { return };
        // A resize fetch may be updating the catalog while the popover is open.
        // Do not dispatch a jump against a now-invalid result set or bound.
        let state = cx.global::<DownloadPageState>();
        if state.tab != jump.tab {
            self.close(cx);
            return;
        }
        let (current_page, count) = if jump.tab == DownloadTab::ResourcePack {
            if (state.curseforge_results_loading && state.curseforge_pending_page_index.is_none())
                || state.curseforge_mod_page_open
                || state.curseforge_search_commit_task.is_some()
                || state.curseforge_invalidate_task.is_some()
            {
                return;
            }
            let page = super::curseforge::current_page(state);
            (page.index, page.count())
        } else {
            (jump.page, jump.count)
        };
        if let Some(target) = parse_jump(&self.input.read(cx).value(), count) {
            self.close(cx);
            if target != current_page {
                (jump.go_to)(target, cx);
            }
        }
    }
}

pub(super) fn dismiss(window: &mut Window, cx: &mut App) -> bool {
    let Some(view) = cx.global::<DownloadPageState>().page_jump.clone() else {
        return false;
    };
    view.update(cx, |this, cx| {
        let closed = this.close(cx);
        if closed {
            window.focus(&this.trigger_focus, cx);
        }
        closed
    })
}

pub(super) fn reset(cx: &mut App) {
    if let Some(view) = cx.global::<DownloadPageState>().page_jump.clone() {
        view.update(cx, |this, cx| {
            this.close(cx);
        });
    }
}

impl Render for PageJumpView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = div().absolute().size(px(0.));
        let Some(jump) = self.jump else { return shell };
        if cx.global::<DownloadPageState>().tab != jump.tab {
            return shell;
        }
        let viewport = window.viewport_size();
        let width = px(POPUP_WIDTH).min((viewport.width - px(16.)).max(px(1.)));
        let x = viewport.width / 2.;
        let capsule_top = viewport.height - px(CAPSULE_HEIGHT + FOOTER_INSET + 1.);
        let trigger_bounds = Bounds {
            origin: point(x - px(TRIGGER_WIDTH / 2.), capsule_top),
            size: size(px(TRIGGER_WIDTH), px(CAPSULE_HEIGHT)),
        };
        let c = cx
            .global::<ThemeState>()
            .colors(window.animation_time())
            .system_actions();
        let value = self.input.read(cx).value();
        let target = parse_jump(&value, jump.count);
        let invalid = !value.trim().is_empty() && target.is_none();
        let preview = target.unwrap_or(jump.page);
        let hint = if invalid {
            t!(
                "DownloadPage.pager_invalid",
                total = &jump.count.to_string()
            )
        } else if !jump.known {
            t!("DownloadPage.pager_unknown")
        } else {
            t!("DownloadPage.pager_hint")
        };
        let input = self.input.clone();
        let mut panel = v_stack()
            .id("catalog-page-popover")
            .w(width)
            .occlude()
            .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                // The trigger toggles itself; don't dismiss on its mouse-down
                // only to open it again on mouse-up.
                if !trigger_bounds.contains(&event.position) {
                    this.close(cx);
                }
            }));
        let mut surface = v_stack()
            .w_full()
            .p(px(18.))
            .gap(px(12.))
            .rounded(px(16.))
            .bg(c.paper)
            .border_1()
            .border_color(c.border)
            .shadow(vec![BoxShadow {
                color: hsla(0., 0., 0., 0.20),
                blur_radius: px(32.),
                spread_radius: px(-7.),
                offset: point(px(0.), px(9.)),
            }])
            .child(
                h_stack()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.text_primary)
                            .child(t!("DownloadPage.pager_title")),
                    )
                    .child(
                        Input::new(&input)
                            .with_size(InputSize::Small)
                            .w(px(70.))
                            .cleanable(false),
                    )
                    .child(
                        command(&c, "catalog-page-go", true)
                            .h(px(29.))
                            .text_size(px(12.))
                            .when(target.is_none(), |button| {
                                button.opacity(0.45).cursor_default()
                            })
                            .child(t!("DownloadPage.pager_go"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.input.read(cx).value().trim().is_empty() {
                                    window.focus(&this.input.read(cx).focus_handle(cx), cx);
                                }
                                this.submit(cx);
                                if this.jump.is_none() {
                                    window.focus(&this.trigger_focus, cx);
                                }
                            })),
                    ),
            );
        if jump.known {
            let draft_input = input.clone();
            let popover = cx.weak_entity();
            let last = jump.count;
            surface = surface.child(
                v_stack()
                    .w_full()
                    .gap(px(3.))
                    .child(
                        Slider::new(
                            "catalog-page-scrubber",
                            &c,
                            1.,
                            last as f32,
                            (preview + 1) as f32,
                            move |value, cx| {
                                let next = (value.round() as usize).clamp(1, last);
                                let text = next.to_string();
                                if draft_input.read(cx).value().as_ref() != text.as_str() {
                                    draft_input.update(cx, |input, cx| input.set_text(text, cx));
                                    let _ = popover.update(cx, |_, cx| cx.notify());
                                }
                            },
                        )
                        .width((width - px(38.)).max(px(1.))),
                    )
                    .child(
                        h_stack()
                            .justify_between()
                            .px(px(9.))
                            .text_size(px(12.))
                            .text_color(c.text_secondary)
                            .child(t!("DownloadPage.pager_number", page = "1"))
                            .child(t!("DownloadPage.pager_number", page = &last.to_string())),
                    ),
            );
        }
        surface = surface.child(
            div()
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(if invalid { c.danger } else { c.text_secondary })
                .child(hint),
        );
        panel = panel
            .child(surface)
            .child(center().w_full().child(pointer(c)));
        shell.child(deferred(
            anchored()
                .snap_to_window_with_margin(px(8.))
                .anchor(Corner::BottomLeft)
                .position(point(x - width / 2., capsule_top - px(POPUP_GAP)))
                .child(panel),
        ))
    }
}

fn pointer(c: ThemeColors) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            for (inset, fill) in [(0., c.border), (1., c.paper)] {
                let mut path = PathBuilder::fill();
                path.move_to(point(bounds.left() + px(inset), bounds.top() - px(1.)));
                path.line_to(point(bounds.right() - px(inset), bounds.top() - px(1.)));
                path.line_to(point(
                    bounds.left() + bounds.size.width / 2.,
                    bounds.bottom() - px(inset),
                ));
                path.close();
                if let Ok(path) = path.build() {
                    window.paint_path(path, fill);
                }
            }
        },
    )
    .w(px(18.))
    .h(px(7.))
}

fn parse_jump(input: &str, count: usize) -> Option<usize> {
    let page = input.trim().parse::<usize>().ok()?;
    (count > 1 && (1..=count).contains(&page)).then(|| page - 1)
}

#[cfg(test)]
mod tests {
    use super::parse_jump;

    #[test]
    fn jump_requires_a_valid_page_number() {
        assert_eq!(parse_jump(" 3 ", 9), Some(2));
        assert_eq!(parse_jump("1", 9), Some(0));
        assert_eq!(parse_jump("9", 9), Some(8));
        for invalid in ["", "80", "0", "-1", "999999999999999999999999", "abc"] {
            assert_eq!(parse_jump(invalid, 9), None);
        }
        assert_eq!(parse_jump("1", 1), None);
    }
}
