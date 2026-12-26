use super::model::*;
use super::overlays::SlimeFarmSearchScopeSource;
use super::prelude::*;
use super::render_support::{
    gpu_backend_status_zh, localize_gpu_reason, resolved_backend_label_zh,
};
use super::selection::SelectionBound;
use crate::ui::components::icon::themed_icon;

impl View {
    pub(super) fn top_bar_snapshot(&self) -> MapTopBarSnapshot {
        MapTopBarSnapshot {
            width: self.viewport.width,
            mode: self.mode,
            y_layer: self.y_layer,
            zoom_percent: self.viewport.scale * 100.,
        }
    }

    pub(super) fn tool_stripe_snapshot(&self) -> MapToolStripeSnapshot {
        MapToolStripeSnapshot {
            workspace: self.ui_state.workspace(),
            world3d_editor_open: self.editor_is_open(),
        }
    }

    pub(super) fn menu_overlay_snapshot(&self) -> MapMenuOverlaySnapshot {
        MapMenuOverlaySnapshot {
            open: self.ui_state.top_more_open
                || self.context_menu.is_some()
                || self.player_workspace.item_context_menu.is_some(),
        }
    }

    pub(super) fn render_dock_drag_overlay(&self, cx: &mut Context<Self>) -> Div {
        div()
            .absolute()
            .inset_0()
            .occlude()
            .cursor(match self.ui_state.dock_drag.map(|drag| drag.drag) {
                Some(DockDrag::RightPanel) => CursorStyle::ResizeColumn,
                Some(DockDrag::BottomPanel) => CursorStyle::ResizeRow,
                None => CursorStyle::Arrow,
            })
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                if !event.dragging() {
                    this.release_pointer_captures(
                        "dock overlay mouse move without pressed button",
                        cx,
                    );
                    cx.stop_propagation();
                    return;
                }
                this.update_dock_drag(event.position, cx);
                cx.stop_propagation();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                    this.release_pointer_captures("dock overlay mouse up", cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                    this.release_pointer_captures("dock overlay mouse up out", cx);
                    cx.stop_propagation();
                }),
            )
            .on_scroll_wheel(|_event, _window, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, _window, cx| {
                    this.release_pointer_captures("dock overlay stale mouse down", cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _event: &MouseDownEvent, _window, cx| {
                    this.release_pointer_captures("dock overlay stale right mouse down", cx);
                    cx.stop_propagation();
                }),
            )
    }

    pub(super) fn render_menu_overlay(&self, colors: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let has_menu = self.ui_state.top_more_open
            || self.context_menu.is_some()
            || self.player_workspace.item_context_menu.is_some();
        div().absolute().inset_0().when(has_menu, |this| {
            this.child(self.menu_overlay_view.clone()).child(
                div()
                    .absolute()
                    .inset_0()
                    .when(self.ui_state.top_more_open, |this| {
                        this.child(self.render_top_more_menu(colors, cx))
                    })
                    .when_some(self.context_menu, |this, menu| {
                        this.child(self.render_context_menu(colors, menu, cx))
                    })
                    .when_some(self.player_workspace.item_context_menu, |this, menu| {
                        this.child(self.render_player_item_context_menu(colors, menu, cx))
                    }),
            )
        })
    }

    pub(super) fn render_workspace(
        &self,
        colors: &ThemeColors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        use crate::ui::animation::{section_entrance, SectionMotion};
        let page = self.ui_state.workspace();
        let secondary = match page {
            Workspace::Players => self.player_workspace.center as usize,
            Workspace::Map => 0,
            _ => self.ui_state.import_workspace_mode as usize,
        };
        let scene = section_entrance(window, "world-workspace", page as usize * 8 + secondary,
            SectionMotion { duration: Duration::from_millis(170), travel: 5., from_opacity: 0.68 });
        let tray = section_entrance(window, "world-utility",
            if self.ui_state.bottom_panel_open { 1 + self.ui_state.active_bottom_tab as usize } else { 0 },
            SectionMotion { duration: Duration::from_millis(145), travel: 0., from_opacity: 0.65 });
        let hosted=self.import_active() && self.world3d.import_controls_3d;
        let scene_body = if hosted {
            div().size_full().flex().flex_col().items_center().justify_center().gap(px(8.))
                .child("导入参数正在 3D 编辑器中操作")
                .child(div().text_size(px(12.)).text_color(colors.text_secondary).child("返回 3D 窗口，或关闭其导入面板后在这里继续。"))
        } else if self.import_active() {
            self.render_import_workspace(colors, cx)
        } else if self.player_active() {
            self.render_player_center_workspace(colors, cx)
        } else {
            self.render_world_stage(colors, cx)
        };
        let inspector = !hosted && self.ui_state.right_panel_open
            && (!self.import_active() || (self.import_has_source() && !self.ui_state.parameters_hidden));
        let compact = self.window_width <= super::layout::TOOLS_INSPECTOR_COMPACT_WIDTH;
        let layers = self.ui_state.tools_inspector_visible();
        let area = div().flex().flex_1().min_h(px(0.)).min_w(px(0.)).overflow_hidden()
            .when(self.ui_state.player_list_visible(self.window_width), |row| {
                row.child(self.render_player_left_dock(colors, cx))
                    .child(splitter_line(SplitPaneAxis::Horizontal, colors.border))
            })
            .child(div().relative().flex_1().h_full().min_w(px(0.)).min_h(px(0.))
                .overflow_hidden().flex().flex_col()
                .child(scene(scene_body.into_any_element()))
                .when(compact && layers, |center| {
                    center.child(splitter_line(SplitPaneAxis::Vertical, colors.border))
                        .child(self.render_tools_left_dock(colors, true, cx))
                }))
            .when(inspector, |row| {
                row.child(split_handle(SplitPaneAxis::Horizontal, colors.border).on_mouse_down(
                    MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        this.begin_right_panel_resize(event.position, cx)
                    })))
                    .child(self.render_right_dock(colors, cx))
            })
            .when(layers && !compact, |row| {
                row.child(splitter_line(SplitPaneAxis::Horizontal, colors.border))
                    .child(self.render_tools_left_dock(colors, false, cx))
            });
        div().relative().flex_1().min_h(px(0.)).min_w(px(0.)).flex().flex_col()
            .overflow_hidden().bg(colors.bg).child(area)
            .when(self.ui_state.bottom_panel_open, |body| {
                body.child(split_handle(SplitPaneAxis::Vertical, colors.border).on_mouse_down(
                    MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        this.begin_bottom_panel_resize(event.position, cx)
                    })))
                    .child(tray(self.render_bottom_dock(colors, cx).into_any_element()))
            })
    }

    pub(super) fn render_world_stage(&self, colors: &ThemeColors, cx: &mut Context<Self>) -> Div {
        div().relative().flex().flex_col().flex_1().size_full().min_w(px(0.)).min_h(px(0.))
            .when(!self.player_active(), |body| body.child(
                div().h(px(super::layout::IDE_COMMAND_HEIGHT)).flex_none().px(px(9.))
                    .flex().items_center().border_b_1().border_color(colors.border)
                    .bg(colors.paper).child(self.top_bar_view.clone())
                    .child(div().flex_1())
                    .when(self.viewport.width > 690., |bar| bar.child(
                        div().text_size(px(12.)).text_color(colors.text_secondary)
                            .child(format!("{}  ·  {}", self.version.as_ref().map(|v| v.display_name()).unwrap_or_else(|| self.world_name.clone()), dimension_label(self.dimension)))))
            ))
            .child(div().relative().flex().flex_1().min_h(px(0.)).min_w(px(0.))
                .overflow_hidden().child(self.canvas_view.clone())
                .when(self.ui_state.workspace() == Workspace::Map && self.professional.paste_preview.is_none(), |canvas| {
                    canvas.child(self.render_map_controls(colors, cx))
                })
                .when(self.overlay_options.load_risk, |canvas| {
                    canvas.child(self.render_load_risk_legend(colors, cx))
                }))
    }

    fn render_tools_left_dock(
        &self,
        colors: &ThemeColors,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let i18n = cx.global::<I18n>().clone();
        div()
            .flex_none()
            .when(compact, |panel| {
                panel
                    .w_full()
                    .h(px(super::layout::TOOLS_INSPECTOR_COMPACT_HEIGHT))
            })
            .when(!compact, |panel| {
                panel.w(px(super::layout::TOOLS_INSPECTOR_WIDTH)).h_full()
            })
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .gap(px(CHROME_SECTION_GAP))
            .py(px(12.0))
            .px(px(12.0))
            .bg(colors.paper)
            .overflow_y_scrollbar()
            .child(
                h_stack()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(panel_title(colors, t!("MapViewer.layers_inspector")))
                    .child(
                        crate::ui::components::tooltip::Tooltip::new(t!(
                            "MapViewer.collapse_inspector"
                        ))
                        .attach(
                            crate::ui::components::button::icon_action(
                                colors,
                                "map-studio-inspector-collapse",
                                lucide_gpui::icon!(panel_right),
                            )
                            .size(px(34.))
                            .on_click(cx.listener(
                                |this, event: &ClickEvent, _, cx| {
                                    if event.standard_click() {
                                        this.toggle_left_panel(cx);
                                    }
                                },
                            )),
                        ),
                    ),
            )
            .child(self.render_viewport_inputs(colors, &i18n))
            .child(
                panel_section_body(colors)
                    .child(panel_section_header(
                        colors,
                        lucide_gpui::icon!(map),
                        t!("MapViewer.dimension"),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.0))
                            .children(dimension_buttons(
                                self.dimension,
                                self.custom_dimension_id,
                                colors,
                                &i18n,
                                cx,
                            )),
                    )
                    .when(matches!(self.dimension, Dimension::Unknown(_)), |this| {
                        this.child(self.render_input(
                            colors,
                            InputField::DimensionId,
                            t!("MapViewer.dimension_custom_id"),
                            px(252.0),
                        ))
                    }),
            )
            .child(self.render_overlay_section(colors, cx))
    }

    pub(super) fn render_viewport_inputs(&self, colors: &ThemeColors, _i18n: &I18n) -> Div {
        panel_section_body(colors)
            .child(panel_section_header(
                colors,
                lucide_gpui::icon!(search),
                t!("MapViewer.locate_zoom"),
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(self.render_input(
                        colors,
                        InputField::CenterX,
                        t!("MapViewer.center_x"),
                        px(122.0),
                    ))
                    .child(self.render_input(
                        colors,
                        InputField::CenterZ,
                        t!("MapViewer.center_z"),
                        px(122.0),
                    ))
                    .child(self.render_input(
                        colors,
                        InputField::ZoomPercent,
                        t!("MapViewer.zoom_percent"),
                        px(122.0),
                    )),
            )
    }

    pub(super) fn render_input(
        &self,
        colors: &ThemeColors,
        field: InputField,
        label: impl Into<SharedString>,
        width: Pixels,
    ) -> Div {
        let invalid = self.input_fields.validation.invalid_field == Some(field);
        div()
            .w(width)
            .flex()
            .flex_col()
            .items_start()
            .gap(px(5.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(if invalid {
                        colors.danger
                    } else {
                        colors.text_muted
                    })
                    .child(label.into()),
            )
            .child(
                div()
                    .w_full()
                    .h(px(30.0))
                    .px(px(8.0))
                    .rounded(px(crate::ui::theme::tokens::radius::MD))
                    .border_1()
                    .border_color(if invalid {
                        colors.danger
                    } else {
                        Hsla {
                            a: CHROME_HAIRLINE_ALPHA,
                            ..colors.border
                        }
                    })
                    .bg(Hsla {
                        a: CHROME_ELEVATED_ALPHA,
                        ..colors.surface_hover
                    })
                    .child(
                        Input::new(self.input_fields.entity(field))
                            .appearance(false)
                            .bordered(false)
                            .focus_bordered(false)
                            .cleanable(false)
                            .w_full()
                            .h_full()
                            .px(px(0.0))
                            .text_size(px(13.0)),
                    ),
            )
    }

    pub(super) fn render_overlay_section(
        &self,
        colors: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let selecting=self.professional.volume_selection.is_some();
        let mut panel=div().flex().flex_col().gap(px(CHROME_SECTION_GAP));
        if selecting {panel=panel.child(self.render_selection_tools(colors,cx));}
        panel=panel.child(self.render_display_options(colors,cx))
            .child(self.render_data_overlays(colors,cx)).child(self.render_slime_analysis(colors,cx));
        if !selecting {panel=panel.child(self.render_selection_tools(colors,cx));}
        panel
    }

    fn render_display_options(&self, colors: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let _i18n = cx.global::<I18n>().clone();
        panel_section_body(colors)
            .child(panel_section_header(
                colors,
                lucide_gpui::icon!(eye),
                t!("MapViewer.display"),
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        mode_button(colors, t!("MapViewer.axis"), self.overlay_options.axis)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _event, _window, cx| this.toggle_axis(cx)),
                            ),
                    )
                    .child(
                        mode_button(
                            colors,
                            t!("MapViewer.chunk_grid"),
                            self.overlay_options.dense_grid,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| this.toggle_dense_grid(cx)),
                        ),
                    )
                    .child(
                        mode_button(colors, t!("MapViewer.ruler"), self.overlay_options.ruler)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _event, _window, cx| this.toggle_ruler(cx)),
                            ),
                    ),
            )
    }

    fn render_data_overlays(&self, colors: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let _i18n = cx.global::<I18n>().clone();
        panel_section_body(colors)
            .child(panel_section_header(
                colors,
                lucide_gpui::icon!(layers),
                t!("MapViewer.data_overlays"),
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        mode_button(
                            colors,
                            t!("MapViewer.load_risk"),
                            self.overlay_options.load_risk,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| {
                                this.toggle_load_risk_overlay(cx)
                            }),
                        ),
                    )
                    .child(
                        mode_button(
                            colors,
                            t!("MapViewer.player_overlay"),
                            self.overlay_options.players,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| this.toggle_player_overlay(cx)),
                        ),
                    )
                    .child(
                        mode_button(
                            colors,
                            t!("MapViewer.entity_overlay"),
                            self.overlay_options.entities,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| this.toggle_entity_overlay(cx)),
                        ),
                    )
                    .child(
                        mode_button(
                            colors,
                            t!("MapViewer.block_entity_overlay"),
                            self.overlay_options.block_entities,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| {
                                this.toggle_block_entity_overlay(cx)
                            }),
                        ),
                    )
                    .child(
                        mode_button(
                            colors,
                            t!("MapViewer.village_overlay"),
                            self.overlay_options.villages,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| {
                                this.toggle_village_overlay(cx)
                            }),
                        ),
                    )
                    .child(
                        mode_button(
                            colors,
                            t!("MapViewer.pending_ticks"),
                            self.overlay_options.pending_ticks,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| {
                                this.toggle_pending_tick_overlay(cx)
                            }),
                        ),
                    )
                    .child(
                        mode_button(
                            colors,
                            t!("MapViewer.hardcoded_spawn"),
                            self.overlay_options.hardcoded_spawn_areas,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| this.toggle_hsa_overlay(cx)),
                        ),
                    ),
            )
            .when(self.overlay_options.load_risk, |panel| {
                panel.child(self.render_load_risk_details(cx))
            })
    }

    fn render_slime_analysis(&self, colors: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let _i18n = cx.global::<I18n>().clone();
        let candidate_count = self
            .professional
            .slime_farm_candidates
            .as_ref()
            .map_or(0, |cache| cache.candidates.len());
        let scope = self.slime_farm_search_scope();
        let advanced_scan = self.advanced_slime_scan;
        let selection_scope_unavailable = advanced_scan.is_none()
            && self.dimension == Dimension::Overworld
            && self.slime_farm_scope_mode == SlimeFarmScopeMode::Selection
            && self.professional.selection.is_none();
        let player_scope_unavailable = advanced_scan.is_none()
            && self.dimension == Dimension::Overworld
            && self.slime_farm_scope_mode == SlimeFarmScopeMode::SelectedPlayer
            && self.selected_player_slime_bounds().is_none();
        let requested_scope_available = advanced_scan.is_some()
            || match self.slime_farm_scope_mode {
                SlimeFarmScopeMode::Auto => self.professional_query_bounds().is_some(),
                SlimeFarmScopeMode::Viewport => self.visible_slime_bounds().is_some(),
                SlimeFarmScopeMode::Selection => self.professional.selection.is_some(),
                SlimeFarmScopeMode::SelectedPlayer => self.selected_player_slime_bounds().is_some(),
            };

        panel_section_body(colors)
            .child(panel_section_header(
                colors,
                lucide_gpui::icon!(search),
                t!("MapViewer.slime_analysis"),
            ))
            .child(
                mode_button(
                    colors,
                    t!("MapViewer.show_slime_chunks"),
                    self.overlay_options.slime_chunks,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| this.toggle_slime_overlay(cx)),
                ),
            )
            .child(panel_field_label(colors, t!("MapViewer.slime_scope_mode")))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .children(slime_farm_scope_mode_buttons(
                        self.slime_farm_scope_mode,
                        advanced_scan.is_some(),
                        colors,
                        cx,
                    )),
            )
            .child(
                mode_button(
                    colors,
                    t!("MapViewer.slime_advanced_button"),
                    advanced_scan.is_some(),
                )
                .w_full()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        this.open_advanced_slime_scan_dialog(cx)
                    }),
                ),
            )
            .child(panel_field_label(colors, t!("MapViewer.slime_search_mode")))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .children(slime_farm_search_mode_buttons(
                        self.slime_farm_search_mode,
                        colors,
                        cx,
                    )),
            )
            .when(self.slime_farm_search_mode.is_exact_template(), |this| {
                this.child(status_badge(
                    colors,
                    t!("MapViewer.slime_pattern_isolation_hint"),
                ))
            })
            .when(
                self.slime_farm_search_mode == SlimeFarmSearchMode::Square3x3,
                |this| this.child(status_badge(colors, t!("MapViewer.slime_3x3_rare"))),
            )
            .when_some(scope, |this, scope| {
                let scope_label = match scope.source {
                    SlimeFarmSearchScopeSource::Viewport => t!("MapViewer.slime_scope_viewport"),
                    SlimeFarmSearchScopeSource::Selection => {
                        t!("MapViewer.slime_scope_selection")
                    }
                    SlimeFarmSearchScopeSource::Player => t!("MapViewer.slime_scope_player"),
                    SlimeFarmSearchScopeSource::Advanced => {
                        if let Some(scan) = advanced_scan {
                            let radius = scan.preset.radius_blocks().to_string();
                            let results = scan.max_results.to_string();
                            t!(
                                "MapViewer.slime_scope_advanced",
                                radius = &radius,
                                results = &results
                            )
                        } else {
                            t!("MapViewer.slime_advanced_button")
                        }
                    }
                };
                this.child(status_badge(colors, scope_label))
                    .when(scope.precision_degraded, |this| {
                        this.child(status_badge(
                            colors,
                            t!("MapViewer.slime_scope_precision_warning"),
                        ))
                    })
                    .when(scope.clipped_for_precision, |this| {
                        this.child(status_badge(colors, t!("MapViewer.slime_scope_clipped")))
                    })
            })
            .when(self.dimension != Dimension::Overworld, |this| {
                this.child(status_badge(colors, t!("MapViewer.slime_overworld_only")))
            })
            .when(selection_scope_unavailable, |this| {
                this.child(status_badge(
                    colors,
                    t!("MapViewer.slime_scope_selection_unavailable"),
                ))
            })
            .when(player_scope_unavailable, |this| {
                this.child(status_badge(
                    colors,
                    t!("MapViewer.slime_scope_player_unavailable"),
                ))
            })
            .when(
                self.dimension == Dimension::Overworld
                    && requested_scope_available
                    && !selection_scope_unavailable
                    && !player_scope_unavailable
                    && scope.is_none(),
                |this| {
                    this.child(status_badge(
                        colors,
                        t!("MapViewer.slime_scope_outside_practical"),
                    ))
                },
            )
            .when(self.professional.slime_farm_candidates_loading, |this| {
                this.child(status_badge(colors, t!("MapViewer.calculating_candidates")))
            })
            .when(candidate_count > 0, |this| {
                this.child(status_badge(
                    colors,
                    t!(
                        "MapViewer.candidate_windows",
                        count = &candidate_count.to_string()
                    ),
                ))
            })
            .when(
                !self.professional.slime_farm_candidates_loading
                    && candidate_count == 0
                    && scope.is_some(),
                |this| this.child(status_badge(colors, t!("MapViewer.slime_no_candidates"))),
            )
            .children(self.slime_farm_candidate_buttons(colors, cx))
    }

    fn render_selection_tools(&self, colors: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let _i18n = cx.global::<I18n>().clone();
        let selection = self.professional.selection.map_or_else(
            || t!("MapViewer.no_selection").to_string(),
            |selection| {
                let bounds = selection.bounds();
                t!(
                    "MapViewer.selection_chunk_range",
                    minX = bounds.min_chunk_x,
                    minZ = bounds.min_chunk_z,
                    maxX = bounds.max_chunk_x,
                    maxZ = bounds.max_chunk_z
                )
                .to_string()
            },
        );
        let mut panel = panel_section_body(colors)
            .child(panel_section_header(
                colors,
                lucide_gpui::icon!(box),
                t!("MapViewer.current_selection"),
            ))
            .child(status_badge(colors, selection))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        toolbar_button(colors, t!("MapViewer.selection_stats")).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| this.exact_selection_stats(cx)),
                        ),
                    )
                    .child(
                        toolbar_button(colors, t!("MapViewer.clear_selection")).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| {
                                this.clear_professional_selection(cx)
                            }),
                        ),
                    ),
            );
        if let Some(volume) = self.professional.volume_selection {
            let (world_min, world_max) = ChunkPos {
                x: 0,
                z: 0,
                dimension: volume.dimension,
            }
            .y_range(ChunkVersion::New);
            let span = (world_max - world_min + 1).max(1) as f32;
            let track_top = ((world_max - volume.max[1]) as f32 / span * 112.0).clamp(0.0, 112.0);
            let track_height = ((volume.max[1] - volume.min[1] + 1) as f32 / span * 112.0).max(2.0);
            let layer_top = ((world_max - self.y_layer) as f32 / span * 112.0).clamp(0.0, 112.0);
            panel=panel.child(self.input_fields.height_fill_block.clone())
                .child(toolbar_button(colors,t!("MapViewer.fill_height_selection")).on_mouse_down(
                    MouseButton::Left,cx.listener(|this,_,window,cx|{
                        if this.input_fields.height_fill_block.read(cx).is_focused(window,cx){
                            this.input_fields.height_fill_block.update(cx,|picker,cx|picker.cancel(window,cx));
                            return;
                        }
                        this.fill_2d_height_selection(cx);
                    })));
            panel = panel
                .child(status_badge(
                    colors,
                    t!(
                        "MapViewer.selection_height_range",
                        min = volume.min[1],
                        max = volume.max[1],
                        layers = volume.size()[1]
                    ),
                ))
                .child(status_badge(
                    colors,
                    t!(
                        "MapViewer.selection_block_range",
                        minX = volume.min[0],
                        maxX = volume.max[0],
                        minZ = volume.min[2],
                        maxZ = volume.max[2]
                    ),
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(self.render_input(
                            colors,
                            InputField::SelectionMinY,
                            t!("MapViewer.selection_lower_y"),
                            px(108.0),
                        ))
                        .child(self.render_input(
                            colors,
                            InputField::SelectionMaxY,
                            t!("MapViewer.selection_upper_y"),
                            px(108.0),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(9.0))
                        .child(
                            div()
                                .relative()
                                .w(px(18.0))
                                .h(px(112.0))
                                .rounded(px(4.0))
                                .bg(colors.border)
                                .child(
                                    div()
                                        .absolute()
                                        .top(px(track_top))
                                        .left(px(2.0))
                                        .w(px(14.0))
                                        .h(px(track_height))
                                        .rounded(px(3.0))
                                        .bg(colors.accent),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .top(px(layer_top))
                                        .left(px(0.0))
                                        .w(px(18.0))
                                        .h(px(2.0))
                                        .bg(colors.text_primary),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(5.0))
                                .child(t!("MapViewer.world_top_y", y = world_max))
                                .child(t!(
                                    "MapViewer.selection_y_range",
                                    min = volume.min[1],
                                    max = volume.max[1]
                                ))
                                .child(t!("MapViewer.current_layer_y", y = self.y_layer))
                                .child(t!("MapViewer.world_bottom_y", y = world_min)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.0))
                        .child(
                            toolbar_button(colors, t!("MapViewer.bound_lower_minus_16"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.adjust_selection_bound(SelectionBound::Lower, -16, cx)
                                    }),
                                ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.bound_lower_minus_1"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.adjust_selection_bound(SelectionBound::Lower, -1, cx)
                                    }),
                                ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.bound_lower_plus_1"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.adjust_selection_bound(SelectionBound::Lower, 1, cx)
                                    }),
                                ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.bound_lower_plus_16"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.adjust_selection_bound(SelectionBound::Lower, 16, cx)
                                    }),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.0))
                        .child(
                            toolbar_button(colors, t!("MapViewer.bound_upper_minus_16"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.adjust_selection_bound(SelectionBound::Upper, -16, cx)
                                    }),
                                ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.bound_upper_minus_1"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.adjust_selection_bound(SelectionBound::Upper, -1, cx)
                                    }),
                                ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.bound_upper_plus_1"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.adjust_selection_bound(SelectionBound::Upper, 1, cx)
                                    }),
                                ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.bound_upper_plus_16"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.adjust_selection_bound(SelectionBound::Upper, 16, cx)
                                    }),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.0))
                        .child(
                            toolbar_button(colors, t!("MapViewer.lower_to_current")).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.set_selection_bound_from_layer(SelectionBound::Lower, cx)
                                }),
                            ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.upper_to_current")).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.set_selection_bound_from_layer(SelectionBound::Upper, cx)
                                }),
                            ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.view_lower")).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.show_selection_bound(SelectionBound::Lower, cx)
                                }),
                            ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.view_upper")).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.show_selection_bound(SelectionBound::Upper, cx)
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.0))
                        .child(
                            toolbar_button(colors, t!("MapViewer.copy_height_selection"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| this.copy_2d_height_selection(cx)),
                                ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.clear_height_selection"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.clear_2d_height_selection(cx)
                                    }),
                                ),
                        ),
                );
        }
        if !self.import_active()
            && let (Some(import), Some(preview)) = (
                self.professional.imported_structure.as_ref(),
                self.professional.paste_preview.as_ref(),
            )
        {
            panel = panel
                .child(status_badge(
                    colors,
                    t!(
                        "MapViewer.paste_preview_summary",
                        x = preview.target_anchor.x,
                        z = preview.target_anchor.z,
                        bottom = import.origin_y,
                        top = import
                            .origin_y
                            .saturating_add(import.structure.size.y)
                            .saturating_sub(1)
                    ),
                ))
                .child(self.render_input(
                    colors,
                    InputField::PasteOriginY,
                    t!("MapViewer.paste_bottom_y"),
                    px(132.0),
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.0))
                        .child(
                            toolbar_button(colors, t!("MapViewer.paste_minus_16")).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.adjust_2d_paste_height(-16, cx)),
                            ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.paste_minus_1")).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.adjust_2d_paste_height(-1, cx)),
                            ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.paste_plus_1")).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.adjust_2d_paste_height(1, cx)),
                            ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.paste_plus_16")).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.adjust_2d_paste_height(16, cx)),
                            ),
                        )
                        .child(
                            toolbar_button(colors, t!("MapViewer.paste_bottom_current"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        let target_y = this.y_layer;
                                        if let Err(message) = this.set_2d_paste_height(target_y, cx)
                                        {
                                            this.status = SharedString::from(message);
                                            cx.notify();
                                        }
                                    }),
                                ),
                        ),
                );
        }
        panel
    }

    pub(super) fn slime_farm_candidate_buttons(
        &self,
        colors: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let _i18n = cx.global::<I18n>().clone();
        let Some(cache) = self.professional.slime_farm_candidates.as_ref() else {
            return Vec::new();
        };
        if cache.mode != self.slime_farm_search_mode
            || cache.max_results != self.slime_farm_candidate_result_limit()
            || self.slime_farm_search_scope().map(|scope| scope.bounds) != Some(cache.bounds)
        {
            return Vec::new();
        }

        let query_center_block_x = i64::from(cache.bounds.min_chunk_x)
            .saturating_add(i64::from(cache.bounds.max_chunk_x))
            .saturating_add(1)
            .saturating_mul(8);
        let query_center_block_z = i64::from(cache.bounds.min_chunk_z)
            .saturating_add(i64::from(cache.bounds.max_chunk_z))
            .saturating_add(1)
            .saturating_mul(8);
        cache
            .candidates
            .clone()
            .into_iter()
            .enumerate()
            .map(|(index, candidate)| {
                let rank = (index + 1).to_string();
                let connected = candidate.connected_chunk_count.to_string();
                let quad_count = candidate.quad_2x2_count.to_string();
                let width = candidate.width().to_string();
                let depth = candidate.depth().to_string();
                let min_x = candidate.min_chunk_x.to_string();
                let min_z = candidate.min_chunk_z.to_string();
                let max_x = candidate.max_chunk_x.to_string();
                let max_z = candidate.max_chunk_z.to_string();
                let candidate_center_block_x = i64::from(candidate.min_chunk_x)
                    .saturating_add(i64::from(candidate.max_chunk_x))
                    .saturating_add(1)
                    .saturating_mul(8);
                let candidate_center_block_z = i64::from(candidate.min_chunk_z)
                    .saturating_add(i64::from(candidate.max_chunk_z))
                    .saturating_add(1)
                    .saturating_mul(8);
                let dx_blocks = candidate_center_block_x.saturating_sub(query_center_block_x);
                let dz_blocks = candidate_center_block_z.saturating_sub(query_center_block_z);
                let distance = (((dx_blocks as f64) * (dx_blocks as f64)
                    + (dz_blocks as f64) * (dz_blocks as f64))
                    .sqrt()
                    .round() as u64)
                    .to_string();
                let label = match self.slime_farm_search_mode {
                    SlimeFarmSearchMode::LargestConnected => t!(
                        "MapViewer.slime_candidate_connected",
                        index = &rank,
                        connected = &connected,
                        width = &width,
                        depth = &depth,
                        quads = &quad_count,
                        distance = &distance,
                        min_x = &min_x,
                        min_z = &min_z,
                        max_x = &max_x,
                        max_z = &max_z
                    ),
                    SlimeFarmSearchMode::Quad2x2
                    | SlimeFarmSearchMode::Rectangle2x3
                    | SlimeFarmSearchMode::Square3x3 => t!(
                        "MapViewer.slime_candidate_template",
                        index = &rank,
                        width = &width,
                        depth = &depth,
                        chunks = &connected,
                        distance = &distance,
                        min_x = &min_x,
                        min_z = &min_z,
                        max_x = &max_x,
                        max_z = &max_z
                    ),
                };
                let edge_label = candidate
                    .touches_query_edge
                    .then(|| t!("MapViewer.slime_candidate_edge"));
                toolbar_button(colors, label)
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(2.0))
                    .when_some(edge_label, |this, edge_label| {
                        this.child(
                            div()
                                .ml(px(6.0))
                                .text_size(px(10.0))
                                .text_color(colors.text_muted)
                                .child(edge_label),
                        )
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            this.highlight_slime_farm_candidate(candidate.clone(), cx)
                        }),
                    )
                    .into_any_element()
            })
            .collect()
    }

    pub(super) fn render_status_bar(&self, colors: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let _i18n = cx.global::<I18n>().clone();
        let validation = self
            .input_fields
            .validation
            .message
            .clone()
            .unwrap_or_else(|| SharedString::from("-"));
        let tiles_diagnostics = t!(
            "MapViewer.studio.tiles",
            loaded = self.tile_manager.loaded_count(),
            queued = self.tile_manager.queued_count(),
            loading = self.tile_manager.loading_count(),
            failed = self.tile_manager.failed_count(),
            empty = self.tile_manager.empty_count(),
            batches = self.tile_reveal_state.ready_batches,
            last = self.tile_reveal_state.last_batch_size
        );
        let chunks = self
            .chunk_bounds
            .map(|bounds| bounds.chunk_count)
            .unwrap_or(0)
            .to_string();
        let cache_probes = self.render_stats.cache_probes.to_string();
        let cache_hits = self.render_stats.cache_disk_fresh_hits.to_string();
        let cache_misses = self.render_stats.cache_misses.to_string();
        let cache_empty = self.render_stats.cache_empty_negative_hits.to_string();
        let cache_read = self.render_stats.cache_read_ms.to_string();
        let cache_decode = self.render_stats.cache_decode_ms.to_string();
        let blob_decode = self.render_stats.tile_blob_decode_ms.to_string();
        let chunk_diagnostics = t!(
            "MapViewer.chunk_diagnostics",
            chunks = &chunks,
            probes = &cache_probes,
            hits = &cache_hits,
            misses = &cache_misses,
            empty = &cache_empty,
            read = &cache_read,
            decode = &cache_decode,
            blob = &blob_decode
        );
        let row = |title: SharedString, value: SharedString| {
            div().flex().w_full().items_start().gap(px(16.)).py(px(6.))
                .text_size(px(12.)).line_height(px(18.))
                .child(div().w(px(106.)).flex_none().font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text_primary).child(title))
                .child(div().flex_1().min_w(px(0.)).text_color(colors.text_secondary).child(value))
        };
        div().w_full().px(px(16.)).py(px(7.)).flex().flex_col()
            .child(row(t!("MapViewer.studio.updates"), format!("{:.1} / s", self.frame_stats.fps).into()))
            .child(row(t!("MapViewer.studio.viewport"), tiles_diagnostics))
            .child(row(t!("MapViewer.chunk_tree"), chunk_diagnostics))
            .child(row("CPU / GPU".into(), format!(
                        "渲染 线程 {} · 后端 {} · CPU 瓦片 {} · GPU 瓦片 {} · {} · GPU 队列 {}ms · 准备/上传/派发/回读 {}/{}/{}/{}ms · 上传/回读 {}/{} 字节 · 并发峰值 {} · 缓冲复用 {}{}",
                        self.render_stats.peak_worker_threads,
                        resolved_backend_label_zh(self.render_stats.resolved_backend),
                        self.render_stats.cpu_tiles,
                        self.render_stats.gpu_tiles,
                        gpu_backend_status_zh(&self.render_stats),
                        self.render_stats.gpu_queue_wait_ms,
                        self.render_stats.gpu_prepare_ms,
                        self.render_stats.gpu_upload_ms,
                        self.render_stats.gpu_dispatch_ms,
                        self.render_stats.gpu_readback_ms,
                        self.render_stats.gpu_uploaded_bytes,
                        self.render_stats.gpu_readback_bytes,
                        self.render_stats.gpu_peak_in_flight,
                        self.render_stats.gpu_buffer_reuses,
                        self.render_stats
                            .gpu_fallback_reason
                            .as_ref()
                            .map(|reason| format!(" · CPU 回退原因 {}", localize_gpu_reason(reason)))
                            .unwrap_or_default(),
                    ).into()))
            .child(row(t!("MapViewer.studio.cache"), format!(
                        "数据 缓存 区域 {}/{} · 瓦片索引 T/V/M/E {}/{}/{}/{} · 索引读 {}ms · 依赖校验 {}ms · 写入丢弃 {} · 损坏 miss {} · 局部 chunk {} · 刷新渲染 {} · 冷渲染 {} · 队列未命中 {} · 距离² {} · 缺失区块 {} · 未知方块 {} · 透明像素 {} · 错误像素 {} · 校验 {}",
                        self.render_stats.region_cache_hits,
                        self.render_stats.region_cache_misses,
                        self.render_stats.tile_index_trusted_hits,
                        self.render_stats.tile_index_validated_hits,
                        self.render_stats.tile_index_misses,
                        self.render_stats.tile_index_empty_hits,
                        self.render_stats.tile_index_read_ms,
                        self.render_stats.tile_dep_validation_ms,
                        self.render_stats.tile_cache_writer_dropped,
                        self.render_stats.index_corrupt_misses,
                        self.partial_refreshed_chunks,
                        self.refresh_rendered_tiles,
                        self.cold_rendered_tiles,
                        self.tile_manager.cache_miss_count(),
                        self.last_queue_distance_squared,
                        self.diagnostics.missing_chunks,
                        self.diagnostics.unknown_blocks,
                        self.diagnostics.transparent_pixels,
                        self.diagnostics.purple_error_pixels,
                        validation.as_ref(),
                    ).into()))
    }
}

