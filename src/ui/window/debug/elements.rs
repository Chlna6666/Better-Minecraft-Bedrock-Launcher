//! A retained element-inspection workspace, not a collection of Settings cards.
use super::{
    DebugView, devtools,
    state::{DebugInspectorSnapshot, DebugState, InspectorGeometry},
};
use crate::ui::components::{
    button, inspector, scroll::ScrollableElement as _, toast, tooltip::Tooltip,
};
use crate::ui::theme::ThemeColors;
use gpui::{prelude::FluentBuilder as _, *};

fn text(zh: bool, cn: &'static str, en: &'static str) -> &'static str {
    if zh { cn } else { en }
}

fn identity(entry: &DebugInspectorSnapshot) -> (&str, &str) {
    let source: &str = entry.source_location.as_ref();
    let basename = source.rsplit(['/', '\\']).next().unwrap_or(source);
    let label: &str = entry.selected_label.as_ref();
    let name = label
        .split_once(" global=")
        .and_then(|(_, path)| path.rsplit('.').next())
        .filter(|s| !s.is_empty())
        .unwrap_or(if basename.is_empty() { label } else { basename });
    (name, if basename.is_empty() { label } else { basename })
}

fn same_element(a: &DebugInspectorSnapshot, b: &DebugInspectorSnapshot) -> bool {
    a.selected_label == b.selected_label && a.source_location == b.source_location
}

fn command(c: &ThemeColors, id: &'static str, label: impl Into<SharedString>) -> Stateful<Div> {
    button::secondary_button(c, id, label)
        .h(px(32.))
        .px(px(10.))
}
fn ghost(c: &ThemeColors, id: &'static str, label: impl Into<SharedString>) -> Stateful<Div> {
    button::ghost_button(c, id, label).h(px(32.))
}

