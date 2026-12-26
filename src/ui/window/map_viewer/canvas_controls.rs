//! Controls shared by the map and the independent world editor.
use super::model::View;
use super::prelude::*;
use super::selection::MapTool;
use super::viewport::block_to_map_pixel;

pub(super) fn strip(c: &ThemeColors) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .flex_wrap()
        .gap(px(3.))
        .p(px(5.))
        .rounded(px(11.))
        .border_1()
        .border_color(c.border)
        .bg(c.paper)
        .shadow_md()
        .text_size(px(12.))
        .text_color(c.text_primary)
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
}

pub(super) fn command(
    c: &ThemeColors,
    label: impl Into<SharedString>,
    key: &'static str,
    active: bool,
) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .h(px(29.))
        .px(px(8.))
        .rounded(px(7.))
        .cursor_pointer()
        .font_weight(FontWeight::MEDIUM)
        .when(active, |el| el.bg(c.accent_wash).text_color(c.accent_text))
        .when(!active, |el| el.hover(|h| h.bg(c.surface_hover)))
        .child(label.into())
        .when(!key.is_empty(), |el| {
            el.child(
                div()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(c.border)
                    .px(px(4.))
                    .bg(c.surface)
                    .text_color(c.text_secondary)
                    .text_size(px(10.))
                    .child(key),
            )
        })
}

pub(super) fn hint(c: &ThemeColors, text: impl Into<SharedString>) -> Div {
    div()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .px(px(7.))
        .py(px(4.))
        .text_size(px(12.))
        .text_color(c.text_secondary)
        .child(text.into())
}

pub(super) fn dock(bar: Div) -> Div {
    div()
        .absolute()
        .bottom(px(12.))
        .left(px(10.))
        .right(px(10.))
        .flex()
        .justify_center()
        .child(bar)
}

pub(super) fn step(key: &str, shift: bool) -> Option<(usize, i32)> {
    let n = if shift { 16 } else { 1 };
    match key {
        "left" => Some((0, -n)),
        "right" => Some((0, n)),
        "up" => Some((2, -n)),
        "down" => Some((2, n)),
        "pageup" => Some((1, n)),
        "pagedown" => Some((1, -n)),
        _ => None,
    }
}

impl View {
    fn frame_map_selection(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.professional.selection else {
            return;
        };
        let b = selection.bounds();
        let span = |min: i32, max: i32| {
            (i64::from(max) - i64::from(min) + 1) as f32
                * block_to_map_pixel(16, self.active_layout)
        };
        let center = |min: i32, max: i32| {
            ((i64::from(min) + i64::from(max) + 1) * 8).clamp(i32::MIN as i64, i32::MAX as i64)
                as i32
        };
        let scale = (self.viewport.width / span(b.min_chunk_x, b.max_chunk_x))
            .min(self.viewport.height / span(b.min_chunk_z, b.max_chunk_z))
            * 0.7;
        self.viewport
            .zoom_at(Point::default(), scale / self.viewport.scale);
        self.center_viewport_on_block(
            center(b.min_chunk_x, b.max_chunk_x),
            center(b.min_chunk_z, b.max_chunk_z),
            cx,
        );
        cx.notify();
    }

    pub(super) fn handle_map_tool_key(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let mods = event.keystroke.modifiers;
        if self.ui_state.workspace() != Workspace::Map
            || mods.secondary()
            || mods.alt
            || self.context_menu.is_some()
            || self.ui_state.top_more_open
            || self.professional.paste_preview.is_some()
            || self.drag.is_some()
            || self.ui_state.dock_drag.is_some()
        {
            return false;
        }
        let key = event.keystroke.key.as_str();
        if let Some((axis, delta)) = step(key, mods.shift)
            && axis != 1
            && self.professional.selection.is_some()
        {
            self.nudge_map_selection(axis, delta, cx);
            return true;
        }
        if event.is_held || mods.modified() {
            return false;
        }
        match key {
            "1" => self.map_tool = MapTool::Browse,
            "2" => self.map_tool = MapTool::Select,
            "3" => self.map_tool = MapTool::Add,
            "4" => self.map_tool = MapTool::Paint,
            "f" => self.frame_map_selection(cx),
            _ => return false,
        }
        cx.notify();
        true
    }

    pub(super) fn render_map_controls(&self, c: &ThemeColors, cx: &mut Context<Self>) -> Div {
        use MapTool::*;
        let selection = self.visible_selection();
        let mut bar = strip(c);
        if self.right_selection_drag.is_some() {
            if let Some(s) = selection {
                bar = bar.child(hint(
                    c,
                    t!("MapViewer.controls.count", count = s.chunk_count()),
                ));
            }
            return dock(bar.child(hint(c, t!("MapViewer.controls.drag"))));
        }
        let wide = self.viewport.width >= 820.;
        for (tool, label, key) in [
            (Browse, t!("MapViewer.controls.browse"), "1"),
            (Select, t!("MapViewer.controls.select"), "2"),
            (Add, t!("MapViewer.controls.add"), "3"),
            (Paint, t!("MapViewer.controls.paint"), "4"),
        ] {
            bar = bar.child(
                command(c, label, if wide { key } else { "" }, self.map_tool == tool)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.map_focus_handle.focus(window, cx);
                            this.map_tool = tool;
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    ),
            );
        }
        let instruction = match self.map_tool {
            Browse if selection.is_some() => t!("MapViewer.controls.move_hint"),
            Browse => t!("MapViewer.controls.browse_hint"),
            Select => t!("MapViewer.controls.select_hint"),
            Add => t!("MapViewer.controls.add_hint"),
            Paint => t!("MapViewer.controls.paint_hint"),
        };
        if let Some(s) = selection {
            bar = bar.child(
                hint(c, t!("MapViewer.controls.count", count = s.chunk_count()))
                    .text_color(c.accent_text),
            );
            let action = |label: SharedString, key, run: fn(&mut View, &mut Context<View>)| {
                command(c, label, key, false).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.map_focus_handle.focus(window, cx);
                        run(this, cx);
                        cx.stop_propagation();
                    }),
                )
            };
            bar = bar
                .child(action(
                    t!("MapViewer.controls.focus"),
                    "F",
                    Self::frame_map_selection,
                ))
                .child(action(
                    t!("MapViewer.controls.copy"),
                    "Ctrl+C",
                    Self::copy_context_chunks,
                ))
                .when(s.is_rectangle(), |el| {
                    el.child(action("3D".into(), "", Self::frame_selection_in_3d))
                })
                .child(action(
                    t!("MapViewer.clear_selection"),
                    "Esc",
                    Self::clear_professional_selection,
                ));
        }
        dock(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.))
                .child(hint(c, instruction).rounded(px(7.)).bg(c.paper))
                .child(bar),
        )
    }
}