pub(super) fn dimension_label(dimension: Dimension) -> String {
    match dimension {
        Dimension::Overworld => t!("MapViewer.dimension_overworld").to_string(),
        Dimension::Nether => t!("MapViewer.dimension_nether").to_string(),
        Dimension::End => t!("MapViewer.dimension_end").to_string(),
        Dimension::Unknown(id) => {
            t!("MapViewer.dimension_unknown", id = id.to_string()).to_string()
        }
    }
}

pub(super) fn compact_activity_label(_i18n: &I18n, view: &View) -> SharedString {
    if let Some(progress) = view.professional.chunk_transfer_progress.as_ref() {
        return progress.label().to_string().into();
    }
    if view.metadata_loading {
        return t!("MapViewer.scanning");
    }
    if view.render_batch_active {
        let running_batches = view.render_cancels.len();
        let loading = view.tile_manager.loading_count().to_string();
        let batches = running_batches.to_string();
        return t!(
            "MapViewer.loading_batches",
            loading = &loading,
            batches = &batches
        );
    }
    if view.tile_manager.failed_count() > 0 {
        return t!(
            "MapViewer.failed_count",
            count = &view.tile_manager.failed_count().to_string()
        );
    }
    t!("MapViewer.ready")
}

pub(super) fn panel_title(colors: &ThemeColors, title: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_primary)
        .child(title.into())
}

