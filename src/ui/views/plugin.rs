pub(crate) mod elements;
pub(crate) mod dialog;
mod workspace;

use std::{sync::Arc, time::Duration};

use crate::ui::components::page_shell::{detail_title, page_frame, page_panel};
use crate::ui::components::scroll::ScrollableElement as _;
use crate::ui::navigation::{self, RouteTarget};
use crate::ui::state::theme::ThemeState;
use crate::ui::views::plugin::elements::render_validated_view_tree;
use gpui::{
    Animation, AnimationExt, AnimationProperty, AnimationSpec, Context, Easing, FillMode,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, h_stack, px, v_stack,
};

/// Keep the installed list and catalog in sync after a local package operation.
pub(crate) fn observe_task(
    cx: &mut gpui::App, id: String, success: gpui::SharedString, failure: gpui::SharedString,
    completed: impl FnOnce(&mut gpui::App) + 'static,
) {
    let wait = gpui_tokio::Tokio::spawn_result(cx, async move {
        crate::tasks::task_manager::wait_for_task(&id).await.map_err(anyhow::Error::msg)
    });
    cx.spawn(async move |cx| {
        let result = wait.await;
        cx.update(|cx| match result {
            Ok(task) if task.status.as_ref() == "completed" => {
                crate::plugins::runtime::reload_plugins(cx);
                completed(cx);
                crate::ui::components::toast::success(cx, success);
            }
            Ok(task) => { crate::ui::components::toast::error(cx,
                format!("{failure}: {}", task.message.as_deref().unwrap_or(task.status.as_ref())).into()); }
            Err(error) => { crate::ui::components::toast::error(cx, format!("{failure}: {error}").into()); }
        })?;
        Ok::<(), anyhow::Error>(())
    }).detach();
}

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

        crate::plugins::runtime::track_page(window, cx, &self.plugin_id, &self.page_id);
        let registry = cx.global::<crate::plugins::runtime::PluginRegistry>();
        let error = registry.cached_page_error(&self.plugin_id, &self.page_id);
        if let Some(tree) = registry.cached_page(&self.plugin_id, &self.page_id) {
            self.content = Some(tree);
        } else if error.is_none() {
            // Keep the input and visual track mounted during background re-renders.
            crate::plugins::runtime::request_page_render(cx, &self.plugin_id, &self.page_id);
        }
        let layout = crate::plugins::runtime::plugin_manifest_snapshot(cx, &self.plugin_id)
            .and_then(|manifest| manifest.workspaces.get(&self.page_id).cloned());
        let workspace = tool && layout.is_some() && error.is_none()
            && self.content.as_deref().is_some_and(workspace::valid_workspace);
        let mut workspace_toolbar = None;
        let content = if let Some(error) = error {
            self.content = None;
            crate::ui::views::plugin::elements::fallback_panel(error.to_string()).into_any_element()
        } else if let Some(tree) = &self.content {
            let body = if workspace {
                let (toolbar, body) = workspace::render_workspace(
                    tree, &self.plugin_id, &self.page_id, layout.as_ref().unwrap(), colors, window, cx);
                workspace_toolbar = toolbar;
                body
            } else {
                render_validated_view_tree(tree, &self.plugin_id, Some(&self.page_id), window, cx)
            };
            if tool && self.animate_content && !workspace {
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
            let shell = v_stack()
                    .size_full()
                    .min_h(px(0.))
                    .min_w(px(0.))
                    .px(inset)
                    .gap(px(if workspace { 8. } else { 12. }))
                    .on_key_down(|event: &gpui::KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            cx.stop_propagation();
                            navigation::navigate_target(cx, RouteTarget::Tools);
                        }
                    })
                    .child(
                        h_stack()
                            .w_full().h(px(if workspace { 46. } else { 40. })).border_b_1().border_color(colors.border)
                            .items_center()
                            .gap(px(8.))
                            .flex_none()
                            .child(back)
                            .child(detail_title(title).flex_none())
                            .children(workspace_toolbar.map(|toolbar| div().flex_1().min_w(px(0.)).pl(px(12.)).child(toolbar))),
                    )
                    .child(if workspace {
                        div().size_full().min_w(px(0.)).min_h(px(0.)).flex_1().child(content).into_any_element()
                    } else {
                        div()
                            .id("plugin-tool-page-scroll")
                            .flex_1()
                            .w_full()
                            .min_h(px(0.))
                            .overflow_y_scrollbar()
                            .child(h_stack().w_full().justify_center().child(
                                div().w_full().max_w(px(880.)).min_w(px(0.)).child(content),
                            )).into_any_element()
                    });
            if workspace {
                crate::ui::components::page_shell::workspace_frame(shell)
            } else {
                page_frame(shell)
            }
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
