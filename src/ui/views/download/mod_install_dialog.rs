//! The same installation surface for the two mod sources and the isolated
//! gallery. The caller owns selections, loading, errors and the install action.
use crate::ui::{
    animation::fade_tab_content,
    components::{
        button::secondary_button, dialog, icon::themed_icon, modal::DismissHandle,
        scroll::Scrollbar,
    },
    theme::ThemeColors,
};
use gpui::*;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(crate) struct Layout {
    viewport: Size<Pixels>,
    inset: Pixels,
    width: Pixels,
    pub(crate) field: Pixels,
}

impl Layout {
    pub(crate) fn new(viewport: Size<Pixels>) -> Self {
        let inset = px(if viewport.width <= px(580.) { 16. } else { 24. });
        let width = (viewport.width * 0.94).min(px(500.));
        let inside = (width - inset * 2. - px(28.)).max(px(1.));
        Self {
            viewport,
            width,
            inset,
            field: (inside * 0.66).min(px(278.)),
        }
    }

    pub(crate) fn header(
        self,
        c: &ThemeColors,
        icon: impl IntoElement,
        name: &str,
        source: SharedString,
        identifier: &str,
    ) -> Div {
        let metadata = if identifier.trim().is_empty() {
            source
        } else {
            format!("{source} · {identifier}").into()
        };
        h_stack()
            .w_full()
            .min_w(px(0.))
            .flex_none()
            .items_center()
            .gap(px(12.))
            .px(self.inset)
            .pb(px(16.))
            .child(icon)
            .child(
                v_stack()
                    .flex_1()
                    .min_w(px(0.))
                    .gap(px(3.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(16.))
                            .line_height(px(21.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name.to_owned()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(c.text_secondary)
                            .child(metadata),
                    ),
            )
    }

    pub(crate) fn shell(
        self,
        c: &ThemeColors,
        handle: DismissHandle,
        header: Div,
        content: Div,
        scroll: Option<&ScrollHandle>,
        action: impl IntoElement,
    ) -> Div {
        let close = handle.clone();
        let body = div()
            .id("mod-install-scroll")
            .w_full()
            .min_h(px(0.))
            .flex_shrink()
            .px(self.inset)
            .pb(px(18.))
            .overflow_y_scroll()
            .when_some(scroll, |body, scroll| body.track_scroll(scroll))
            .child(content);
        dialog::container(c, self.width)
            .max_h(self.viewport.height * 0.90)
            .child(
                dialog::title_bar(c, t!("DownloadPage.install_mod"), move |cx| {
                    close.dismiss(cx)
                })
                .px(self.inset),
            )
            .child(header)
            .child(
                v_stack()
                    .relative()
                    .w_full()
                    .min_h(px(0.))
                    .flex_shrink()
                    .child(body)
                    .when_some(scroll, |host, scroll| {
                        host.child(
                            div()
                                .absolute()
                                .top_0()
                                .right_0()
                                .bottom_0()
                                .w(px(12.))
                                .child(Scrollbar::new("mod-install-scrollbar", scroll, c)),
                        )
                    }),
            )
            .child(
                dialog::actions(
                    c,
                    secondary_button(&c.system_actions(), "mod-modal-cancel", t!("common.cancel"))
                        .h(px(34.))
                        .min_w(px(76.))
                        .on_click(move |_, _, cx| handle.dismiss(cx)),
                    action,
                )
                .px(self.inset),
            )
    }

    /// A single valid choice is a value rather than a menu with nothing to choose.
    pub(crate) fn choice(
        self,
        only: Option<SharedString>,
        dropdown: impl IntoElement,
    ) -> AnyElement {
        if let Some(value) = only {
            div()
                .w(self.field)
                .min_w(px(0.))
                .text_right()
                .text_size(px(13.))
                .line_height(px(18.))
                .child(value)
                .into_any_element()
        } else {
            dropdown.into_any_element()
        }
    }
}

pub(crate) fn body() -> Div {
    v_stack().w_full().min_w(px(0.)).gap(px(12.))
}

pub(crate) fn form(c: &ThemeColors) -> Div {
    v_stack()
        .w_full()
        .min_w(px(0.))
        .flex_none()
        .rounded(px(13.))
        .border_1()
        .border_color(c.border)
        .overflow_hidden()
}

pub(crate) fn row(
    c: &ThemeColors,
    label: SharedString,
    control: impl IntoElement,
    divided: bool,
) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .min_h(px(49.))
        .px(px(12.))
        .py(px(7.))
        .items_center()
        .gap(px(10.))
        .flex_none()
        .when(divided, |row| row.border_t_1().border_color(c.border))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(13.))
                .line_height(px(18.))
                .child(label),
        )
        .child(control)
}