pub(super) fn panel_section_body(colors: &ThemeColors) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(div().h(px(1.)).w_full().bg(colors.border))
}

/// Icon + label header for a left-dock section.
pub(super) fn panel_section_header(
    colors: &ThemeColors,
    icon_path: &'static str,
    title: impl Into<SharedString>,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(px(13.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_primary)
        .child(themed_icon(
            icon_path,
            CHROME_TOOLBAR_ICON_SIZE,
            colors.text_muted,
        ))
        .child(title.into())
}

pub(super) fn panel_field_label(colors: &ThemeColors, label: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_secondary)
        .child(label.into())
}

pub(super) fn preview_metrics(
    colors: &ThemeColors,
    mesh: &Preview3dMesh,
    details: SharedString,
) -> gpui::Stateful<Div> {
    let summary = format!(
        "{} {}/{}  ·  Y {}–{}",
        t!("MapViewer.chunks"),
        mesh.rendered_chunk_count(),
        mesh.chunk_count,
        mesh.min_y,
        mesh.max_y,
    );
    crate::ui::components::tooltip::Tooltip::new(details).attach(
        div()
            .id("preview-statistics")
            .flex()
            .min_w(px(0.))
            .items_center()
            .gap(px(5.))
            .text_size(px(11.))
            .text_color(colors.text_muted)
            .child(div().min_w(px(0.)).truncate().child(summary))
            .child(themed_icon(lucide_gpui::icon!(info), 12., colors.text_muted)),
    )
}

