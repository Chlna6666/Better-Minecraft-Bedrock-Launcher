use super::*;

impl View {
    pub(in super::super) fn image_import_actions(
        &self,
        colors: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let busy = self.image_generator_busy();
        div().flex().flex_wrap().gap(px(8.0)).child(
            crate::ui::components::button::secondary_button(
                colors,
                "image-workspace-export",
                if busy {
                    t!("MapViewer.generator.image_generator.render.processing")
                } else {
                    t!("MapViewer.generator.image_generator.render.export_mcstructure")
                },
            )
            .opacity(if self.image_generator.source.is_some() && !busy {
                1.0
            } else {
                0.45
            })
            .when(self.image_generator.source.is_some() && !busy, |button| {
                button.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.start_image_export(cx)),
                )
            }),
        )
    }

    pub(in super::super) fn image_generator_panel(
        &self,
        colors: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.image_generator_panel_page(
            colors,
            super::super::state::ImportInspectorPage::All,
            self.ui_state.right_panel_width,
            cx,
        )
    }

    pub(in super::super) fn image_generator_panel_page(
        &self,
        colors: &ThemeColors,
        page: super::super::state::ImportInspectorPage,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use super::super::state::ImportInspectorPage as Page;
        let compact = page != Page::All;
        let busy = self.image_generator_busy();

        div()
            .w_full()
            .when(compact,|panel|panel.flex_1())
            .when(!compact,|panel|panel.h_full())
            .min_w(px(0.0))
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .when(!compact,|panel|panel.child(self.render_import_panel_header(
                colors,
                t!("MapViewer.generator.image_generator.render.panel_title"),
                cx,
            )))
            .child(
                div()
                    .id(("image_generator_panel-page",page as usize))
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scrollbar()
                    .p(px(if compact{10.0}else{14.0}))
                    .flex()
                    .flex_col()
                    .gap(px(if compact{8.0}else{12.0}))
                    .when(page.includes(Page::Source), |panel|panel
                    .when(!compact,|panel|panel.child(inspector::section_title(
                        colors,
                        t!("MapViewer.generator.image_generator.render.section_source"),
                    )))
                    .child(crate::ui::components::inspector::source_card(
                        colors,
                        "IMAGE",
                        self.image_generator.source.as_deref(),
                        t!("MapViewer.generator.image_generator.render.source_hint"),
                        crate::ui::components::button::secondary_button(
                            colors,
                            "image-block-source",
                            t!("MapViewer.generator.image_generator.render.change_image"),
                        )
                        .when(!busy, |button| {
                            button.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.choose_generator_image(cx)),
                            )
                        })
                        .opacity(if busy { 0.45 } else { 1.0 }),
                    ))
                    .when(self.image_generator.preview_refresh_pending, |panel| {
                        panel.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(colors.text_secondary)
                                .child(t!(
                                    "MapViewer.generator.image_generator.render.parameters_updated_regenerating"
                                )),
                        )
                    })
                    .when_some(self.image_generator.preview_size, |panel, size| {
                        panel.child(crate::ui::components::inspector::result_summary(
                            colors,
                            t!("MapViewer.generator.image_generator.render.result_label"),
                            t!(
                                "MapViewer.generator.image_generator.render.result_size",
                                width = size[0],
                                height = size[1],
                                depth = size[2],
                            ),
                        ))
                    })
                    )
                    .when(page.includes(Page::Placement),|panel|panel.child(self.render_import_height_with_width(colors,cx,width)))
                    .when(page.includes(Page::Shape),|panel|panel
                    .when(!compact,|p|p.child(inspector::section_title(colors,t!("MapViewer.generator.image_generator.render.section_output_size"))))
                    .child(
                        crate::ui::components::inspector::field_group(colors)
                            .child(self.render_image_dimension(ImageAxis::Width, colors, cx))
                            .child(self.render_image_dimension(ImageAxis::Height, colors, cx)),
                    )
                    .child(crate::ui::components::inspector::result_summary(
                        colors,
                        t!("MapViewer.generator.image_generator.render.canvas_label"),
                        t!(
                            "MapViewer.generator.image_generator.render.canvas_size",
                            width = self.image_generator.options.width,
                            height = self.image_generator.options.height,
                        ),
                    ))
                    )
                    .when(page.includes(Page::Depth),|panel|panel
                        .child(self.render_image_dithering(colors,cx))
                        .child(self.render_image_depth_controls(colors,cx)))
                    .when(page.includes(Page::Material)||page.includes(Page::Sampling),|panel|panel
                        .child(self.render_image_appearance(colors,cx,page))),
            )
            .into_any_element()
    }
}
