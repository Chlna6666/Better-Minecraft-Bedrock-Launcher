use super::*;

impl View {
    pub(in super::super) fn obj_import_actions(
        &self,
        colors: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let busy = self.generator_busy();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                crate::ui::components::button::secondary_button(
                    colors,
                    "obj-workspace-export",
                    if busy {
                        t!("MapViewer.generator.render.converting")
                    } else {
                        t!("MapViewer.generator.render.export_structure")
                    },
                )
                .px(px(12.0))
                .py(px(7.0))
                .opacity(if self.generator.source.is_some() && !busy {
                    1.0
                } else {
                    0.45
                })
                .when(self.generator.source.is_some() && !busy, |button| {
                    button.on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.export_generator_obj(cx)),
                    )
                }),
            )
            .child(
                crate::ui::components::button::secondary_button(
                    colors,
                    "model-workspace-export",
                    t!("MapViewer.generator.render.export_model"),
                )
                .px(px(12.0))
                .py(px(7.0))
                .opacity(if self.generator.source.is_some() && !busy {
                    1.0
                } else {
                    0.45
                })
                .when(self.generator.source.is_some() && !busy, |button| {
                    button.on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.export_generator_model_file(cx)),
                    )
                }),
            )
    }

    pub(in super::super) fn generator_panel(
        &self,
        colors: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.generator_panel_page(
            colors,
            super::super::state::ImportInspectorPage::All,
            self.ui_state.right_panel_width,
            cx,
        )
    }

    pub(in super::super) fn generator_panel_page(
        &self,
        colors: &ThemeColors,
        page: super::super::state::ImportInspectorPage,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use super::super::state::ImportInspectorPage as Page;
        let compact = page != Page::All;
        let busy = self.generator_busy();

        div()
            .w_full()
            .when(compact, |panel| panel.flex_1())
            .when(!compact, |panel| panel.h_full())
            .min_w(px(0.0))
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .when(!compact, |panel| {
                panel.child(self.render_import_panel_header(
                    colors,
                    t!("MapViewer.generator.render.panel_title"),
                    cx,
                ))
            })
            .child(
                div()
                    .id(("generator_panel-page", page as usize))
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scrollbar()
                    .p(px(if compact { 10.0 } else { 14.0 }))
                    .flex()
                    .flex_col()
                    .gap(px(if compact { 8.0 } else { 12.0 }))
                    .when(page.includes(Page::Source), |panel| {
                        panel
                            .when(!compact, |panel| {
                                panel.child(inspector::section_title(
                                    colors,
                                    t!("MapViewer.generator.render.section_source"),
                                ))
                            })
                            .child(crate::ui::components::inspector::source_card(
                                colors,
                                "OBJ / MTL · glTF / GLB",
                                self.generator.source.as_deref(),
                                t!("MapViewer.generator.render.source_hint"),
                                crate::ui::components::button::secondary_button(
                                    colors,
                                    "obj-inspector-source",
                                    t!("MapViewer.generator.render.choose_model"),
                                )
                                .when(!busy, |button| {
                                    button.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| this.choose_generator_obj(cx)),
                                    )
                                })
                                .opacity(if busy {
                                    0.45
                                } else {
                                    1.0
                                }),
                            ))
                            .when(busy, |panel| {
                                panel.child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(colors.text_secondary)
                                        .child(t!(
                                            "MapViewer.generator.render.background_conversion_hint"
                                        )),
                                )
                            })
                            .when_some(self.generator.preview_size, |panel, size| {
                                panel.child(crate::ui::components::inspector::result_summary(
                                    colors,
                                    t!("MapViewer.generator.render.result_label"),
                                    t!(
                                        "MapViewer.generator.render.result_size",
                                        width = size[0],
                                        height = size[1],
                                        depth = size[2],
                                        note = if self.generator.preview_displayed_options
                                            == Some(self.generator.options)
                                        {
                                            String::new()
                                        } else {
                                            t!("MapViewer.generator.render.result_size_stale_note")
                                                .to_string()
                                        },
                                    ),
                                ))
                            })
                    })
                    .when(page.includes(Page::Placement), |panel| {
                        panel.child(self.render_import_height_with_width(colors, cx, width))
                    })
                    .when(
                        page.includes(Page::Shape) || page.includes(Page::Material),
                        |panel| panel.child(self.render_obj_parameters(colors, cx, page)),
                    ),
            )
            .into_any_element()
    }
}
