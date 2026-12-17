//! Pure game-install presentation. Callers own data, persistence and actions.
use super::{button, dialog, icon::themed_icon, scroll::Scrollbar};
use crate::ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

pub(crate) struct Layout {
    pub width: Pixels,
    pub height: Pixels,
    pub max_height: Pixels,
    pub inset: Pixels,
    pub location_width: Pixels,
    pub control_width: Pixels,
    pub two_columns: bool,
}

pub(crate) struct Summary {
    artwork: Div,
    detail: Div,
}

impl Layout {
    pub(crate) fn new(viewport: Size<Pixels>, install: bool, local: bool, has_data: bool) -> Self {
        let inset = px(24.);
        let width =
            px(if install { 512. } else { 472. }).min((viewport.width - px(32.)).max(px(0.)));
        let fields = (width - inset * 2. - px(30.)).max(px(0.));
        let two_columns = has_data && fields >= px(342.);
        let max_height = (viewport.height - px(32.)).max(px(0.));
        // Keep the header and commands stationary as the CDN list opens. Budget
        // a complete extra picker only when the two destinations must stack.
        let h = if local { 422. } else { 486. };
        let extra = if has_data && !two_columns { 76. } else { 0. };
        Self {
            width,
            height: px(h + extra).min(max_height),
            max_height,
            inset,
            two_columns,
            location_width: if two_columns {
                (fields - px(12.)) / 2.
            } else {
                fields
            },
            control_width: px(211.).min(fields * 0.55),
        }
    }

    pub(crate) fn without_nodes(mut self) -> Self {
        self.height = self.height.min(px(442.));
        self
    }

    pub(crate) fn summary(
        &self,
        colors: &ThemeColors,
        image: &'static str,
        title: SharedString,
        caption: SharedString,
    ) -> Summary {
        Summary {
            artwork: div()
                .size(px(44.))
                .flex_none()
                .rounded(px(10.))
                .overflow_hidden()
                .child(img(image).size_full().object_fit(ObjectFit::Contain)),
            detail: div()
                .min_w(px(0.))
                .mr(self.inset)
                .truncate()
                .text_size(px(13.))
                .line_height(px(18.))
                .text_color(colors.text_secondary)
                .child(format!("{title} · {caption}")),
        }
    }

    pub(crate) fn form_locations(
        &self,
        colors: &ThemeColors,
        install: Div,
        path: AnyElement,
        data: Option<Div>,
    ) -> Div {
        div()
            .flex()
            .items_start()
            .gap(px(12.))
            .px(px(14.))
            .py(px(11.))
            .border_t_1()
            .border_color(colors.border)
            .when(!self.two_columns, |fields| fields.flex_col())
            .child(
                v_stack()
                    .w(self.location_width)
                    .min_w(px(0.))
                    .gap(px(5.))
                    .child(install)
                    .child(path),
            )
            .children(data.map(|field| div().w(self.location_width).min_w(px(0.)).child(field)))
    }