pub(super) fn preview_placeholder(colors: &ThemeColors, status: SharedString) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .p(px(16.))
        .gap(px(10.))
        .text_size(px(12.))
        .text_center()
        .text_color(colors.text_secondary)
        .child(themed_icon(lucide_gpui::icon!(box), 28., colors.text_muted))
        .child(status)
}

pub(super) fn preview_control(
    colors: &ThemeColors,
    id: &'static str,
    icon: &'static str,
    label: SharedString,
) -> gpui::Stateful<Div> {
    crate::ui::components::tooltip::Tooltip::new(label).attach(
        crate::ui::components::button::icon_action(colors, id, icon)
            .size(px(32.))
            .rounded_full(),
    )
}

pub(super) fn dock_close_button(colors: &ThemeColors) -> Div {
    div()
        .size(px(30.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(colors.surface)
        .cursor(CursorStyle::PointingHand)
        .text_color(colors.text_secondary)
        .hover(|style| style.bg(colors.surface_hover))
        .child(themed_icon(
            lucide_gpui::icon!(x),
            CHROME_TAB_ICON_SIZE,
            colors.text_secondary,
        ))
}

/// Tab button variant with a leading icon (for the bottom dock tab strip).
pub(super) fn tab_button_with_icon(
    colors: &ThemeColors,
    icon_path: &'static str,
    label: impl Into<SharedString>,
    active: bool,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(5.0))
        .px(px(10.0))
        .py(px(5.0))
        .rounded(px(8.))
        .text_size(px(12.))
        .cursor(CursorStyle::PointingHand)
        .text_color(if active { colors.accent_text } else { colors.text_secondary })
        .bg(if active { colors.accent_wash } else { gpui::transparent_black() })
        .hover(|style| if active { style } else { style.bg(colors.surface_hover) })
        .child(themed_icon(
            icon_path,
            CHROME_TAB_ICON_SIZE,
            if active { colors.accent } else { colors.text_muted },
        ))
        .child(label.into())
}

pub(super) fn db_node_icon(kind: &DbTreeNodeKind) -> &'static str {
    match kind {
        DbTreeNodeKind::Dimension(_) => "◇",
        DbTreeNodeKind::Chunk(_) => "▣",
    }
}

