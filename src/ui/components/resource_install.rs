//! Presentation shared by the CurseForge installer and its offline gallery example.
use super::{
    button::command, dialog, icon::themed_icon, scroll::Scrollbar, skeleton, tooltip::Tooltip,
};
use crate::ui::theme::ThemeColors;
use gpui::prelude::FluentBuilder as _;
use gpui::*;

pub(crate) struct Layout {
    width: Pixels,
    height: Pixels,
    stacked: bool,
    pub(crate) field_width: Pixels,
}

impl Layout {
    pub(crate) fn new(viewport: Size<Pixels>) -> Self {
        let width = (viewport.width - px(32.)).clamp(px(0.), px(496.));
        let inner = (width - px(80.)).max(px(0.));
        let stacked = inner < px(320.);
        Self {
            width,
            // Do not move the close button or actions when the network replies,
            // a different file is selected, or compatibility disclosure opens.
            height: px(if stacked { 490. } else { 402. })
                .min((viewport.height - px(32.)).max(px(0.))),
            stacked,
            field_width: if stacked { inner } else { inner * 0.60 },
        }
    }

    pub(crate) fn shell(
        &self,
        c: &ThemeColors,
        summary: Div,
        content: Div,
        neutral: impl IntoElement,
        action: impl IntoElement,
        close: impl Fn(&mut App) + 'static,
    ) -> Div {
        let pin = self.height >= px(316.);
        let mut shell = dialog::container(c, self.width)
            .w(self.width)
            .h(self.height)
            .max_h(self.height)
            .child(dialog::title_bar(
                c,
                t!("CurseForgeInstall.resource_title"),
                close,
            ));
        let mut body = v_stack()
            .flex_none()
            .min_w(px(0.))
            .w_full()
            .px(px(24.))
            .pb(px(14.));
        if pin {
            shell = shell.child(summary.mx(px(24.)));
        } else {
            // Leave enough room for the controls even on very short windows.
            body = body.child(summary);
        }
        shell
            .child(ScrollBody {
                colors: *c,
                content: body.child(content),
            })
            .child(dialog::actions(c, neutral, action))
    }

    fn row(&self, label: SharedString, field: impl IntoElement, align_top: bool) -> Div {
        div()
            .flex()
            .w_full()
            .min_w(px(0.))
            .flex_none()
            .when(self.stacked, |row| row.flex_col().items_start().gap(px(6.)))
            .when(!self.stacked, |row| {
                row.justify_between()
                    .gap(px(10.))
                    .when(align_top, |r| r.items_start())
                    .when(!align_top, |r| r.items_center())
            })
            .child(
                div()
                    .min_w(px(0.))
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .when(!self.stacked, |label| label.flex_1())
                    .when(align_top && !self.stacked, |label| label.pt(px(2.)))
                    .child(label),
            )
            .child(
                div()
                    .w(self.field_width)
                    .min_w(px(0.))
                    .flex_none()
                    .child(field),
            )
    }

    pub(crate) fn options(
        &self,
        c: &ThemeColors,
        file: impl IntoElement,
        target: Option<(AnyElement, SharedString)>,
        compatibility: impl IntoElement,
    ) -> Div {
        // Put both choices first. Expanding the reference list below them
        // never displaces the destination or separates it from its path.
        let destination = match target {
            Some((field, path)) => v_stack()
                .gap(px(6.))
                .child(self.row(t!("CurseForgeInstall.target_instance"), field, false))
                .child(path_hint(c, path)),
            None => self.row(
                t!("CurseForgeInstall.target_instance"),
                div()
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(c.text_secondary)
                    .child(t!("CurseForgeInstall.no_matching_target")),
                true,
            ),
        };
        form(c)
            .child(self.row(t!("CurseForge.detail_file_version"), file, false))
            .child(
                destination
                    .flex_none()
                    .min_w(px(0.))
                    .pt(px(9.))
                    .border_t_1()
                    .border_color(c.border),
            )
            .child(
                self.row(
                    t!("CurseForge.compatible_game_versions"),
                    compatibility,
                    true,
                )
                .pt(px(10.))
                .border_t_1()
                .border_color(c.border),
            )
    }

