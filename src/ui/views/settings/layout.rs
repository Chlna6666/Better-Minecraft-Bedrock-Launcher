use super::state::{SettingsPageState, SettingsTab};
#[cfg(test)]
use crate::ui::components::page_shell::{PAGE_INSET_BOTTOM, PAGE_INSET_TOP, PAGE_INSET_X};
use crate::ui::navigation::{self, RouteTarget};
use crate::ui::theme::ThemeColors;
use gpui::*;

pub(super) fn page(c: &ThemeColors, back_target: RouteTarget, title: SharedString, content: impl IntoElement, viewport_width: Pixels) -> Div {
    crate::ui::components::page_shell::page_frame(
        v_stack()
            .size_full()
            .px(crate::ui::components::tabs::section_content_inset(viewport_width))
            .gap(px(12.))
            .text_color(c.text_primary)
            .child(
                h_stack()
                    .w_full()
                    .h(px(40.))
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(c.border)
                    .child(
                        crate::ui::components::button::icon_action_with_hover(
                            c, "settings-back", lucide_gpui::icon!(chevron_left), Some(c.surface_hover),
                        ).on_click(move |event, _, cx| {
                            if !event.standard_click() {
                                return;
                            }
                            let state = cx.global::<SettingsPageState>();
                            if state.tab == SettingsTab::Overview {
                                navigation::navigate_target(cx, back_target.clone());
                            } else if state.tab == SettingsTab::About && state.credits {
                                cx.update_global(|state: &mut SettingsPageState, _| state.credits = false);
                            } else if state.tab == SettingsTab::Plugins && state.selected_plugin_id.is_some() {
                                super::plugins::set_detail(None, cx);
                            } else {
                                super::tabs::select(SettingsTab::Overview, cx);
                            }
                        }),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_size(px(17.))
                            .line_height(px(23.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(title),
                    ),
            )
            .child(
                v_stack()
                    .flex_1()
                    .min_h(px(0.))
                    .min_w(px(0.))
                    .child(content),
            ),
    )
}
#[cfg(test)]
mod tests {
    use super::{PAGE_INSET_BOTTOM, PAGE_INSET_TOP, PAGE_INSET_X, RouteTarget, ThemeColors, page};
    use gpui::div;

    #[test]
    fn settings_page_reuses_route_page_insets() {
        use gpui::Styled;
        let colors = ThemeColors::new(0., None);
        let mut root = page(&colors, RouteTarget::from_pathname("/"), "Settings".into(), div(), gpui::px(1069.));
        let inset = &root.style().inset;
        assert_eq!(inset.left, Some(PAGE_INSET_X.into()));
        assert_eq!(inset.top, Some(PAGE_INSET_TOP.into()));
        assert_eq!(inset.bottom, Some(PAGE_INSET_BOTTOM.into()));
    }
}
