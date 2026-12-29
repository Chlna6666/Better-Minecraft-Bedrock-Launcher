//! Generic opt-in native desktop workspace for any plugin using the common SDK.
//! The ordinary WIT tree preserves binary compatibility with existing plugins.
use gpui::FluentBuilder as _;
use bmcbl_plugin_runtime::{ButtonNode, TextNode, ThemeToken, ViewNode, ViewTree};
use std::{cell::Cell, rc::Rc};
use gpui::{AnyElement, App, AppContext, Bounds, Empty, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Window, div, h_stack, px, v_stack};
use crate::plugins::manifest::WorkspaceLayout;
use crate::ui::components::{button::{command_with_hover, ghost_control}, scroll::ScrollableElement as _,
    split_pane::{SplitPaneAxis, split_handle, splitter_line}};
use crate::ui::theme::ThemeColors;
use super::elements::{render_multiline_input, render_node};

fn is_empty(tree: &ViewTree, index: u32) -> bool {
    children(tree,index).is_some_and(|c|c.is_empty())
}
fn children(tree: &ViewTree, index: u32) -> Option<&[u32]> {
    match tree.nodes.get(index as usize)? {
        ViewNode::Container(c) => Some(&c.children),
        _ => None,
    }
}

/// This layout is explicitly opted into by package manifest metadata; malformed
/// workspace trees degrade to the normal page renderer, not panic.
pub(super) fn valid_workspace(tree: &ViewTree) -> bool {
    let Some(root) = children(tree, tree.root) else { return false; };
    if root.len() != 4 { return false; }
    let Some(side) = children(tree, root[1]) else { return false; };
    let Some(detail) = children(tree, root[2]) else { return false; };
    (side.is_empty() || side.len() == 3) && detail.len() == 3
}
struct TableScrollState {
    handle: ScrollHandle,
    selected: Option<(String, usize)>,
}

