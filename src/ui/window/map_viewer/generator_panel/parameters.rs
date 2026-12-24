use super::*;

impl View {
    pub(super) fn render_obj_parameters(
        &self,
        colors: &ThemeColors,
        cx: &mut Context<Self>,
        page: super::super::state::ImportInspectorPage,
    ) -> Div {
        use super::super::state::ImportInspectorPage as Page;
        let compact = page != Page::All;
        let busy = self.generator_busy();
        div()
            .flex()
            .flex_col()
            .gap(px(if compact { 8.0 } else { 14.0 }))
            .when(page.includes(Page::Shape), |panel| {
                panel
                    .child(inspector::section_title(
                        colors,
                        t!("MapViewer.generator.parameters.section_target_size"),
                    ))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .line_height(px(18.0))
                            .text_color(colors.text_secondary)
                            .child(t!("MapViewer.generator.parameters.target_size_hint")),
                    )
                    .when(self.generator.preview_refresh_pending, |panel| {
                        panel.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(colors.text_secondary)
                                .child(t!("MapViewer.generator.parameters.size_updated_preparing")),
                        )
                    })
                    .child({
                        let changed_view = cx.entity().downgrade();
                        let committed_view = changed_view.clone();
                        let size = self.generator.options.longest_side_blocks;
                        let slider = Slider::new(
                            "obj-longest-side",
                            colors,
                            1.0,
                            384.0,
                            f32::from(size),
                            move |value, app| {
                                let next = value.round().clamp(1.0, 384.0) as u16;
                                if let Err(error) = changed_view.update(app, |this, cx| {
                                    if this.generator.options.longest_side_blocks != next {
                                        this.generator.options.longest_side_blocks = next;
                                        this.num_obj_size.sync(u32::from(next), cx);
                                        this.schedule_obj_live_preview(cx);
                                    }
                                }) {
                                    tracing::warn!(%error, "could not update OBJ size slider");
                                }
                            },
                        )
                        .width(px(245.0))
                        .on_commit(move |value, app| {
                            let next = value.round().clamp(1.0, 384.0) as u16;
                            if let Err(error) = committed_view.update(app, |this, cx| {
                                this.generator.options.longest_side_blocks = next;
                                this.num_obj_size.sync(u32::from(next), cx);
                                this.ensure_obj_live_preview(cx);
                                cx.notify();
                            }) {
                                tracing::warn!(%error, "could not apply OBJ size slider");
                            }
                        });

                        crate::ui::components::numeric_field::numeric_dimension_editor(
                            &self.num_obj_size,
                            colors,
                            t!("MapViewer.generator.parameters.unit_blocks"),
                            crate::ui::components::numeric_field::numeric_step_button(
                                colors,
                                "−",
                                !busy && size > 1,
                            )
                            .when(!busy && size > 1, |button| {
                                button.on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.set_obj_precision_size(size - 1, cx)
                                    }),
                                )
                            }),
                            crate::ui::components::numeric_field::numeric_step_button(
                                colors,
                                "+",
                                !busy && size < 384,
                            )
                            .when(!busy && size < 384, |button| {
                                button.on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.set_obj_precision_size(size + 1, cx)
                                    }),
                                )
                            }),
                            slider,
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(colors.text_secondary)
                                    .child(t!("MapViewer.generator.parameters.common_sizes")),
                            )
                            .child(div().flex_1())
                            .children([16_u16, 64, 128, 256].into_iter().map(|size| {
                                choice::chip(
                                    colors,
                                    format!("{size}"),
                                    self.generator.options.longest_side_blocks == size,
                                )
                                .when(!busy, |button| {
                                    button.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.set_obj_precision_size(size, cx)
                                        }),
                                    )
                                })
                            })),
                    )
                    .child(inspector::section_title(
                        colors,
                        t!("MapViewer.generator.parameters.section_fill_mode"),
                    ))
                    .child(
                        div()
                            .flex()
                            .gap(px(6.0))
                            .child(
                                choice::chip(
                                    colors,
                                    t!("MapViewer.generator.parameters.fill_surface"),
                                    self.generator.options.fill == ObjFill::Surface,
                                )
                                .when(!busy, |button| {
                                    button.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.generator.options.fill = ObjFill::Surface;
                                            this.start_obj_live_preview(cx);
                                            cx.notify();
                                        }),
                                    )
                                }),
                            )
                            .child(
                                choice::chip(
                                    colors,
                                    t!("MapViewer.generator.parameters.fill_solid"),
                                    self.generator.options.fill == ObjFill::Solid,
                                )
                                .when(!busy, |button| {
                                    button.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.generator.options.fill = ObjFill::Solid;
                                            this.start_obj_live_preview(cx);
                                            cx.notify();
                                        }),
                                    )
                                }),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .line_height(px(18.0))
                            .text_color(colors.text_secondary)
                            .child(t!("MapViewer.generator.parameters.fill_mode_hint")),
                    )
            })
            .when(page.includes(Page::Material), |panel| {
                panel
                    .child(inspector::section_title(
                        colors,
                        t!("MapViewer.generator.parameters.section_texture_alpha"),
                    ))
                    .child(
                        div().flex().flex_wrap().gap(px(6.0)).children(
                            [
                                (1_u8, t!("MapViewer.generator.parameters.alpha_keep_edges")),
                                (
                                    128,
                                    t!("MapViewer.generator.parameters.alpha_ignore_below_half"),
                                ),
                                (255, t!("MapViewer.generator.parameters.alpha_opaque_only")),
                            ]
                            .into_iter()
                            .map(|(alpha, label)| {
                                choice::chip(
                                    colors,
                                    label,
                                    self.generator.options.alpha_threshold == alpha,
                                )
                                .when(!busy, |button| {
                                    button.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _event, _window, cx| {
                                            this.generator.options.alpha_threshold = alpha;
                                            this.start_obj_live_preview(cx);
                                            cx.notify();
                                        }),
                                    )
                                })
                            }),
                        ),
                    )
                    .child(inspector::section_title(
                        colors,
                        t!("MapViewer.generator.parameters.section_alpha_background"),
                    ))
                    .child(
                        div().flex().flex_wrap().gap(px(6.0)).children(
                            [
                                (
                                    [255_u8; 3],
                                    t!("MapViewer.generator.parameters.color_white"),
                                ),
                                ([128_u8; 3], t!("MapViewer.generator.parameters.color_gray")),
                                ([0_u8; 3], t!("MapViewer.generator.parameters.color_black")),
                            ]
                            .into_iter()
                            .map(|(background, label)| {
                                choice::chip(
                                    colors,
                                    label,
                                    self.generator.options.background == background,
                                )
                                .when(!busy, |button| {
                                    button.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _event, _window, cx| {
                                            this.generator.options.background = background;
                                            this.start_obj_live_preview(cx);
                                            cx.notify();
                                        }),
                                    )
                                })
                            }),
                        ),
                    )
            })
    }
}