pub(super) fn workspace(
    c: &ThemeColors,
    zh: bool,
    width: Pixels,
    debug: &DebugState,
    archived: Option<&DebugInspectorSnapshot>,
    visual: &super::visual::VisualTools,
    cx: &mut Context<DebugView>,
) -> Div {
    let has_current = !debug.inspector.selected_label.is_empty();
    let toolbar = h_stack()
        .flex_none()
        .w_full()
        .min_w(px(0.))
        .min_h(px(46.))
        .py(px(7.))
        .gap(px(14.))
        .items_center()
        .justify_between()
        .flex_wrap()
        .border_b_1()
        .border_color(c.border)
        .child(
            h_stack()
                .min_w(px(0.))
                .gap(px(5.))
                .items_center()
                .flex_wrap()
                .when(cfg!(debug_assertions), |row| {
                    row.child(
                        button::command(c, "debug-pick-inspector", debug.inspector.picking)
                            .h(px(32.))
                            .px(px(10.))
                            .child(if debug.inspector.picking {
                                text(zh, "正在拾取", "Picking…")
                            } else {
                                text(zh, "拾取元素", "Pick element")
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.history_snapshot = None;
                                devtools::begin_main_window_pick(cx);
                                cx.notify();
                            })),
                    )
                    .when(debug.inspector.enabled, |row| {
                        row.child(
                            ghost(
                                c,
                                "debug-toggle-inspector",
                                text(zh, "结束检查", "End inspection"),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.history_snapshot = None;
                                devtools::toggle_main_window_inspector(cx);
                                cx.notify();
                            })),
                        )
                    })
                })
                .when(!cfg!(debug_assertions), |row| {
                    row.child(
                        div()
                            .text_size(px(12.))
                            .text_color(c.text_secondary)
                            .child(text(
                                zh,
                                "当前构建不提供元素拾取",
                                "Element picking unavailable in this build",
                            )),
                    )
                })
                .when(!debug.inspector_history.is_empty(), |row| {
                    row.child(
                        ghost(
                            c,
                            "debug-clear-history",
                            text(zh, "清空记录", "Clear history"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.update_global(|state: &mut DebugState, _| {
                                state.clear_inspector_history()
                            });
                            this.history_snapshot = None;
                            cx.notify();
                        })),
                    )
                }),
        )
        .child(visual.toolbar(c, zh, cx));
    let stack = width < px(650.);
    let narrow = width < px(900.);
    let mut rail = v_stack()
        .min_w(px(0.))
        .min_h(px(0.))
        .flex_none()
        .when(stack, |rail| rail.w_full().max_h(px(145.)).border_b_1())
        .when(!stack, |rail| {
            rail.w(px(if narrow { 192. } else { 245. }))
                .h_full()
                .border_r_1()
        })
        .border_color(c.border)
        .child(
            h_stack()
                .flex_none()
                .h(px(38.))
                .px(px(9.))
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(text(zh, "元素记录", "Elements")),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(c.text_muted)
                        .child(debug.inspector_history.len().to_string()),
                ),
        );
    let mut list = v_stack().w_full().min_w(px(0.)).gap(px(3.));
    if has_current {
        list = list.child(
            history_row(
                c,
                "debug-current-element",
                &debug.inspector,
                archived.is_none(),
                text(zh, "当前", "Current"),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.history_snapshot = None;
                cx.notify();
            })),
        );
    }
    for (index, entry) in debug.inspector_history.iter().enumerate().take(24) {
        if has_current && same_element(entry, &debug.inspector) {
            continue;
        }
        let entry = entry.clone();
        list = list.child(
            history_row(
                c,
                ("debug-history-item", index),
                &entry,
                archived.is_some_and(|s| same_element(s, &entry)),
                "",
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.history_snapshot = Some(entry.clone());
                cx.notify();
            })),
        );
    }
    rail = rail.child(
        div()
            .id("debug-history-scroll")
            .flex_1()
            .min_h(px(0.))
            .px(px(5.))
            .pb(px(8.))
            .overflow_y_scrollbar()
            .child(list),
    );
    let selection = archived.or(has_current.then_some(&debug.inspector));
    let inspector = if let Some(entry) = selection {
        let live = archived.is_none()
            && !entry.picking
            && entry.geometry.is_some()
            && cfg!(debug_assertions);
        selected(c, zh, entry, archived.is_some(), live, narrow).into_any_element()
    } else {
        v_stack()
            .size_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .items_center()
            .justify_center()
            .px(px(24.))
            .gap(px(7.))
            .child(
                div()
                    .text_size(px(17.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(text(zh, "未选中元素", "No element selected")),
            )
            .child(
                div()
                    .max_w(px(350.))
                    .text_center()
                    .text_size(px(13.))
                    .line_height(px(19.))
                    .text_color(c.text_secondary)
                    .child(if debug.inspector.picking {
                        text(
                            zh,
                            "在主窗口中点击需要检查的元素。",
                            "Click an element in the main window.",
                        )
                    } else {
                        text(
                            zh,
                            "点击工具栏的「拾取元素」，在主窗口选择要检查的界面。",
                            "Choose Pick element, then select an element in the main window.",
                        )
                    }),
            )
            .into_any_element()
    };
    v_stack()
        .flex_1()
        .w_full()
        .min_w(px(0.))
        .min_h(px(0.))
        .child(toolbar)
        .child(
            div()
                .flex_1()
                .min_h(px(0.))
                .min_w(px(0.))
                .flex()
                .when(stack, |row| row.flex_col())
                .child(rail)
                .child(div().flex_1().min_w(px(0.)).min_h(px(0.)).child(inspector)),
        )
}

fn history_row(
    c: &ThemeColors,
    id: impl Into<ElementId>,
    entry: &DebugInspectorSnapshot,
    active: bool,
    tag: &'static str,
) -> Stateful<Div> {
    let (name, detail) = identity(entry);
    button::selectable(c, id)
        .rounded(px(7.))
        .w_full()
        .min_w(px(0.))
        .py(px(8.))
        .px(px(9.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .when(active, |row| row.bg(c.surface_hover))
        .child(
            h_stack()
                .min_w(px(0.))
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(name.to_owned()),
                )
                .when(!tag.is_empty(), |row| {
                    row.child(
                        div()
                            .text_size(px(11.))
                            .text_color(c.text_secondary)
                            .child(tag),
                    )
                }),
        )
        .child(
            div()
                .min_w(px(0.))
                .truncate()
                .text_size(px(11.))
                .text_color(c.text_muted)
                .child(detail.to_owned()),
        )
}

fn property(c: &ThemeColors, label: &'static str, value: impl Into<SharedString>) -> Div {
    property_content(
        c,
        label,
        div()
            .flex_1()
            .min_w(px(0.))
            .text_size(px(13.))
            .line_height(px(19.))
            .whitespace_normal()
            .child(value.into()),
    )
}
fn property_content(c: &ThemeColors, label: &'static str, content: impl IntoElement) -> Div {
    h_stack()
        .min_h(px(32.))
        .min_w(px(0.))
        .w_full()
        .items_center()
        .gap(px(10.))
        .py(px(4.))
        .child(
            div()
                .w(px(86.))
                .flex_none()
                .text_size(px(12.))
                .text_color(c.text_secondary)
                .child(label),
        )
        .child(content)
}

fn geometry(c: &ThemeColors, g: InspectorGeometry, zh: bool, narrow: bool) -> Div {
    // GPUI supplies bounds and child extent, not resolved CSS margin/padding. This is a
    // labeled schematic, not an invented proportional layout or fabricated box measurements.
    let frame = v_stack()
        .w_full()
        .min_w(px(0.))
        .max_w(px(320.))
        .items_center()
        .gap(px(7.))
        .rounded(px(7.))
        .border_1()
        .border_color(c.border)
        .px(px(12.))
        .py(px(9.))
        .child(
            div()
                .text_size(px(12.))
                .text_color(c.text_secondary)
                .child(format!(
                    "{}  {:.0} × {:.0}",
                    text(zh, "边界", "Bounds"),
                    g.width,
                    g.height
                )),
        )
        .child(
            v_stack()
                .w_full()
                .min_h(px(56.))
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .bg(c.surface)
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(c.text_secondary)
                        .child(text(zh, "子元素内容范围", "Child extent")),
                )
                .child(
                    div()
                        .text_size(px(16.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("{:.0} × {:.0}", g.content_width, g.content_height)),
                ),
        );
    div().flex().when(narrow, |d|d.flex_col()).items_start().gap(px(12.)).w_full().min_w(px(0.))
        .child(frame)
        .child(v_stack().flex_1().min_w(px(0.)).gap(px(2.))
            .child(property(c,text(zh,"窗口坐标","Position"),format!("X {:.1}   Y {:.1}",g.x,g.y)))
            .child(div().text_color(c.text_muted).text_size(px(11.)).line_height(px(16.)).child(text(zh,"尺寸均为 DIP；示意不按比例。未测量 margin / padding。","Sizes in DIP, schematic not to scale. Margin / padding are not measured."))))
}

fn summary(e: &DebugInspectorSnapshot) -> String {
    let geometry = e
        .geometry
        .map(|g| {
            format!(
                "bounds={:.1}×{:.1} DIP @ {:.1},{:.1}\ncontent={:.1}×{:.1} DIP",
                g.width, g.height, g.x, g.y, g.content_width, g.content_height
            )
        })
        .unwrap_or_else(|| "geometry=unavailable".into());
    format!(
        "{}\nsource={}\n{}\nbackground={}\nborder={}\nopacity={}",
        e.selected_label,
        e.source_location,
        geometry,
        e.background_hex,
        e.border_hex,
        e.opacity
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "unavailable".into())
    )
}
fn copy(cx: &mut App, value: String) {
    cx.write_to_clipboard(ClipboardItem::new_string(value));
}

fn selected(
    c: &ThemeColors,
    zh: bool,
    e: &DebugInspectorSnapshot,
    archived: bool,
    live: bool,
    narrow: bool,
) -> Div {
    let (name, _) = identity(e);
    let full = summary(e);
    let source = e.source_location.to_string();
    let head = h_stack()
        .flex_none()
        .min_w(px(0.))
        .gap(px(8.))
        .items_center()
        .flex_wrap()
        .justify_between()
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(4.))
                .child(
                    div()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(name.to_owned()),
                )
                .child(
                    div()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(12.))
                        .text_color(c.text_secondary)
                        .child(e.selected_label.clone()),
                ),
        )
        .child(
            h_stack()
                .gap(px(4.))
                .flex_wrap()
                .child(
                    ghost(
                        c,
                        "debug-copy-selection",
                        text(zh, "复制属性", "Copy properties"),
                    )
                    .on_click(move |_, _, cx| copy(cx, full.clone())),
                )
                .when(!source.is_empty(), |row| {
                    row.child(
                        ghost(c, "debug-copy-source", text(zh, "复制来源", "Copy source"))
                            .on_click(move |_, _, cx| copy(cx, source.clone())),
                    )
                }),
        );
    let tag = if archived {
        text(zh, "历史快照 · 只读", "History snapshot · read-only")
    } else if e.picking {
        text(
            zh,
            "拾取预览 · 点击锁定",
            "Picking preview · click to select",
        )
    } else {
        text(zh, "实时检查", "Live inspection")
    };
    let none = text(zh, "无", "None");
    let unavailable = text(zh, "未采集", "Unavailable");
    let bg = if e.background_hex.is_empty() {
        if e.geometry.is_some() {
            none.into()
        } else {
            unavailable.into()
        }
    } else {
        e.background_hex.clone()
    };
    let border = if e.border_hex.is_empty() {
        if e.geometry.is_some() {
            none.into()
        } else {
            unavailable.into()
        }
    } else {
        e.border_hex.clone()
    };
    let opacity = e
        .opacity
        .map(|v| format!("{:.0}%", v * 100.))
        .unwrap_or_else(|| "—".into());
    let mut props = v_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(9.))
        .child(inspector::section_title(c, text(zh, "布局", "Layout")))
        .child(if let Some(g) = e.geometry {
            geometry(c, g, zh, narrow).into_any_element()
        } else {
            div()
                .text_size(px(12.))
                .text_color(c.text_secondary)
                .child(text(
                    zh,
                    "此元素没有可用的 Div 布局数据。",
                    "Div layout is unavailable for this element.",
                ))
                .into_any_element()
        });
    let bg_value = h_stack()
        .flex_1()
        .min_w(px(0.))
        .items_center()
        .flex_wrap()
        .gap(px(5.))
        .child(
            div()
                .min_w(px(100.))
                .text_size(px(13.))
                .whitespace_normal()
                .child(bg),
        )
        .when(live, |row| {
            row.children(
                ["#0ea5e9", "#22c55e", "#f97316", "#ef4444", "#111827"]
                    .into_iter()
                    .map(|hex| {
                        let color = crate::ui::theme::parse_hex_color(hex).unwrap_or(c.accent);
                        Tooltip::new(hex)
                            .attach(
                                button::selectable(
                                    c,
                                    SharedString::from(format!("debug-style-color-{hex}")),
                                )
                                .size(px(24.))
                                .rounded(px(6.))
                                .child(
                                    div()
                                        .size(px(20.))
                                        .rounded(px(5.))
                                        .bg(color)
                                        .border_1()
                                        .border_color(c.border),
                                ),
                            )
                            .on_click(move |_, _, cx| {
                                devtools::set_selected_element_background(cx, hex)
                            })
                    }),
            )
            .child(
                ghost(
                    c,
                    "debug-clear-selected-background",
                    text(zh, "清除", "Clear"),
                )
                .on_click(|_, _, cx| devtools::clear_selected_element_background(cx)),
            )
        });
    let opacity_value =
        h_stack()
            .flex_1()
            .min_w(px(0.))
            .items_center()
            .flex_wrap()
            .gap(px(5.))
            .child(div().w(px(48.)).text_size(px(13.)).child(opacity))
            .when(live, |row| {
                row.child(command(c, "debug-opacity-down", "−5%").h(px(28.)).on_click(
                    |_, _, cx| {
                        let o = cx.global::<DebugState>().inspector.opacity.unwrap_or(1.);
                        devtools::set_selected_element_opacity(cx, o - 0.05);
                    },
                ))
                .child(
                    command(c, "debug-opacity-up", "+5%")
                        .h(px(28.))
                        .on_click(|_, _, cx| {
                            let o = cx.global::<DebugState>().inspector.opacity.unwrap_or(1.);
                            devtools::set_selected_element_opacity(cx, o + 0.05);
                        }),
                )
            });
    props = props.child(
        inspector::field_group(c)
            .gap(px(3.))
            .child(
                h_stack()
                    .min_w(px(0.))
                    .items_center()
                    .justify_between()
                    .child(inspector::section_title(c, text(zh, "外观", "Appearance")))
                    .when(live, |row| {
                        row.child(
                            ghost(
                                c,
                                "debug-reset-selection-style",
                                text(zh, "恢复原始样式", "Restore original style"),
                            )
                            .on_click(move |_, _, cx| {
                                if devtools::reset_selected_element_styles(cx) {
                                    toast::success(
                                        cx,
                                        SharedString::from(text(
                                            zh,
                                            "已恢复样式",
                                            "Style restored",
                                        )),
                                    );
                                }
                            }),
                        )
                    }),
            )
            .child(property_content(
                c,
                text(zh, "背景", "Background"),
                bg_value,
            ))
            .child(property(c, text(zh, "边框", "Border"), border))
            .child(property_content(
                c,
                text(zh, "透明度", "Opacity"),
                opacity_value,
            )),
    );

    v_stack()
        .flex_1()
        .size_full()
        .min_w(px(0.))
        .min_h(px(0.))
        .px(px(18.))
        .pt(px(14.))
        .child(head)
        .child(
            div()
                .text_size(px(12.))
                .text_color(c.text_secondary)
                .py(px(7.))
                .child(tag),
        )
        .child(
            div()
                .id("debug-properties-scroll")
                .flex_1()
                .min_h(px(0.))
                .w_full()
                .min_w(px(0.))
                .overflow_y_scrollbar()
                .child(
                    v_stack()
                        .w_full()
                        .min_w(px(0.))
                        .gap(px(13.))
                        .pb(px(16.))
                        .child(
                            div()
                                .id("debug-element-source")
                                .text_size(px(12.))
                                .text_color(c.text_secondary)
                                .whitespace_normal()
                                .child(if e.source_location.is_empty() {
                                    unavailable.into()
                                } else {
                                    e.source_location.clone()
                                }),
                        )
                        .child(props),
                ),
        )
}
