//! Runtime list labels follow the installed-plugin list's title and secondary typography.
//! This is intentionally a visual-only helper. It has no runtime or settings actions.
use crate::ui::components::tooltip::Tooltip;
use crate::ui::theme::ThemeColors;
use gpui::*;

pub(super) fn runner_label(
    c: &ThemeColors,
    id: ElementId,
    name: SharedString,
    metadata: SharedString,
    path: SharedString,
    note: Option<SharedString>,
) -> Stateful<Div> {
    let detail = SharedString::from(match note {
        Some(note) => format!("{metadata}\n{path}\n{note}"),
        None => format!("{metadata}\n{path}"),
    });
    Tooltip::new(detail).attach(
        v_stack()
            .id(id)
            .flex_1()
            .min_w(px(140.))
            .gap(px(2.))
            .child(
                div()
                    .truncate()
                    .text_size(px(14.))
                    .line_height(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(c.text_secondary)
                    .child(metadata),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(c.text_secondary)
                    .child(path),
            ),
    )
}
