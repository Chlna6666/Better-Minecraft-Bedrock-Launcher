use super::*;
use crate::ui::components::icon::themed_icon;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskVisualKind {
    Download,
    Install,
    Extract,
}

pub(crate) fn task_text_main(colors: &ThemeColors) -> Hsla {
    colors.text_primary
}

pub(crate) fn task_text_secondary(colors: &ThemeColors) -> Hsla {
    colors.text_secondary
}

pub(crate) fn task_visual_kind(stage: &str) -> TaskVisualKind {
    if matches!(
        stage,
        "downloading"
            | "resolving_url"
            | "reading_body"
            | "parsing"
            | "url_resolved"
            | "resolving_runner"
            | "resolving_proton_gdk"
    ) {
        TaskVisualKind::Download
    } else if matches!(
        stage,
        "extracting"
            | "decrypting"
            | "preparing_files"
            | "preparing_prefix"
            | "installing_linux_packages"
            | "extracting_proton_gdk"
    ) {
        TaskVisualKind::Extract
    } else if matches!(stage, "merging" | "verifying" | "renaming" | "patching") {
        TaskVisualKind::Install
    } else {
        TaskVisualKind::Download
    }
}

pub(crate) fn task_visual_icon(kind: TaskVisualKind) -> &'static str {
    match kind {
        TaskVisualKind::Download => lucide_gpui::icon!(download),
        TaskVisualKind::Install => lucide_gpui::icon!(package),
        TaskVisualKind::Extract => lucide_gpui::icon!(box),
    }
}

pub(crate) fn task_status_accent(
    status: &str,
    _kind: TaskVisualKind,
    colors: &ThemeColors,
) -> Hsla {
    if status == "error" {
        colors.danger
    } else {
        colors.accent
    }
}

pub(crate) fn task_tile(kind: TaskVisualKind, colors: &ThemeColors) -> Div {
    center()
        .flex_none()
        .size(px(46.))
        .rounded(px(13.))
        .bg(colors.accent.alpha(0.11))
        .child(themed_icon(task_visual_icon(kind), 22., colors.accent))
}

pub(crate) fn page_shell(content: impl IntoElement, colors: &ThemeColors) -> Div {
    crate::ui::components::page_shell::page_frame(
        div()
            .size_full()
            .min_h(px(0.))
            .text_color(colors.text_primary)
            .child(content),
    )
}

pub(crate) fn task_icon_button(
    id: impl Into<ElementId>,
    icon_path: &'static str,
    icon_color: Hsla,
    enabled: bool,
    colors: &ThemeColors,
) -> Stateful<Div> {
    let mut button = div()
        .id(id)
        .size(px(36.))
        .rounded_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .child(themed_icon(icon_path, 19., icon_color));

    if enabled {
        button = button
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(|style| style.bg(colors.accent.alpha(0.16)))
            .hover(|this| this.bg(colors.surface_hover))
            .active(|this| this.scale(crate::ui::theme::tokens::motion::PRESS_SCALE));
    } else {
        button = button.opacity(0.45);
    }

    button
}