    pub(crate) fn shell(
        &self,
        colors: &ThemeColors,
        install: bool,
        title: SharedString,
        subtitle: SharedString,
        summary: Option<Summary>,
        body: Div,
        footer: Div,
        scroll: &ScrollHandle,
        on_close: impl Fn(&mut App) + 'static,
    ) -> Div {
        let scroll_limit = (self.height - px(120.)).max(px(64.));
        let title_bar = dialog::title_bar(colors, title, on_close);
        let header = match summary {
            Some(summary) => h_stack()
                .h(px(82.))
                .flex_none()
                .pl(self.inset)
                .items_center()
                .gap(px(12.))
                .child(summary.artwork)
                .child(
                    v_stack()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(2.))
                        .child(title_bar.pl(px(0.)).py(px(0.)).min_h(px(30.)))
                        .child(summary.detail),
                ),
            None => title_bar,
        };
        dialog::container(colors, self.width)
            .w(self.width)
            .max_h(self.max_height)
            .when(install, |shell| shell.h(self.height))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .when(!install, |shell| {
                shell.child(
                    div()
                        .px(self.inset)
                        .pb(px(10.))
                        .text_size(px(13.))
                        .text_color(colors.text_secondary)
                        .child(subtitle),
                )
            })
            .child(
                div()
                    .id("game-dialog-main-scroll-area")
                    .min_h(px(0.))
                    .relative()
                    .overflow_hidden()
                    .when(install, |area| area.flex_1())
                    .when(!install, |area| area.flex_none().max_h(scroll_limit))
                    .child(
                        div()
                            .id("game-dialog-scroll-content")
                            .w_full()
                            .min_h(px(0.))
                            .when(install, |body| body.h_full())
                            .when(!install, |body| body.max_h(scroll_limit))
                            .overflow_y_scroll()
                            .scrollbar_width(px(0.))
                            .track_scroll(scroll)
                            .px(self.inset)
                            .pt(px(4.))
                            .pb(px(14.))
                            .flex()
                            .flex_col()
                            .child(body),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(8.))
                            .bottom(px(8.))
                            .right(px(4.))
                            .child(
                                Scrollbar::new("game-install-dialog-scrollbar", scroll, colors)
                                    .compact(),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .px(self.inset)
                    .py(px(12.))
                    .border_t_1()
                    .border_color(colors.border)
                    .bg(colors.paper)
                    .child(footer),
            )
    }
}

pub(crate) fn options(colors: &ThemeColors) -> Div {
    v_stack()
        .w_full()
        .min_w(px(0.))
        .rounded(px(14.))
        .border_1()
        .border_color(colors.border)
        .bg(colors.paper)
}

pub(crate) fn option_row(
    colors: &ThemeColors,
    label: SharedString,
    control: impl IntoElement,
    top: bool,
) -> Div {
    h_stack()
        .w_full()
        .min_w(px(0.))
        .min_h(px(54.))
        .items_center()
        .gap(px(12.))
        .px(px(14.))
        .when(!top, |row| row.border_t_1().border_color(colors.border))
        .child(div().flex_1().min_w(px(0.)).text_size(px(13.)).line_height(px(18.)).child(label))
        .child(control)
}

pub(crate) fn footer() -> Div {
    h_stack().items_center().justify_end().flex_wrap().gap(px(9.))
}

pub(crate) fn action(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    label: SharedString,
    primary: bool,
) -> Stateful<Div> {
    button::command(colors, id, primary)
        .h(px(36.))
        .min_w(px(80.))
        .px(px(16.))
        .child(label)
}

/// A single affordance for the optional network details, not an extra title
/// followed by a second button that repeats it.
pub(crate) fn cdn_disclosure(
    colors: &ThemeColors,
    id: &'static str,
    expanded: bool,
) -> Stateful<Div> {
    let accent = colors.system_actions().accent_text;
    let icon = if expanded {
        lucide_gpui::icon!(chevron_down)
    } else {
        lucide_gpui::icon!(chevron_right)
    };
    button::ghost_control(colors, id)
        .h(px(34.))
        .gap(px(5.))
        .px(px(6.))
        .text_color(accent)
        .child(themed_icon(icon, 14., accent))
        .child(t!("DownloadPage.cdn_nodes"))
}

pub(crate) fn reveal_nodes(scroll: &ScrollHandle, expanded: bool) {
    // Show two rows while leaving the disclosure itself in easy reach.
    let y = if expanded {
        scroll.offset().y - px(112.).min(scroll.bounds().size.height * 0.45)
    } else {
        px(0.)
    };
    scroll.set_offset(point(px(0.), y));
}

pub(crate) fn node_list(list: Div) -> AnyElement {
    if crate::core::ui_prefs::reduced_motion() {
        return list.into_any_element();
    }
    let entrance = crate::ui::animation::ease_out_cubic_motion(std::time::Duration::from_millis(150))
        .with_property(AnimationProperty::clipped_translation_opacity(
            point(px(0.), px(-4.)), Point::default(), 0.66, 1.,
        ));
    list.with_visual_animation("game-cdn-reveal", entrance)
        .expect("node reveal is presentation only")
        .into_any_element()
}
