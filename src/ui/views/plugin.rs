pub(crate) mod elements;

use std::{sync::Arc, time::Duration};

use crate::ui::components::page_shell::{compact_chrome_extra, page_frame, page_panel, page_title};
use crate::ui::components::scroll::ScrollableElement as _;
use crate::ui::navigation::{self, RouteTarget};
use crate::ui::state::theme::ThemeState;
use crate::ui::views::plugin::elements::render_validated_view_tree;
use gpui::{
    Animation, AnimationExt, AnimationProperty, AnimationSpec, Context, Easing, FillMode,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, h_stack, px, v_stack,
};

pub struct PluginPageView {
    plugin_id: String,
    page_id: String,
    content: Option<Arc<bmcbl_plugin_runtime::ViewTree>>,
    animate_content: bool,
    _subscriptions: Vec<Subscription>,
    window_bounds: Option<Subscription>,
}

impl PluginPageView {
    pub fn new(plugin_id: String, page_id: String, cx: &mut Context<Self>) -> Self {
        crate::plugins::runtime::request_page_render(cx, &plugin_id, &page_id);
        Self {
            plugin_id,
            page_id,
            content: None,
            animate_content: !crate::core::ui_prefs::reduced_motion(),
            window_bounds: None,
            _subscriptions: vec![
                cx.observe_global::<crate::plugins::runtime::PluginRegistry>(|_, cx| cx.notify()),
                cx.observe_global::<ThemeState>(|_this, cx| {
                    cx.notify();
                }),
            ],
        }
    }
}

impl Render for PluginPageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.window_bounds.is_none() {
            self.window_bounds = Some(cx.observe_window_bounds(window, |_, _, cx| cx.notify()));
        }
        let now = window.animation_time();
        let theme = cx.global::<ThemeState>();
        let colors = theme.colors(now);
        let tool = matches!(
            navigation::current_route_target(cx),
            RouteTarget::Tool { .. }
        );

        let registry = cx.global::<crate::plugins::runtime::PluginRegistry>();
        let error = registry.cached_page_error(&self.plugin_id, &self.page_id);
        if let Some(tree) = registry.cached_page(&self.plugin_id, &self.page_id) {
            self.content = Some(tree);
        } else if error.is_none() {
            // Keep the input and visual track mounted during background re-renders.
            crate::plugins::runtime::request_page_render(cx, &self.plugin_id, &self.page_id);
        }
        let content = if let Some(error) = error {
            self.content = None;
            crate::ui::views::plugin::elements::fallback_panel(error.to_string()).into_any_element()
        } else if let Some(tree) = &self.content {
            let body =
                render_validated_view_tree(tree, &self.plugin_id, Some(&self.page_id), window, cx);
            if tool && self.animate_content {
                let enter = Animation::from_spec(
                    AnimationSpec::new(Duration::from_millis(180))
                        .ease(Easing::OutCubic)
                        .fill_mode(FillMode::Forwards),
                )
                .with_property(AnimationProperty::opacity(0.0, 1.0));
                div()
                    .w_full()
                    .child(body)
                    .with_visual_animation("plugin-content-ready", enter)
                    .expect("opacity is a presentation property")
                    .into_any_element()
            } else {
                body
            }
        } else {
            crate::ui::views::plugin::elements::loading_panel("正在加载插件页面...")
                .into_any_element()
        };

        if tool {
            let title: SharedString = crate::plugins::runtime::tool_pages(cx)
                .into_iter()
                .find(|page| page.plugin_id == self.plugin_id && page.page_id == self.page_id)
                .map(|page| {
                    page.navigation
                        .map_or(page.title, |entry| entry.label.into())
                })
                .unwrap_or_else(|| t!("TopNav.toolbox"));
            let viewport = window.viewport_size().width;
            let inset = crate::ui::components::tabs::section_content_inset(viewport);
            let back = crate::ui::components::button::icon_action(
                &colors,
                "plugin-tool-back",
                lucide_gpui::icon!(chevron_left),
            )
            .tab_stop(true)
            .on_click(|_, _, cx| navigation::navigate_target(cx, RouteTarget::Tools));
            page_frame(
                v_stack()
                    .size_full()
                    .min_h(px(0.))
                    .min_w(px(0.))
                    .pt(px(19.) + compact_chrome_extra(viewport))
                    .px(inset)
                    .gap(px(14.))
                    .on_key_down(|event: &gpui::KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            cx.stop_propagation();
                            navigation::navigate_target(cx, RouteTarget::Tools);
                        }
                    })
                    .child(
                        h_stack()
                            .items_center()
                            .gap(px(9.))
                            .flex_none()
                            .child(back)
                            .child(page_title(title)),
                    )
                    .child(
                        div()
                            .id("plugin-tool-page-scroll")
                            .flex_1()
                            .w_full()
                            .min_h(px(0.))
                            .overflow_y_scrollbar()
                            .child(h_stack().w_full().justify_center().child(
                                div().w_full().max_w(px(880.)).min_w(px(0.)).child(content),
                            )),
                    ),
            )
        } else {
            page_frame(
                page_panel(&colors).size_full().min_w(px(0.)).child(
                    div()
                        .id("plugin-page-scroll")
                        .size_full()
                        .min_h(px(0.))
                        .overflow_y_scrollbar()
                        .p(px(14.))
                        .child(content),
                ),
            )
        }
    }
}
