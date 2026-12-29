//! Shared disclosure for game-version metadata in a CurseForge file.
use crate::ui::{
    animation::fade_tab_content, components::icon::themed_icon, theme::ThemeColors,
    views::download::state::CurseForgeFileEntry,
};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::{cmp::Reverse, time::Instant};

// An inline action is not a row: only the label and chevron get a hit target.
pub(super) fn inline_action(
    c: &ThemeColors,
    id: impl Into<ElementId>,
    title: SharedString,
    icon: &'static str,
) -> Stateful<Div> {
    let ink = c.accent_text;
    h_stack()
        .id(id)
        .flex_none()
        .h(px(30.))
        .px(px(4.))
        .gap(px(4.))
        .items_center()
        .rounded(px(6.))
        .border_1()
        .border_color(transparent_black())
        .tab_index(0)
        .cursor_pointer()
        .text_size(px(13.))
        .text_color(ink)
        .hover(|style| style.underline())
        .focus_visible(move |style| style.border_color(ink).underline())
        .active(|style| style.opacity(0.72))
        .child(title)
        .child(themed_icon(icon, 13., ink))
}

#[derive(IntoElement)]
pub(crate) struct VersionDisclosure {
    id: ElementId,
    colors: ThemeColors,
    labels: Vec<SharedString>,
    limit: usize,
}

impl VersionDisclosure {
    pub fn new(
        id: impl Into<ElementId>,
        colors: &ThemeColors,
        file: &CurseForgeFileEntry,
        limit: usize,
    ) -> Self {
        Self::from_versions(
            id,
            colors,
            file.game_versions.iter().map(AsRef::as_ref),
            limit,
        )
    }

    pub(crate) fn from_versions<'a>(
        id: impl Into<ElementId>,
        colors: &ThemeColors,
        versions: impl IntoIterator<Item = &'a str>,
        limit: usize,
    ) -> Self {
        Self {
            id: id.into(),
            colors: *colors,
            labels: version_labels(versions),
            limit: limit.max(1),
        }
    }
}

impl RenderOnce for VersionDisclosure {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = self.colors;
        let limit = self.limit.min(self.labels.len());
        let extra = self.labels.len() - limit;
        if self.labels.is_empty() {
            return div()
                .text_size(px(12.))
                .text_color(c.text_secondary)
                .child(t!("common.unknown"))
                .into_any_element();
        }
        let mut labels = self.labels.into_iter();
        let head=labels.by_ref().take(limit).collect::<Vec<_>>();
        if extra == 0 {return tags(&c,head).into_any_element();}
        let expanded = window.use_keyed_state(self.id.clone(), cx, |_, _| None::<Instant>);
        let started = *expanded.read(cx);
        let (label, glyph) = if started.is_some() {
            (t!("common.collapse"), lucide_gpui::icon!(chevron_up))
        } else {
            (t!("CurseForge.show_more_compatibility", count = &extra.to_string()),
                lucide_gpui::icon!(chevron_down))
        };
        // The count and chevron always occupy the same slot in the first chip
        // row. Opening a file does not relocate its size/date/install controls
        // and the disclosure itself stays directly under the pointer.
        let ink=c.accent_text;
        let trigger=crate::ui::components::tooltip::Tooltip::new(label).attach(
            h_stack().id("cf-compatibility-toggle").debug_selector(||"cf-compatibility-toggle".to_string()).h(px(24.)).flex_none()
                .px(px(7.)).rounded(px(7.)).items_center().gap(px(3.))
                .bg(c.surface).border_1().border_color(transparent_black()).text_color(ink).text_size(px(12.))
                .tab_index(0).cursor_pointer()
                .hover(move|style|style.text_color(ink).opacity(0.82))
                .focus_visible(move|style|style.border_color(ink))
                .child(format!("+{extra}"))
                .child(themed_icon(glyph,12.,ink))
                .on_click(move |_,window,cx|{
                    expanded.update(cx,|phase,cx|{
                        *phase=if phase.is_some(){None}else{Some(window.animation_time())};
                        cx.notify();
                    });
                })
        );
        v_stack().id(self.id).w_full().min_w(px(0.)).items_start().gap(px(5.))
            .child(tags(&c,head).items_center().child(trigger))
            .when_some(started,|body,start|body.child(fade_tab_content(
                tags(&c,labels),"cf-compatibility-expanded",Some(start),window.animation_time(),
            )))
            .into_any_element()
    }
}

fn tags(c: &ThemeColors, labels: impl IntoIterator<Item = SharedString>) -> Div {
    h_stack().w_full().min_w(px(0.)).flex_wrap().gap(px(5.))
        .children(labels.into_iter().map(|label| {
            div().rounded(px(6.)).bg(c.surface).px(px(7.)).py(px(3.))
                .text_size(px(12.)).line_height(px(16.)).text_color(c.text_secondary)
                .whitespace_nowrap().child(label)
        }))
}

fn version_core(label: &str) -> &str {
    label.split(['-', '+', ' ']).next().unwrap_or_default()
}

fn version_labels<'a>(raw: impl IntoIterator<Item = &'a str>) -> Vec<SharedString> {
    let mut labels = raw
        .into_iter()
        .map(str::trim)
        .filter(|label| {
            let core = version_core(label);
            core.contains('.')
                && core
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|ch| ch.is_ascii_digit()))
        })
        .collect::<Vec<_>>();
    labels.sort_unstable();
    labels.dedup();
    // Keep the upstream labels unchanged; only the display order is numeric.
    labels.sort_by_cached_key(|label| {
        Reverse(
            version_core(label)
                .split('.')
                .map(|part| part.parse::<u32>().unwrap_or(0))
                .collect::<Vec<_>>(),
        )
    });
    labels
        .into_iter()
        .map(|label| SharedString::from(label.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn shows_latest_first_without_changing_original_version_labels() {
        let labels = version_labels([
            "1.21.122", " 26.03 ", "Bedrock", "16x", "26.70", "26.10", "26.03", "26.0.02", "",
        ]);
        assert_eq!(
            labels.iter().map(AsRef::<str>::as_ref).collect::<Vec<_>>(),
            vec!["26.70", "26.10", "26.03", "26.0.02", "1.21.122"],
        );
    }
}