    pub(crate) fn loading(&self, c: &ThemeColors) -> Div {
        let slot =
            || skeleton::static_block(self.field_width, px(36.), px(9.), c.text_secondary, 0.09);
        form(c)
            .child(self.row(t!("CurseForge.detail_file_version"), slot(), false))
            .child(
                self.row(t!("CurseForgeInstall.target_instance"), slot(), false)
                    .pt(px(9.))
                    .border_t_1()
                    .border_color(c.border),
            )
            .child(
                self.row(
                    t!("CurseForge.compatible_game_versions"),
                    skeleton::skeleton_text(
                        "cf-install-loading".into(),
                        skeleton::text_lines(c, &[(135., 13.), (96., 12.)], px(10.)),
                    ),
                    true,
                )
                .pt(px(10.))
                .border_t_1()
                .border_color(c.border),
            )
    }
}

fn form(c: &ThemeColors) -> Div {
    v_stack()
        .w_full()
        .min_w(px(0.))
        .flex_none()
        .rounded(px(14.))
        .border_1()
        .border_color(c.border)
        .px(px(14.))
        .py(px(10.))
        .gap(px(9.))
}

#[derive(IntoElement)]
struct ScrollBody {
    colors: ThemeColors,
    content: Div,
}

impl RenderOnce for ScrollBody {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let scroll = window.use_keyed_state("cf-install-scroll", cx, |_, _| ScrollHandle::new());
        let scroll = scroll.read(cx).clone();
        div()
            .flex_1()
            .min_h(px(0.))
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .id("cf-install-options-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .scrollbar_width(px(0.))
                    .track_scroll(&scroll)
                    .child(self.content),
            )
            .child(
                div()
                    .absolute()
                    .top(px(4.))
                    .bottom(px(6.))
                    .right(px(4.))
                    .child(Scrollbar::new("cf-install-scrollbar", &scroll, &self.colors).compact()),
            )
    }
}

pub(crate) fn placeholder(c: &ThemeColors) -> impl IntoElement {
    themed_icon(lucide_gpui::icon!(package), 20., c.text_secondary)
}

pub(crate) fn summary(
    c: &ThemeColors,
    logo: impl IntoElement,
    name: SharedString,
    meta: Option<SharedString>,
) -> Div {
    h_stack()
        .flex_none()
        .min_w(px(0.))
        .items_center()
        .gap(px(12.))
        .pb(px(16.))
        .child(
            center()
                .size(px(44.))
                .flex_none()
                .rounded(px(10.))
                .bg(c.surface)
                .overflow_hidden()
                .child(logo),
        )
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(3.))
                .child(
                    Tooltip::new(name.clone()).attach(
                        div()
                            .id("cf-install-project")
                            .truncate()
                            .text_size(px(15.))
                            .line_height(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name),
                    ),
                )
                .children(meta.map(|details| {
                    div()
                        .truncate()
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(c.text_secondary)
                        .child(details)
                })),
        )
}

/// A single choice is a value, not a disabled pop-up menu.
pub(crate) fn value(id: &'static str, label: SharedString) -> AnyElement {
    Tooltip::new(label.clone())
        .attach(
            div()
                .id(id)
                .w_full()
                .h(px(36.))
                .truncate()
                .px(px(10.))
                .text_size(px(13.))
                .line_height(px(36.))
                .child(label),
        )
        .into_any_element()
}

fn path_hint(c: &ThemeColors, path: SharedString) -> impl IntoElement {
    // Keep the distinguishing end of a long instance path, not its user profile prefix.
    let visible = if path.chars().count() > 44 {
        let start = path.char_indices().rev().nth(39).map_or(0, |(idx, _)| idx);
        let tail = &path[start..];
        let split = tail.find(['/', '\\']).filter(|&i| i <= 18).unwrap_or(0);
        format!("…{}", &tail[split..]).into()
    } else {
        path.clone()
    };
    Tooltip::new(format!("{}: {path}", t!("Import.targetPath"))).attach(
        h_stack()
            .id("cf-install-target-path")
            .min_w(px(0.))
            .items_center()
            .gap(px(6.))
            .text_size(px(12.))
            .line_height(px(17.))
            .text_color(c.text_secondary)
            .child(themed_icon(
                lucide_gpui::icon!(folder),
                13.,
                c.text_secondary,
            ))
            .child(div().min_w(px(0.)).truncate().child(visible)),
    )
}

pub(crate) fn action(
    c: &ThemeColors,
    id: &'static str,
    label: SharedString,
    primary: bool,
    enabled: bool,
) -> Stateful<Div> {
    command(c, id, primary)
        .h(px(36.))
        .min_w(px(80.))
        .px(px(15.))
        .child(label)
        .when(!enabled, |control| {
            control.tab_stop(false).cursor_default().opacity(0.45)
        })
}
