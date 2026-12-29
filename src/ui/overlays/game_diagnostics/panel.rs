//! Presentation only. No diagnostic files, permissions or export jobs are owned by this view.
use super::ExportField;
use crate::ui::{
    components::{button, dialog, icon::themed_icon},
    state::game_diagnostics::ReportPage,
    theme::ThemeColors,
};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::rc::Rc;

pub(super) type Dispatch = Rc<dyn Fn(Intent, &mut App)>;
pub(super) enum Intent {
    Page(ReportPage),
    Select(String),
    Toggle(ExportField),
    Copy,
    CopyPath,
    Export,
    Confirm,
    EditOptions,
    Close,
}

pub(super) struct Finding {
    pub title: SharedString,
    pub explanation: SharedString,
    pub evidence: SharedString,
    pub action: SharedString,
}
pub(super) struct Entry {
    pub id: String,
    pub version: String,
    pub date: String,
    pub selected: bool,
}
pub(super) enum Page {
    Overview {
        first: Option<Finding>,
        count: usize,
    },
    Technical {
        other_findings: Vec<Finding>,
        facts: Vec<(SharedString, String)>,
        evidence: Vec<String>,
    },
    History(Vec<Entry>),
    Export {
        options: Vec<(ExportField, SharedString, SharedString, bool)>,
        raw: bool,
        busy: bool,
        can_export: bool,
        status: Option<String>,
        location: Option<String>,
    },
    Confirm(SharedString),
}

fn caption(c: &ThemeColors, text: impl Into<SharedString>) -> Div {
    div()
        .min_w(px(0.))
        .text_size(px(12.))
        .line_height(px(18.))
        .whitespace_normal()
        .text_color(c.text_secondary)
        .child(text.into())
}

fn heading(c: &ThemeColors, text: impl Into<SharedString>) -> Div {
    div()
        .min_w(px(0.))
        .text_size(px(15.))
        .line_height(px(22.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c.text_primary)
        .child(text.into())
}

fn finding(c: &ThemeColors, finding: Finding) -> Div {
    v_stack()
        .min_w(px(0.))
        .gap(px(5.))
        .child(caption(c, finding.evidence))
        .child(heading(c, finding.title))
        .child(caption(c, finding.explanation))
        .child(
            div()
                .pt(px(9.))
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(t!("GameCrash.ui.next")),
        )
        .child(
            div()
                .text_size(px(14.))
                .line_height(px(21.))
                .whitespace_normal()
                .child(finding.action),
        )
}

fn route(
    c: &ThemeColors,
    id: &'static str,
    glyph: &'static str,
    title: SharedString,
    detail: Option<String>,
    page: ReportPage,
    send: &Dispatch,
) -> Stateful<Div> {
    let send = send.clone();
    button::selectable(c, id)
        .h(px(43.))
        .w_full()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(10.))
        .rounded(px(8.))
        .child(themed_icon(glyph, 17., c.text_secondary))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_size(px(14.))
                .child(title),
        )
        .when_some(detail, |row, val| row.child(caption(c, val)))
        .child(themed_icon(
            lucide_gpui::icon!(chevron_right),
            15.,
            c.text_muted,
        ))
        .on_click(move |_, _, cx| send(Intent::Page(page), cx))
}

fn command(
    c: &ThemeColors,
    id: &'static str,
    label: SharedString,
    primary: bool,
    enabled: bool,
    intent: impl Fn() -> Intent + 'static,
    send: &Dispatch,
) -> Stateful<Div> {
    let send = send.clone();
    let button = if primary {
        button::primary_button(c, id, label)
    } else {
        button::secondary_button(c, id, label)
    };
    button
        .h(px(34.))
        .min_w(px(0.))
        .tab_stop(enabled)
        .when(!enabled, |b| b.opacity(0.48).cursor_default())
        .when(enabled, move |b| {
            b.on_click(move |_, _, cx| send(intent(), cx))
        })
}

fn scroll(id: &'static str, inset: Pixels, body: impl IntoElement) -> Stateful<Div> {
    div()
        .id(id)
        .min_h(px(0.))
        .min_w(px(0.))
        .flex_1()
        .overflow_y_scroll()
        .child(
            div()
                .w_full()
                .min_w(px(0.))
                .px(inset)
                .pt(px(3.))
                .pb(px(16.))
                .child(body),
        )
}