struct WorkspaceRenderer<'a> {
    tree: &'a ViewTree,
    plugin: &'a str,
    page: &'a str,
    options: &'a WorkspaceLayout,
    colors: ThemeColors,
    table_width: f32,
}
impl WorkspaceRenderer<'_> {
    fn node(&self, index: u32, w: &mut Window, cx: &mut App) -> AnyElement {
        render_node(&self.tree.nodes, index, self.plugin, Some(self.page), w, cx,
            self.colors, &self.options.multiline_inputs, None)
    }

    fn side_item(&self, index: u32, w: &mut Window, cx: &mut App) -> AnyElement {
        let ViewNode::Button(ButtonNode { label, action_id, action_value, style }) =
            &self.tree.nodes[index as usize] else { return self.node(index, w, cx); };
        let (title, subtitle) = label.split_once('\n').unwrap_or((label, ""));
        let selected = style.background == Some(ThemeToken::Accent);
        let c = &self.colors;
        let id = format!("workspace-item-{}-{}-{action_id}-{index}", self.plugin, self.page);
        let mut item = ghost_control(c, gpui::SharedString::from(id))
            .w_full().h(px(if w.viewport_size().height < px(680.) { 48. } else { 56. })).px(px(10.)).justify_start()
            .child(v_stack().w_full().min_w(px(0.)).gap(px(3.))
                .child(div().w_full().truncate().font_weight(FontWeight::MEDIUM)
                    .text_color(if selected { c.accent_text } else { c.text_primary })
                    .child(title.to_owned()))
                .child(div().w_full().truncate().text_size(px(11.))
                    .text_color(c.text_secondary).child(subtitle.to_owned())));
        if selected { item = item.bg(c.accent_wash); }
        let plugin = self.plugin.to_owned();
        let page = self.page.to_owned();
        let action = action_id.clone();
        let value = action_value.clone();
        item.on_click(move |event, _, cx| {
            if event.standard_click() {
                crate::plugins::runtime::dispatch_plugin_action(
                    cx, plugin.clone(), Some(page.clone()), action.clone(), value.clone(),
                );
            }
        }).into_any_element()
    }

    fn table_cells(&self, row: &[&str], heading: bool) -> gpui::Div {
        let mut result = h_stack().w_full().min_w(px(0.)).items_center().gap(px(12.));
        for (i, col) in self.options.table_columns.iter().enumerate() {
            if col.hide_below.is_some_and(|min| self.table_width < f32::from(min)) { continue; }
            let text = if heading { col.title.as_str() } else { row.get(i).copied().unwrap_or("") };
            let muted = heading || col.width.is_some();
            let cell = div().min_w(px(0.)).truncate()
                .text_size(px(if heading { 12. } else { 13. }))
                .text_color(if muted { self.colors.text_secondary } else { self.colors.text_primary })
                .child(text.to_owned());
            result = result.child(match col.width {
                Some(width) => cell.w(px(f32::from(width))).flex_none(),
                None => cell.flex_1(),
            });
        }
        result
    }

    fn table_item(&self, index: u32, w: &mut Window, cx: &mut App) -> AnyElement {
        let ViewNode::Button(ButtonNode { label, action_id, action_value, style }) =
            &self.tree.nodes[index as usize] else { return self.node(index, w, cx); };
        let cells: Vec<_> = label.split('\t').collect();
        if cells.len() != self.options.table_columns.len() {
            return self.side_item(index, w, cx);
        }
        let id = format!("workspace-table-row-{}-{}-{action_id}-{}", self.plugin, self.page,
            action_value.as_deref().unwrap_or(""));
        let selected = style.background == Some(ThemeToken::Accent);
        let id = gpui::SharedString::from(id);
        let base = if selected {
            // Install the selected hover fill once; GPUI rejects duplicate hover styles.
            command_with_hover(&self.colors, id, false, Some(self.colors.accent_wash))
                .bg(self.colors.accent_wash)
        } else {
            ghost_control(&self.colors, id)
        };
        let item = base.w_full().h(px(if self.options.stacked_table { 32. } else { 34. }))
            .rounded(px(5.)).px(px(10.)).justify_start().child(self.table_cells(&cells, false));
        let plugin = self.plugin.to_owned();
        let page = self.page.to_owned();
        let action = action_id.clone();
        let value = action_value.clone();
        let item = item.on_click(move |event, _, cx| {
            if event.standard_click() {
                crate::plugins::runtime::dispatch_plugin_action(cx, plugin.clone(), Some(page.clone()), action.clone(), value.clone());
            }
        });
        div().w_full().border_b_1().border_color(self.colors.border).child(item).into_any_element()
    }

    /// A document title has a real measured text viewport, not a character cap.
    /// The unabridged name remains accessible in the shared tooltip.
    fn toolbar(&self, index: u32, w: &mut Window, cx: &mut App) -> AnyElement {
        if self.options.stacked_table
            && let Some(items) = children(self.tree, index)
            && let Some(&first) = items.first()
            && let Some(meta) = children(self.tree, first)
            && let [title_index, subtitle_index] = meta
            && let ViewNode::Text(TextNode { text: title, .. }) = &self.tree.nodes[*title_index as usize]
            && let ViewNode::Text(TextNode { text: subtitle, .. }) = &self.tree.nodes[*subtitle_index as usize] {
            let title_id = SharedString::from(format!("workspace-document-title-{}-{}", self.plugin, self.page));
            let name = crate::ui::components::tooltip::Tooltip::new(title.clone()).attach(
                div().id(title_id).min_w(px(0.)).w_full().truncate()
                    .font_weight(FontWeight::SEMIBOLD).text_size(px(14.)).child(title.clone()));
            let mut toolbar = h_stack().w_full().min_w(px(0.)).items_center().gap(px(8.))
                .child(v_stack().min_w(px(0.)).flex_1().gap(px(2.))
                    .child(name)
                    .child(div().w_full().min_w(px(0.)).truncate().text_size(px(11.))
                        .text_color(self.colors.text_secondary).child(subtitle.clone())));
            for &item in &items[1..] {
                toolbar = toolbar.child(div().flex_none().child(self.node(item, w, cx)));
            }
            return toolbar.into_any_element();
        }
        self.node(index, w, cx)
    }

    fn table_toolbar(&self, index: u32, w: &mut Window, cx: &mut App) -> AnyElement {
        render_node(&self.tree.nodes, index, self.plugin, Some(self.page), w, cx, self.colors,
            &self.options.multiline_inputs, Some(px(160.)))
    }

    /// Scroll only when the selected identity/position changes, not on every edit
    /// or wheel event. GPUI performs nearest-edge reveal during its existing prepaint.
    fn scrolling_table(&self, slots: &[u32], header: AnyElement, footer: AnyElement,
        w: &mut Window, cx: &mut App) -> gpui::Div {
        let items = children(self.tree, slots[1]).expect("validated list container");
        let selected = items.iter().enumerate().find_map(|(i, node)| {
            if let ViewNode::Button(button) = &self.tree.nodes[*node as usize]
                && button.style.background == Some(ThemeToken::Accent) {
                return Some((button.action_value.clone().unwrap_or_else(|| button.action_id.clone()), i));
            }
            None
        });
        let key = SharedString::from(format!("workspace-table-scroll-{}-{}", self.plugin, self.page));
        let state = w.use_keyed_state(key.clone(), cx, |_, _| TableScrollState {
            handle: ScrollHandle::new(), selected: None,
        });
        if state.read(cx).selected != selected {
            state.update(cx, |state, _| {
                if let Some((_, position)) = &selected { state.handle.scroll_to_item(*position); }
                state.selected = selected;
            });
        }
        let handle = state.read(cx).handle.clone();
        let mut list = v_stack().id(key).w_full().min_w(px(0.)).min_h(px(0.)).flex_1()
            .gap(px(0.)).px(px(12.)).overflow_y_scrollbar().track_scroll(&handle);
        for &item in items { list = list.child(self.table_item(item, w, cx)); }
        v_stack().size_full().min_h(px(0.)).min_w(px(0.))
            .child(div().w_full().flex_none().px(px(12.)).py(px(4.)).child(header))
            .child(div().w_full().flex_none().border_b_1().border_color(self.colors.border)
                .px(px(22.)).h(px(28.)).flex().items_center().child(self.table_cells(&[], true)))
            .child(list)
            .child(div().w_full().flex_none().border_t_1().border_color(self.colors.border)
                .px(px(12.)).py(px(4.)).child(footer))
    }

    fn comparison(&self, cols: &[u32], w: &mut Window, cx: &mut App) -> gpui::Div {
        let mut panels = h_stack().w_full().min_h(px(0.)).min_w(px(0.)).flex_1();
        for (position, column) in cols.iter().enumerate() {
            let slots = children(self.tree, *column).expect("validated comparison");
            let id = SharedString::from(format!("workspace-comparison-{}-{}-{position}", self.plugin, self.page));
            let header = self.node(slots[0], w, cx);
            let mut panel = v_stack().flex_1().min_w(px(0.)).min_h(px(0.)).h_full()
                .px(px(12.)).pb(px(6.)).gap(px(6.))
                .child(div().flex_none().w_full().child(header));
            let body = match &self.tree.nodes[slots[1] as usize] {
                ViewNode::Input(input) if self.options.multiline_inputs.iter().any(|prefix| input.action_id.starts_with(prefix)) => {
                    div().w_full().flex_1().min_h(px(0.)).min_w(px(0.))
                        .child(render_multiline_input(input, self.plugin, Some(self.page), w, cx, &self.colors, true)).into_any_element()
                }
                _ => div().id(id).w_full().flex_1().min_h(px(0.)).min_w(px(0.))
                    .overflow_y_scrollbar().child(self.node(slots[1], w, cx)).into_any_element(),
            };
            panel = panel.child(body);
            if !is_empty(self.tree, slots[2]) {
                panel = panel.child(div().w_full().flex_none().child(self.node(slots[2], w, cx)));
            }
            if position != 0 {
                panels = panels.child(splitter_line(SplitPaneAxis::Horizontal, self.colors.border));
            }
            panels = panels.child(panel);
        }
        panels
    }

    fn pane(&self, index: u32, sidebar: bool, w: &mut Window, cx: &mut App) -> gpui::Div {
        let slots = children(self.tree, index).unwrap();
        let header = if sidebar {
            let available = px(if self.options.table_columns.is_empty() {
                (w.viewport_size().width / px(1.) * 0.29).clamp(210., 370.) - 26.
            } else { (self.table_width * 0.34).clamp(100., 160.) });
            render_node(&self.tree.nodes, slots[0], self.plugin, Some(self.page), w, cx,
                self.colors, &self.options.multiline_inputs, Some(available))
        } else { self.node(slots[0], w, cx) };
        let footer = self.node(slots[2], w, cx);
        if sidebar && self.options.stacked_table && !self.options.table_columns.is_empty()
            && children(self.tree, slots[1]).is_some() {
            return self.scrolling_table(slots, header, footer, w, cx);
        }
        if !sidebar && self.options.stacked_table {
            if let Some(cols) = children(self.tree, slots[1]).filter(|cols| cols.len() == 2 && cols.iter().all(|i| children(self.tree, *i).is_some_and(|slots| slots.len() == 3))) {
                let mut pane = v_stack().size_full().min_w(px(0.)).min_h(px(0.));
                if !is_empty(self.tree, slots[0]) {
                    pane = pane.child(div().w_full().flex_none().px(px(12.)).py(px(4.)).child(header));
                }
                pane = pane.child(self.comparison(cols, w, cx));
                if !is_empty(self.tree, slots[2]) {
                    pane = pane.child(div().w_full().flex_none().px(px(12.)).py(px(4.)).child(footer));
                }
                return pane;
            }
        }
        let body = if sidebar {
            if let Some(items) = children(self.tree, slots[1]) {
                let table = !self.options.table_columns.is_empty();
                let mut list = v_stack().w_full().gap(px(if table { 0. } else { 3. }));
                for &i in items {
                    list = list.child(if table { self.table_item(i, w, cx) } else { self.side_item(i, w, cx) });
                }
                list.into_any_element()
            } else { self.node(slots[1], w, cx) }
        } else { self.node(slots[1], w, cx) };
        let id = gpui::SharedString::from(format!("workspace-pane-{}-{}-{sidebar}", self.plugin, self.page));
        let compact = w.viewport_size().height < px(680.);
        let pad_y = px(if self.options.stacked_table { 4. } else if compact { 7. } else { 10. });
        let mut pane = v_stack().size_full().min_h(px(0.)).min_w(px(0.));
        if !is_empty(self.tree, slots[0]) {
            pane = pane.child(div().w_full().flex_none().px(px(12.)).py(pad_y).child(header));
        }
        if sidebar && !self.options.table_columns.is_empty() {
            pane = pane.child(div().w_full().flex_none().border_b_1().border_color(self.colors.border)
                .px(px(22.)).h(px(28.)).flex().items_center().child(self.table_cells(&[], true)));
        }
        let center = !sidebar && self.options.centered_when_empty &&
            children(self.tree, children(self.tree, self.tree.root).expect("validated workspace")[1])
                .is_some_and(|items| items.is_empty());
        let body = if center {
            v_stack().min_h_full().w_full().justify_center().py(px(16.)).child(body).into_any_element()
        } else { body };
        pane = pane.child(div().id(id).min_h(px(0.)).min_w(px(0.)).w_full().flex_1()
            .overflow_y_scrollbar().px(px(12.)).pb(px(4.)).child(body));
        if !is_empty(self.tree, slots[2]) {
            pane = pane.child(div().w_full().flex_none().border_t_1().border_color(self.colors.border)
                .px(px(12.)).py(pad_y).child(footer));
        }
        pane
    }
}