pub(super) fn overlay_panel(colors: &ThemeColors) -> Div {
    div()
        .absolute()
        .px(px(8.0))
        .py(px(8.0))
        .rounded(px(14.))
        .border_1()
        .border_color(colors.border)
        .bg(colors.paper)
        .shadow_md()
        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
            cx.stop_propagation()
        })
        .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
            cx.stop_propagation()
        })
        .on_scroll_wheel(|_event, _window, cx| cx.stop_propagation())
}

pub(super) fn toolbar_button(colors: &ThemeColors, label: impl Into<SharedString>) -> Div {
    div()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(9.))
        .bg(colors.surface)
        .hover(|style| style.bg(colors.surface_hover))
        .cursor_pointer()
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_primary)
        .child(label.into())
}

pub(super) fn mode_button(
    colors: &ThemeColors,
    label: impl Into<SharedString>,
    active: bool,
) -> Div {
    div()
        .h(px(32.)).flex().flex_none().items_center().justify_center().px(px(9.))
        .rounded(px(6.))
        .when(active, |tab| tab.bg(colors.surface_hover))
        .when(!active, |tab| tab.hover(|hover| hover.bg(colors.surface)))
        .cursor_pointer()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if active {
            colors.text_primary
        } else {
            colors.text_secondary
        })
        .child(label.into())
}

