use super::*;
use crate::ui::window::map_viewer::canvas_controls::{command, dock, hint, strip};
use gizmo::SelectionTransform::{Resize, ResizeMin, Translate};

impl World3dEditorView {
    pub(super) fn can_apply_area(&self) -> bool {
        self.selection.is_some()
            && !self.edit_busy
            && (self.tool == World3dTool::Clear || self.brush_material.is_some())
            && (self.tool != World3dTool::Replace || self.replace_source.is_some())
    }

    pub(super) fn nudge_selection(
        &mut self,
        axis: usize,
        delta: i32,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(selection) = self.selection else {
            return false;
        };
        if !(self.tool == World3dTool::Select || tool_area(self.tool))
            || self.selection_drag.is_some()
            || self.axis_drag.is_some()
            || self.look_drag.is_some()
            || self.brush_stroke.is_some()
            || self.inspector_resizing
            || self.map_import_pick_armed(cx)
        {
            return false;
        }
        let next = gizmo::transform_selection(selection, self.selection_transform, axis, delta);
        if next == selection {
            self.status = "已到选区或世界边界".into();
            self.status_kind = StatusKind::Warning;
        } else {
            self.selection = Some(next);
            self.selection_anchor = Some(if self.selection_transform == ResizeMin {
                next.max
            } else {
                next.min
            });
            self.update_target_scene();
            self.publish_selection_to_2d(cx);
            self.status = format!(
                "活动选区 · {} {} … {} · 方块未移动",
                ["X", "Y", "Z"][axis],
                next.min[axis],
                next.max[axis]
            )
            .into();
            self.status_kind = StatusKind::Info;
        }
        cx.notify();
        true
    }

    pub(super) fn render_axis_steps(&self, c: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let mut rows = div().flex().flex_col().gap(px(3.));
        for (axis, label, keys) in [(0, "X", "←  →"), (1, "Y", "PgDn  PgUp"), (2, "Z", "↑  ↓")]
        {
            let mut row = div().flex().items_center().gap(px(3.)).child(
                div()
                    .w(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.text_primary)
                    .child(label),
            );
            for (delta, title) in [(-16, "−16"), (-1, "−1"), (1, "+1"), (16, "+16")] {
                row = row.child(command(c, title, "", false).bg(c.surface).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.nudge_selection(axis, delta, cx);
                        cx.stop_propagation();
                    }),
                ));
            }
            rows =
                rows.child(row.child(div().flex_1().text_right().text_size(px(11.)).child(keys)));
        }
        rows
    }

    pub(super) fn render_controls(&self, c: &ThemeColors, cx: &mut Context<Self>) -> Div {
        use World3dTool::*;
        let guide = |text: SharedString| dock(strip(c).child(hint(c, text)));
        if self.map_import_pick_armed(cx) {
            return guide("点击方块定位 · Esc 取消定位".into());
        }
        if self.look_drag.is_some() {
            return guide("右键转向 · WASD 移动 · Space / Shift 升降".into());
        }
        if let Some(stroke) = self.brush_stroke.as_ref() {
            return guide(format!("{} 格 · 松开写入 · Esc 取消整笔", stroke.points.len()).into());
        }
        if self.axis_drag.is_some() || self.selection_drag.is_some() {
            return guide("滚轮缩放 · 松开保留范围 · Esc 撤回本次拖动".into());
        }
        if self.tool == Import {
            return guide(status_hint(self.tool));
        }
        let tool = |label: &'static str, key, kind| {
            command(c, label, key, false).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.focus.focus(window, cx);
                    this.set_tool(kind, false, Resize, cx);
                    cx.stop_propagation();
                }),
            )
        };
        let material = || {
            command(c, "选材质", "M", false).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.material_shortcut("m", window, cx);
                    cx.stop_propagation();
                }),
            )
        };
        let focus = || {
            command(c, "聚焦", "F", false).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focus.focus(window, cx);
                    this.frame_selection(cx);
                    cx.stop_propagation();
                }),
            )
        };
        let mut bar = strip(c);
        if self.tool == Navigate {
            bar = bar
                .child(hint(c, "右键转向 · WASD 移动 · 滚轮缩放"))
                .child(tool("框选", "2", Select))
                .when(self.selection.is_some(), |bar| bar.child(focus()));
        } else if matches!(self.tool, Brush | Place) {
            bar = bar
                .child(material())
                .child(hint(c, "指向方块按 Q 取样"))
                .child(hint(
                    c,
                    if self.tool == Brush {
                        "左键涂刷 · 松开写入"
                    } else {
                        "左键在目标面放置"
                    },
                ));
        } else if self.tool == Replace && self.replace_source.is_none() {
            bar = bar.child(hint(c, "先点击要替换的方块 · Shift 拖动设置范围"));
        } else if self.selection.is_none() {
            let prompt = if self.tool == Replace {
                "按住 Shift 拖出替换范围"
            } else if self.tool == Select && self.select_single {
                "单击选择一个方块 · Shift 点击另一角扩展"
            } else {
                "左键拖出范围，或点一个角再 Shift 点击对角"
            };
            bar = bar.child(hint(c, prompt));
        } else {
            for (label, key, transform) in [
                ("平移", "G", Translate),
                ("上界", "R", Resize),
                ("下界", "Shift+R", ResizeMin),
            ] {
                bar = bar.child(
                    command(c, label, key, self.selection_transform == transform).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.focus.focus(window, cx);
                            this.change_selection_transform(transform, cx);
                            cx.stop_propagation();
                        }),
                    ),
                );
            }
            bar = bar.child(focus());
            if self.tool == Select {
                bar = bar
                    .child(tool("填充", "5", Fill))
                    .child(tool("替换", "7", Replace));
            } else if self.tool != Clear && self.brush_material.is_none() {
                bar = bar.child(material());
            } else if !self.right_panel_open && self.can_apply_area() {
                let action = match self.tool {
                    Fill => "填充",
                    Ellipsoid => "填充椭球",
                    Replace => "替换",
                    _ => "清空方块",
                };
                let label = format!("确认{action} · {} 个选框", self.extra_selections.len() + 1);
                bar = bar.child(
                    command(c, label, "Enter", true)
                        .when(self.tool == Clear, |el| el.text_color(c.danger))
                        .id("apply-area-on-canvas")
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.material_picker.read(cx).is_focused(window, cx) {
                                this.material_picker
                                    .update(cx, |picker, cx| picker.cancel(window, cx));
                                return;
                            }
                            this.focus.focus(window, cx);
                            this.commit_tool(cx);
                            cx.stop_propagation();
                        })),
                );
            } else {
                bar = bar.child(hint(c, status_hint(self.tool)));
            }
            let tip = if self.selection_transform == Translate {
                "只移动活动框 · ← → X · ↑ ↓ Z · PgUp / PgDn Y · Shift ×16"
            } else {
                "拖动轴或用方向键 / PgUp / PgDn 微调 · Shift ×16"
            };
            return dock(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .child(hint(c, tip).rounded(px(7.)).bg(c.paper))
                    .child(bar),
            );
        }
        dock(bar)
    }
}