pub(super) fn render_workspace(
    tree: &ViewTree, plugin: &str, page: &str, options: &WorkspaceLayout,
    colors: ThemeColors, window: &mut Window, cx: &mut App,
) -> (Option<AnyElement>, AnyElement) {
    let root = children(tree, tree.root).unwrap();
    let table = !options.table_columns.is_empty();
    let viewport = window.viewport_size().width / px(1.);
    let table_width = if options.stacked_table { viewport } else { (viewport * 0.48).clamp(285., 690.) };
    let r = WorkspaceRenderer { tree, plugin, page, options, colors, table_width };
    let toolbar = (!is_empty(tree, root[0])).then(|| r.toolbar(root[0], window, cx));
    let footer = (!is_empty(tree, root[3])).then(|| r.node(root[3], window, cx));
    let detail = r.pane(root[2], false, window, cx);
    let has_sidebar = !children(tree, root[1]).unwrap().is_empty();
    let empty_table_slots = children(tree, root[1]).filter(|slots| options.stacked_table && slots.len() == 3
        && children(tree, slots[1]).is_some_and(|items| items.is_empty()));
    let body = if let Some(slots) = empty_table_slots {
        // Keep the real search/filter tools in place; a no-match state needs no
        // empty table header, paging footer, or resize rail.
        v_stack().size_full().min_h(px(0.))
            .child(div().w_full().flex_none().px(px(12.)).py(px(4.)).child(r.table_toolbar(slots[0], window, cx)))
            .child(div().w_full().min_h(px(0.)).flex_1().child(detail))
            .into_any_element()
    } else if has_sidebar {
        let side = r.pane(root[1], true, window, cx);
        let width = if table { table_width } else { (viewport * 0.29).clamp(210., 370.) };
        let c = &colors;
        // Height is bounded by the middle region; no global page scrollbar.
        // At only extremely narrow widths, preserve both panes vertically.
        if options.stacked_table {
            stacked_split(plugin, page, side, detail, colors, window, cx).into_any_element()
        } else if window.viewport_size().width < px(640.) {
            v_stack().size_full().min_h(px(0.))
                .child(div().w_full().h(px(142.)).flex_none().bg(if table { c.bg } else { c.surface }).child(side))
                .child(splitter_line(SplitPaneAxis::Vertical, c.border))
                .child(div().w_full().min_h(px(0.)).flex_1().child(detail))
                .into_any_element()
        } else {
            h_stack().size_full().min_w(px(0.)).min_h(px(0.))
                .child(div().w(px(width)).h_full().flex_none().bg(if table { c.bg } else { c.surface }).child(side))
                .child(splitter_line(SplitPaneAxis::Horizontal, c.border))
                .child(div().h_full().min_w(px(0.)).flex_1().child(detail))
                .into_any_element()
        }
    } else {
        h_stack().size_full().min_h(px(0.)).justify_center()
            .child(div().w_full().max_w(px(if options.stacked_table { 1100. } else if options.centered_when_empty { 700. } else { 820. })).h_full().min_h(px(0.)).child(detail))
            .into_any_element()
    };
    let mut content = v_stack().size_full().min_h(px(0.)).min_w(px(0.))
        .child(div().w_full().min_h(px(0.)).flex_1().overflow_hidden().child(body));
    if let Some(footer) = footer {
        content = content.child(div().w_full().flex_none()
            .when(options.stacked_table, |s| s.border_t_1().border_color(colors.border).px(px(12.)))
            .pt(px(if options.stacked_table { 5. } else { 8. })).child(footer));
    }
    (toolbar, content.into_any_element())
}