pub(super) fn status_badge(colors: &ThemeColors, label: impl Into<SharedString>) -> Div {
    div()
        .px(px(9.0))
        .py(px(5.0))
        .rounded(px(crate::ui::theme::tokens::radius::MD))
        .bg(Hsla {
            a: CHROME_ELEVATED_ALPHA,
            ..colors.surface_hover
        })
        .text_size(px(12.0))
        .text_color(colors.text_secondary)
        .child(label.into())
}

pub(super) fn danger_button(colors: &ThemeColors, label: impl Into<SharedString>) -> Div {
    div()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(crate::ui::theme::tokens::radius::MD))
        .border_1()
        .border_color(Hsla {
            a: 0.40,
            ..colors.danger
        })
        .bg(Hsla {
            a: 0.14,
            ..colors.danger
        })
        .cursor_pointer()
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.danger)
        .child(label.into())
}

pub(super) fn dimension_buttons(
    active: Dimension,
    custom_id: i32,
    colors: &ThemeColors,
    _i18n: &I18n,
    cx: &mut Context<View>,
) -> Vec<AnyElement> {
    [
        (Dimension::Overworld, t!("MapViewer.dimension_overworld")),
        (Dimension::Nether, t!("MapViewer.dimension_nether")),
        (Dimension::End, t!("MapViewer.dimension_end")),
        (
            Dimension::Unknown(custom_id),
            t!("MapViewer.dimension_custom"),
        ),
    ]
    .into_iter()
    .map(|(dimension, label)| {
        mode_button(colors, label, active == dimension)
            .w(px(122.0))
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| this.set_dimension(dimension, cx)),
            )
            .into_any_element()
    })
    .collect()
}