fn history(c: ThemeColors, entries: Vec<Entry>, inset: Pixels, send: Dispatch) -> AnyElement {
    if entries.is_empty() {
        return v_stack()
            .flex_1()
            .min_h(px(0.))
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(themed_icon(lucide_gpui::icon!(history), 24., c.text_muted))
            .child(caption(&c, t!("GameCrash.panel.empty")))
            .into_any_element();
    }
    let row_h = px(48.);
    uniform_list(
        "game-crash-history-list",
        entries.len(),
        move |range, _, _| {
            range
                .map(|index| {
                    let entry = &entries[index];
                    let send = send.clone();
                    let id = entry.id.clone();
                    button::selectable(&c, ("game-crash-history-row", index))
                        .h(row_h)
                        .w_full()
                        .px(inset)
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .border_b_1()
                        .border_color(c.border)
                        .when(entry.selected, |row| row.bg(c.surface))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_size(px(14.))
                                .child(entry.version.clone()),
                        )
                        .child(caption(&c, entry.date.clone()))
                        .child(themed_icon(
                            if entry.selected {
                                lucide_gpui::icon!(check)
                            } else {
                                lucide_gpui::icon!(chevron_right)
                            },
                            15.,
                            c.text_secondary,
                        ))
                        .on_click(move |_, _, cx| send(Intent::Select(id.clone()), cx))
                })
                .collect::<Vec<_>>()
        },
    )
    .with_item_height(row_h)
    .flex_1()
    .min_h(px(0.))
    .into_any_element()
}

fn option(
    c: &ThemeColors,
    item: (ExportField, SharedString, SharedString, bool),
    busy: bool,
    send: &Dispatch,
) -> Stateful<Div> {
    let (field, name, hint, selected) = item;
    let send = send.clone();
    button::selectable(c, ("game-crash-export-option", field as usize))
        .tab_stop(!busy)
        .min_w(px(0.))
        .min_h(px(47.))
        .py(px(7.))
        .px(px(4.))
        .flex()
        .gap(px(12.))
        .items_center()
        .border_b_1()
        .border_color(c.border)
        .child(
            v_stack()
                .min_w(px(0.))
                .flex_1()
                .child(div().text_size(px(14.)).child(name))
                .child(caption(c, hint)),
        )
        .child(
            div()
                .size(px(18.))
                .flex_none()
                .rounded(px(5.))
                .border_1()
                .border_color(if selected { c.accent } else { c.text_muted })
                .bg(if selected { c.accent } else { c.paper })
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |b| {
                    b.child(themed_icon(
                        lucide_gpui::icon!(check),
                        13.,
                        c.btn_primary_text,
                    ))
                }),
        )
        .when(!busy, move |b| {
            b.on_click(move |_, _, cx| send(Intent::Toggle(field), cx))
        })
}

/// Available dimensions inside the shared modal's 16 DIP outer margin.
fn surface_limits(viewport: Size<Pixels>) -> Size<Pixels> {
    size(
        (viewport.width - px(32.)).max(px(0.)).min(px(564.)),
        (viewport.height - px(32.)).max(px(0.)),
    )
}