pub(crate) fn note(c: &ThemeColors, text: SharedString, error: bool) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(if error { c.danger } else { c.text_secondary })
        .child(text)
}

pub(crate) fn path(c: &ThemeColors, value: SharedString) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(7.))
        .items_start()
        .child(div().flex_none().pt(px(2.)).child(themed_icon(
            lucide_gpui::icon!(folder),
            14.,
            c.text_secondary,
        )))
        .child(
            note(
                c,
                format!("{}: {value}", t!("LeviLaminaMods.install_path")).into(),
                false,
            )
            .flex_1(),
        )
}

pub(crate) fn fact(c: &ThemeColors, label: SharedString, value: SharedString) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(12.))
        .text_size(px(12.))
        .line_height(px(18.))
        .child(
            div()
                .max_w(relative(0.45))
                .text_color(c.text_secondary)
                .child(label),
        )
        .child(div().flex_1().min_w(px(0.)).text_right().child(value))
}

#[derive(IntoElement)]
pub(crate) struct ReleaseDetails {
    pub(crate) id: ElementId,
    pub(crate) colors: ThemeColors,
    pub(crate) game: SharedString,
    pub(crate) loader: SharedString,
    pub(crate) variant: SharedString,
    pub(crate) manifest: Option<SharedString>,
    pub(crate) dependencies: std::collections::HashMap<String, String>,
}

impl RenderOnce for ReleaseDetails {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = &self.colors;
        let expanded = window.use_keyed_state(self.id.clone(), cx, |_, _| None::<Instant>);
        let started = *expanded.read(cx);
        let glyph = if started.is_some() {
            lucide_gpui::icon!(chevron_down)
        } else {
            lucide_gpui::icon!(chevron_right)
        };
        let ink = c.accent_text;
        let toggle = h_stack()
            .id("mod-release-toggle")
            .h(px(30.))
            .items_center()
            .gap(px(5.))
            .tab_index(0)
            .cursor_pointer()
            .rounded(px(6.))
            .px(px(3.))
            .border_1()
            .border_color(transparent_black())
            .text_color(ink)
            .text_size(px(13.))
            .hover(|s| s.underline())
            .focus_visible(move |s| s.border_color(ink))
            .active(|s| s.opacity(0.72))
            .child(themed_icon(glyph, 14., ink))
            .child(t!("LeviLaminaMods.version_dependencies"))
            .on_click(move |_, window, cx| {
                expanded.update(cx, |phase, cx| {
                    *phase = if phase.is_none() {
                        Some(window.animation_time())
                    } else {
                        None
                    };
                    cx.notify();
                })
            });
        v_stack()
            .id(self.id)
            .w_full()
            .min_w(px(0.))
            .items_start()
            .gap(px(6.))
            .child(toggle)
            .when_some(started, |body, start| {
                let facts = v_stack()
                    .w_full()
                    .min_w(px(0.))
                    .gap(px(6.))
                    .child(fact(c, "Minecraft".into(), self.game))
                    .child(fact(c, "LeviLamina".into(), self.loader))
                    .child(fact(c, t!("LeviLaminaMods.variant"), self.variant))
                    .when_some(self.manifest, |column, label| {
                        column.child(fact(c, "Lip".into(), label))
                    })
                    .child(
                        div()
                            .pt(px(6.))
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!(
                                "LeviLaminaMods.direct_dependencies",
                                count = self.dependencies.len()
                            )),
                    )
                    .child(super::mods::render_dependencies_list(
                        c,
                        &self.dependencies,
                        cx.global::<crate::ui::state::i18n::I18n>(),
                    ))
                    .when(!self.dependencies.is_empty(), |column| {
                        column.child(note(
                            c,
                            t!("LeviLaminaMods.direct_dependencies_hint"),
                            false,
                        ))
                    });
                body.child(fade_tab_content(
                    facts,
                    "mod-release-facts",
                    Some(start),
                    window.animation_time(),
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn controls_leave_space_for_localized_labels() {
        for width in [320., 375., 480., 530., 760., 1069., 1366.] {
            let layout = Layout::new(size(px(width), px(660.)));
            assert!(layout.width <= px(width) * 0.94);
            assert!(layout.width - layout.inset * 2. - px(36.) - layout.field >= px(70.));
        }
    }
}
