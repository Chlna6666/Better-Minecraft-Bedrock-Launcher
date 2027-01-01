//! Pure game-install presentation. Callers own data, persistence and actions.
use super::{button, dialog, icon::themed_icon, scroll::Scrollbar};
use crate::ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

pub(crate) struct Layout {
    pub width: Pixels,
    pub max_height: Pixels,
    pub inset: Pixels,
    pub location_width: Pixels,
    pub control_width: Pixels,
    pub two_columns: bool,
}

impl Layout {
    pub(crate) fn new(viewport: Size<Pixels>, install: bool, has_data: bool) -> Self {
        let width = px(if install { 512. } else { 472. }).min((viewport.width - px(32.)).max(px(0.)));
        let inset = px(if width < px(440.) { 16. } else if install { 20. } else { 24. });
        let fields = (width - inset * 2. - px(2.)).max(px(0.));
        let two_columns = has_data && fields >= px(364.);
        Self {
            width,
            max_height: (viewport.height - if install { (viewport.height * 0.14).min(px(96.)) } else { px(32.) }).max(px(0.)),
            inset,
            two_columns,
            location_width: if two_columns { (fields - px(16.)) / 2. } else { fields },
            control_width: px(156.).min(fields * 0.58),
        }
    }

    pub(crate) fn heading(
        &self, colors: &ThemeColors, image: impl IntoElement, title: SharedString,
        caption: SharedString,
    ) -> Div {
        h_stack().flex_1().min_w(px(0.)).gap(px(12.)).items_center()
            .child(image)
            .child(v_stack().flex_1().min_w(px(0.)).gap(px(1.))
                .child(div().truncate().text_size(px(18.)).line_height(px(24.)).font_weight(FontWeight::BOLD).child(title))
                .child(div().truncate().text_size(px(12.)).line_height(px(17.)).text_color(colors.text_secondary).child(caption)))
    }

    pub(crate) fn form_locations(
        &self,
        install: Div,
        path: AnyElement,
        data: Option<Div>,
    ) -> Div {
        let fields = div()
            .flex().items_start().w_full().min_w(px(0.)).gap(px(16.))
            .when(!self.two_columns, |fields| fields.flex_col())
            .child(div().w(self.location_width).min_w(px(0.)).child(install))
            .children(data.map(|field| div().w(self.location_width).min_w(px(0.)).child(field)));
        v_stack().w_full().min_w(px(0.)).gap(px(4.)).child(fields).child(path)
    }

    pub(crate) fn shell(
        &self,
        colors: &ThemeColors,
        install: bool,
        title: SharedString,
        subtitle: SharedString,
        summary: Option<Div>,
        body: Div,
        footer: Div,
        scroll: &ScrollHandle,
        on_close: impl Fn(&mut App) + 'static,
    ) -> Div {
        let scroll_limit = (self.max_height - px(if install { 128. } else { 162. })).max(px(48.));
        let header = match summary {
            Some(heading) => dialog::title_bar_with_content(colors, heading, None, false, on_close)
                .pl(self.inset).pt(px(14.)).pb(px(10.)),
            None => dialog::title_bar(colors, title, on_close),
        };
        dialog::container(colors, self.width)
            .w(self.width)
            .max_h(self.max_height)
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
                    .max_h(scroll_limit)
                    .child(
                        div()
                            .id("game-dialog-scroll-content")
                            .w_full()
                            .min_h(px(0.))
                            .max_h(scroll_limit)
                            .overflow_y_scroll()
                            .scrollbar_width(px(0.))
                            .track_scroll(scroll)
                            .px(self.inset)
                            .pt(px(4.))
                            .pb(px(if install { 12. } else { 18. }))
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
                    .py(px(if install { 10. } else { 12. }))
                    .border_t_1()
                    .border_color(colors.border)
                    .bg(colors.paper)
                    .child(footer),
            )
    }
}

pub(crate) fn field_label(text: SharedString) -> Div {
    div().text_size(px(12.)).line_height(px(17.)).font_weight(FontWeight::SEMIBOLD).child(text)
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

pub(crate) fn cdn_disclosure(colors: &ThemeColors, summary: SharedString) -> Stateful<Div> {
    button::selectable(colors, "game-cdn-expand")
        .w_full().h(px(38.)).flex().items_center().gap(px(10.)).px(px(14.))
        .text_size(px(13.))
        .child(themed_icon(lucide_gpui::icon!(network), 16., colors.text_secondary))
        .child(t!("DownloadPage.cdn_nodes"))
        .child(div().flex_1().min_w(px(0.)).text_right().truncate()
            .text_color(colors.text_secondary).child(summary))
        .child(themed_icon(lucide_gpui::icon!(chevron_right), 15., colors.text_muted))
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

pub(crate) fn loader_picker(
    colors: &ThemeColors,
    width: Pixels,
    selected: crate::core::version::settings::LoaderMode,
    direct_available: bool,
    enabled: bool,
    change: impl Fn(crate::core::version::settings::LoaderMode, &mut App) + 'static,
) -> super::dropdown::Dropdown {
    use super::dropdown::{Dropdown, DropdownOption};
    use crate::core::version::settings::LoaderMode;
    let mut modes = vec![LoaderMode::BLoader, LoaderMode::Vanilla];
    if direct_available || selected == LoaderMode::PreLoader {
        modes.push(LoaderMode::PreLoader);
    }
    let options: Vec<_> = modes
        .iter()
        .map(|mode| {
            DropdownOption::from(match mode {
                LoaderMode::BLoader => SharedString::from("BLoader"),
                LoaderMode::Vanilla => t!("DownloadPage.install_vanilla_loader"),
                LoaderMode::PreLoader => t!("LoaderMode.direct"),
            })
        })
        .collect();
    let index = modes.iter().position(|mode| *mode == selected).unwrap_or(0);
    Dropdown::new(
        "instance-loader-mode",
        colors,
        width,
        options[index].label.clone(),
        options,
        index,
        enabled,
        move |index, _, cx| {
            if let Some(mode) = modes.get(index) {
                change(*mode, cx);
            }
        },
    )
}

pub(crate) fn loader_notice(
    colors: &ThemeColors,
    mode: crate::core::version::settings::LoaderMode,
) -> Div {
    div()
        .w_full()
        .px(px(16.))
        .py(px(10.))
        .text_size(px(13.))
        .line_height(px(19.))
        .text_color(colors.text_secondary)
        .child(if mode == crate::core::version::settings::LoaderMode::BLoader {
            t!("LoaderMode.bloader_support")
        } else {
            t!("LoaderMode.notice")
        })
}