pub(super) fn slime_farm_search_mode_buttons(
    active: SlimeFarmSearchMode,
    colors: &ThemeColors,
    cx: &mut Context<View>,
) -> Vec<AnyElement> {
    [
        (
            SlimeFarmSearchMode::Quad2x2,
            t!("MapViewer.slime_mode_quad"),
        ),
        (
            SlimeFarmSearchMode::Rectangle2x3,
            t!("MapViewer.slime_mode_rect_six"),
        ),
        (
            SlimeFarmSearchMode::Square3x3,
            t!("MapViewer.slime_mode_square_nine"),
        ),
        (
            SlimeFarmSearchMode::LargestConnected,
            t!("MapViewer.slime_mode_largest"),
        ),
    ]
    .into_iter()
    .map(|(mode, label)| {
        mode_button(colors, label, active == mode)
            .min_w(px(108.0))
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.set_slime_farm_search_mode(mode, cx)
                }),
            )
            .into_any_element()
    })
    .collect()
}

pub(super) fn slime_farm_scope_mode_buttons(
    active: SlimeFarmScopeMode,
    advanced_active: bool,
    colors: &ThemeColors,
    cx: &mut Context<View>,
) -> Vec<AnyElement> {
    [
        (
            SlimeFarmScopeMode::Auto,
            t!("MapViewer.slime_scope_mode_auto"),
        ),
        (
            SlimeFarmScopeMode::Viewport,
            t!("MapViewer.slime_scope_mode_viewport"),
        ),
        (
            SlimeFarmScopeMode::Selection,
            t!("MapViewer.slime_scope_mode_selection"),
        ),
        (
            SlimeFarmScopeMode::SelectedPlayer,
            t!("MapViewer.slime_scope_mode_player"),
        ),
    ]
    .into_iter()
    .map(|(mode, label)| {
        mode_button(colors, label, !advanced_active && active == mode)
            .min_w(px(92.0))
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.set_slime_farm_scope_mode(mode, cx)
                }),
            )
            .into_any_element()
    })
    .collect()
}
