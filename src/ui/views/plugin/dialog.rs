//! Shared modal viewport. A guest supplies ordinary controls and records; only
//! the records scroll. Unstructured dialogs retain the one-scroll-owner layout.
use std::hash::{DefaultHasher, Hash, Hasher};

use bmcbl_plugin_runtime::{LayoutDirection, ViewNode, ViewTree};
use gpui::{
    AnyElement, App, InteractiveElement, IntoElement, ParentElement, Pixels,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, div, point, px,
    v_stack,
};

use super::elements::{render_node, render_validated_view_tree};
use crate::ui::{components::scroll::ScrollableElement as _, theme::ThemeColors};

pub(crate) struct Body {
    controls: Option<AnyElement>,
    content: AnyElement,
    scroll: Option<ScrollHandle>,
}

impl Body {
    pub(crate) fn plain(content: AnyElement) -> Self {
        Self {
            controls: None,
            content,
            scroll: None,
        }
    }

    pub(crate) fn layout(self, id: SharedString, inset: Pixels) -> AnyElement {
        let mut pane = v_stack().flex_1().min_h(px(0.)).w_full().min_w(px(0.));
        if let Some(controls) = self.controls {
            pane = pane.child(
                div()
                    .flex_none()
                    .w_full()
                    .min_w(px(0.))
                    .px(inset)
                    .pt(px(4.))
                    .pb(px(10.))
                    .debug_selector(|| "plugin-dialog-toolbar".to_owned())
                    .child(controls),
            );
        }
        let mut scroll = div()
            .id(id)
            .flex_1()
            .w_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_y_scrollbar()
            .px(inset)
            .pt(px(4.))
            .pb(px(16.))
            .debug_selector(|| "plugin-dialog-viewport".to_owned());
        if let Some(handle) = self.scroll {
            scroll = scroll.track_scroll(&handle);
        }
        pane.child(scroll.child(self.content)).into_any_element()
    }
}

fn slots(tree: &ViewTree) -> Option<(u32, u32)> {
    let ViewNode::Container(root) = tree.nodes.get(tree.root as usize)? else {
        return None;
    };
    if root.style.direction != LayoutDirection::Column {
        return None;
    }
    let &[controls, list] = root.children.as_slice() else {
        return None;
    };
    if !matches!(tree.nodes.get(controls as usize)?, ViewNode::Container(_)) {
        return None;
    }
    let ViewNode::ItemList(body) = tree.nodes.get(list as usize)? else {
        return None;
    };
    let &[content] = body.items.as_slice() else {
        return None;
    };
    Some((controls, content))
}

// Page buttons identify the actual destination via their action value. Text
// edits identify a new query. Passive changes to counts, status or body rows
// must not move a reader who is following a live report.
fn control_state(nodes: &[ViewNode], root: u32, hasher: &mut impl Hasher) {
    match &nodes[root as usize] {
        ViewNode::Container(c) => {
            for &child in &c.children {
                control_state(nodes, child, hasher);
            }
        }
        ViewNode::ItemList(l) => {
            for &item in &l.items {
                control_state(nodes, item, hasher);
            }
        }
        ViewNode::Input(i) => {
            i.action_id.hash(hasher);
            i.value.hash(hasher);
        }
        ViewNode::Select(s) => {
            s.action_id.hash(hasher);
            s.selected.hash(hasher);
        }
        ViewNode::Button(b) => {
            b.action_id.hash(hasher);
            b.action_value.hash(hasher);
        }
        _ => {}
    }
}