#[derive(Clone)]
struct WorkspaceSplitDrag {
    key: SharedString,
    grab: Rc<Cell<Pixels>>,
}

/// Resize using measured child geometry; neither pane derives its height from the
/// window viewport. Dragging only invalidates this owner, preserving editor state.
fn stacked_split(plugin: &str, page: &str, side: gpui::Div, detail: gpui::Div,
    colors: ThemeColors, window: &mut Window, cx: &mut App) -> gpui::Div {
    let key = SharedString::from(format!("workspace-split-{plugin}-{page}"));
    let ratio = window.use_keyed_state(key.clone(), cx, |_, _| 0.55_f32);
    let value = *ratio.read(cx);
    let owner = window.current_view();
    let bounds: Rc<Cell<Option<(Bounds<Pixels>, Bounds<Pixels>, Bounds<Pixels>)>>> = Rc::default();
    let grab = Rc::new(Cell::new(px(3.)));
    let mut upper = div().min_h(px(0.)).w_full().flex_basis(px(0.)).overflow_hidden().child(side);
    upper.style().flex_grow = Some(value);
    let mut lower = div().min_h(px(0.)).w_full().flex_basis(px(0.)).overflow_hidden().child(detail);
    lower.style().flex_grow = Some(1. - value);
    let handle = split_handle(SplitPaneAxis::Vertical, colors.border)
        .id(SharedString::from(format!("{key}-handle"))).tab_index(0)
        .focus_visible(move |s| s.bg(colors.surface_hover))
        .on_mouse_down(MouseButton::Left, {
            let bounds = bounds.clone();
            let grab = grab.clone();
            move |event, _, _| {
                if let Some((_, handle, _)) = bounds.get() {
                    grab.set(event.position.y - handle.origin.y);
                }
            }
        })
        .on_drag(WorkspaceSplitDrag { key: key.clone(), grab }, |_, _, _, cx| cx.new(|_| Empty))
        .on_key_down({
            let ratio = ratio.clone();
            move |event, _, cx| {
                let delta = match event.keystroke.key.as_str() {
                    "up" => -0.05, "down" => 0.05, _ => return,
                };
                ratio.update(cx, |v, _| *v = (*v + delta).clamp(0.32, 0.72));
                cx.notify(owner);
                cx.stop_propagation();
            }
        });
    v_stack().size_full().min_w(px(0.)).min_h(px(0.))
        .on_children_prepainted({
            let bounds = bounds.clone();
            move |children, _, _| {
                if let [upper, handle, lower, ..] = children.as_slice() {
                    bounds.set(Some((*upper, *handle, *lower)));
                }
            }
        })
        .on_drag_move::<WorkspaceSplitDrag>(move |event, _, cx| {
            let drag = event.drag(cx);
            if drag.key != key { return; }
            if let Some((upper, _, lower)) = bounds.get() {
                let height = upper.size.height + lower.size.height;
                if height > px(0.) {
                    let value = ((event.event.position.y - drag.grab.get() - upper.origin.y) / height).clamp(0.32, 0.72);
                    if (value - *ratio.read(cx)).abs() > 0.002 {
                        ratio.update(cx, |r, _| *r = value);
                        cx.notify(owner);
                    }
                }
            }
        })
        .child(upper).child(handle).child(lower)
}