/// Only the active body scrolls. Header and actions stay outside the scroll owner.
pub(super) fn surface(
    c: &ThemeColors,
    viewport: Size<Pixels>,
    incident: String,
    title: SharedString,
    meta: String,
    page: Page,
    send: Dispatch,
) -> AnyElement {
    let compact = viewport.width < px(540.) || viewport.height < px(440.);
    let inset = px(if compact { 14. } else { 24. });
    let Size {
        width,
        height: max_height,
    } = surface_limits(viewport);
    let overview = matches!(page, Page::Overview { .. });
    let (heading_text, desired, body, main) = match page {
        Page::Overview { first, count } => {
            let body = v_stack()
                .min_w(px(0.))
                .gap(px(13.))
                .when(first.is_none(), |b| {
                    b.child(caption(c, t!("GameCrash.reason.Unclassified.detail")))
                })
                .when_some(first, |b, f| b.child(finding(c, f)))
                .child(caption(c, t!("GameCrash.ui.intro")));
            let technical = route(
                c,
                "game-crash-details",
                lucide_gpui::icon!(file_text),
                t!("GameCrash.ui.technical"),
                None,
                ReportPage::Technical,
                &send,
            );
            let history = route(
                c,
                "game-crash-history",
                lucide_gpui::icon!(history),
                t!("GameCrash.ui.history"),
                Some(count.to_string()),
                ReportPage::History,
                &send,
            );
            let nav = if compact {
                h_stack()
                    .px(inset)
                    .gap(px(8.))
                    .child(
                        div()
                            .min_w(px(0.))
                            .flex_1()
                            .child(technical.px(px(3.)).gap(px(5.))),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .flex_1()
                            .child(history.px(px(3.)).gap(px(5.))),
                    )
            } else {
                v_stack()
                    .px(inset)
                    .py(px(3.))
                    .child(technical)
                    .child(history)
            };
            let overview_body = v_stack()
                .flex_1()
                .min_h(px(0.))
                .child(scroll("game-crash-overview-body", inset, body))
                .child(nav.flex_none().border_t_1().border_color(c.border));
            (
                title,
                422.,
                overview_body.into_any_element(),
                command(
                    c,
                    "game-crash-choose-export",
                    t!("GameCrash.panel.export"),
                    true,
                    true,
                    || Intent::Page(ReportPage::Export),
                    &send,
                ),
            )
        }
        Page::Technical {
            other_findings,
            facts,
            evidence,
        } => {
            let body = v_stack()
                .min_w(px(0.))
                .gap(px(10.))
                .child(heading(c, t!("GameCrash.forensics.title")))
                .children(evidence.into_iter().map(|line| caption(c, line)))
                .child(
                    v_stack()
                        .pt(px(4.))
                        .children(facts.into_iter().map(|(name, value)| {
                            h_stack()
                                .w_full()
                                .min_h(px(29.))
                                .items_start()
                                .py(px(5.))
                                .gap(px(12.))
                                .border_t_1()
                                .border_color(c.border)
                                .child(
                                    caption(c, name)
                                        .w(px(if compact { 85. } else { 130. }))
                                        .flex_none(),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .text_size(px(13.))
                                        .line_height(px(18.))
                                        .whitespace_normal()
                                        .child(value),
                                )
                        })),
                )
                .when(!other_findings.is_empty(), |b| {
                    b.child(heading(c, t!("GameCrash.ui.analysis")))
                        .children(other_findings.into_iter().map(|f| finding(c, f)))
                })
                .child(caption(c, t!("GameCrash.ui.analysisNote")));
            (
                t!("GameCrash.ui.technical"),
                474.,
                scroll("game-crash-technical-body", inset, body).into_any_element(),
                command(
                    c,
                    "game-diagnostics-copy",
                    t!("GameCrash.ui.copy"),
                    false,
                    true,
                    || Intent::Copy,
                    &send,
                ),
            )
        }
        Page::History(entries) => (
            t!("GameCrash.ui.history"),
            398.,
            history(*c, entries, inset, send.clone()),
            command(
                c,
                "game-crash-close-history",
                t!("GameCrash.ui.close"),
                false,
                true,
                || Intent::Close,
                &send,
            ),
        ),
        Page::Export {
            options,
            raw,
            busy,
            can_export,
            status,
            location,
        } => {
            let body = v_stack()
                .min_w(px(0.))
                .gap(px(4.))
                .child(caption(c, t!("GameCrash.ui.exportDesc")))
                .children(options.into_iter().map(|item| option(c, item, busy, &send)))
                .when(raw, |b| {
                    b.child(caption(c, t!("GameCrash.ui.redactWarning")).text_color(c.danger))
                })
                .when_some(status, |b, status| b.child(caption(c, status)))
                .when_some(location, |b, path| {
                    b.child(caption(c, path)).child(command(
                        c,
                        "game-export-copy-path",
                        t!("GameCrash.ui.copyPath"),
                        false,
                        true,
                        || Intent::CopyPath,
                        &send,
                    ))
                });
            (
                t!("GameCrash.ui.exportTitle"),
                542.,
                scroll("game-crash-options-body", inset, body).into_any_element(),
                command(
                    c,
                    "game-diagnostics-export",
                    t!("GameCrash.ui.exportButton"),
                    true,
                    !busy && can_export,
                    || Intent::Export,
                    &send,
                ),
            )
        }
        Page::Confirm(warning) => {
            let body = div()
                .text_size(px(15.))
                .line_height(px(23.))
                .whitespace_normal()
                .child(warning);
            (
                t!("GameCrash.ui.riskTitle"),
                235.,
                scroll("game-crash-confirm-body", inset, body).into_any_element(),
                command(
                    c,
                    "game-export-confirm",
                    t!("GameCrash.ui.confirmExport"),
                    true,
                    true,
                    || Intent::Confirm,
                    &send,
                ),
            )
        }
    };
    let cancel = if overview {
        command(
            c,
            "game-diagnostics-dismiss",
            t!("GameCrash.ui.close"),
            false,
            true,
            || Intent::Close,
            &send,
        )
    } else {
        command(
            c,
            "game-crash-back",
            t!("common.back"),
            false,
            true,
            || Intent::EditOptions,
            &send,
        )
    };
    dialog::container(c, width)
        .id(SharedString::from(format!("game-crash-{incident}")))
        .w(width)
        .h(px(desired).min(max_height))
        .max_h(max_height)
        .min_h(px(0.))
        .min_w(px(0.))
        .bg(Hsla { a: 1.0, ..c.paper })
        .text_color(c.text_primary)
        .overflow_hidden()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            dialog::header(c, heading_text, Some(meta))
                .px(inset)
                .pt(px(if compact { 9. } else { 18. }))
                .pb(px(if compact { 7. } else { 13. }))
                .flex_none(),
        )
        .child(body)
        .child(
            dialog::actions(c, cancel, main)
                .px(inset)
                .min_h(px(0.))
                .py(px(if compact { 6. } else { 10. })),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::surface_limits;
    use gpui::{px, size};

    #[test]
    fn all_sheets_fit_inside_the_shared_modal_insets() {
        for (w, h) in [
            (0., 0.),
            (16., 16.),
            (320., 240.),
            (420., 360.),
            (760., 500.),
            (1069., 660.),
            (1920., 1080.),
        ] {
            let limits = surface_limits(size(px(w), px(h)));
            assert_eq!(limits.width, px((w - 32.).clamp(0., 564.)));
            assert_eq!(limits.height, px((h - 32.).max(0.)));
        }
    }
}