pub(crate) fn render(
    tree: &ViewTree,
    plugin: &str,
    page: &str,
    window: &mut Window,
    cx: &mut App,
    colors: ThemeColors,
) -> Body {
    let Some((header, content)) = slots(tree) else {
        return Body::plain(render_validated_view_tree(
            tree,
            plugin,
            Some(page),
            window,
            cx,
        ));
    };
    let mut hasher = DefaultHasher::new();
    control_state(&tree.nodes, header, &mut hasher);
    let revision = hasher.finish();
    let state = window.use_keyed_state(
        SharedString::from(format!("plugin-dialog-list/{plugin}/{page}")),
        cx,
        |_, _| (revision, ScrollHandle::new()),
    );
    if state.read(cx).0 != revision {
        state.update(cx, |(old, handle), _| {
            *old = revision;
            handle.set_offset(point(px(0.), px(0.)));
        });
    }
    let handle = state.read(cx).1.clone();
    let mut slot = |idx| {
        render_node(
            &tree.nodes,
            idx,
            plugin,
            Some(page),
            window,
            cx,
            colors,
            &[],
            None,
        )
    };
    Body {
        controls: Some(slot(header)),
        content: slot(content),
        scroll: Some(handle),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::state::theme::ThemeState;
    use bmcbl_plugin_runtime::{
        Align, ButtonNode, ContainerNode, ListNode, SpacerNode, TextSizeToken, ViewStyle,
    };
    use gpui::{Context, Render, ScrollDelta, ScrollWheelEvent, TestAppContext, size};

    fn tree() -> ViewTree {
        let style = ViewStyle {
            direction: LayoutDirection::Column,
            align: Align::Start,
            gap: 0,
            padding: 0,
            color: None,
            background: None,
            text_size: TextSizeToken::Body,
            emphasis: false,
            full_width: true,
            corner_radius: None,
        };
        let container = |children| {
            ViewNode::Container(ContainerNode {
                children,
                style: style.clone(),
            })
        };
        ViewTree {
            root: 0,
            nodes: vec![
                container(vec![1, 3]),
                container(vec![2]),
                ViewNode::Button(ButtonNode {
                    label: "下一页".into(),
                    action_id: "page".into(),
                    action_value: Some("1".into()),
                    style: style.clone(),
                }),
                ViewNode::ItemList(ListNode {
                    items: vec![4],
                    style: style.clone(),
                }),
                ViewNode::Spacer(SpacerNode { size: 1800 }),
            ],
        }
    }
    struct Fixture {
        tree: ViewTree,
        scroll: Option<ScrollHandle>,
    }
    impl Render for Fixture {
        fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let colors = ThemeColors::new(0., None);
            let panel = render(&self.tree, "fixture", "report", w, cx, colors);
            self.scroll = panel.scroll.clone();
            v_stack()
                .size_full()
                .child(
                    div()
                        .h(px(50.))
                        .flex_none()
                        .debug_selector(|| "modal-title".into()),
                )
                .child(panel.layout("modal-list".into(), px(18.)))
        }
    }
    #[gpui::test]
    fn scrolling_long_records_leaves_controls_fixed_and_new_query_returns_to_first_row(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| cx.set_global(ThemeState::default()));
        let (view, visual) = cx.add_window_view(|_, _| Fixture {
            tree: tree(),
            scroll: None,
        });
        for (width, height) in [(720., 560.), (480., 360.)] {
            visual.simulate_resize(size(px(width), px(height)));
            let handle = visual.update(|_, cx| view.read(cx).scroll.clone().unwrap());
            let controls = visual.debug_bounds("plugin-dialog-toolbar").unwrap();
            let title = visual.debug_bounds("modal-title").unwrap();
            let body = handle.bounds();
            assert!(body.top() >= controls.bottom() && body.bottom() <= px(height) + px(1.));
            let extent = handle.max_offset().height;
            assert!(extent > px(100.));
            visual.simulate_event(ScrollWheelEvent {
                position: body.center(),
                delta: ScrollDelta::Pixels(point(px(0.), -extent)),
                ..Default::default()
            });
            assert!(handle.offset().y < px(-50.));
            visual.run_until_parked();
            assert_eq!(
                visual.debug_bounds("plugin-dialog-toolbar").unwrap(),
                controls
            );
            assert_eq!(visual.debug_bounds("modal-title").unwrap(), title);
            visual.update(|_, cx| {
                view.update(cx, |view, cx| {
                    if let ViewNode::Button(b) = &mut view.tree.nodes[2] {
                        b.action_value = Some(format!("{width}"));
                    }
                    cx.notify();
                })
            });
            visual.run_until_parked();
            assert_eq!(handle.offset().y, px(0.));
        }
    }
}
