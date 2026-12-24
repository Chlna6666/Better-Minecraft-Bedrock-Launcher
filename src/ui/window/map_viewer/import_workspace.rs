//! Import previews and placement controls owned by the central workspace.

use super::image_generator_panel::ImageAxis;
use super::map_image_panel::GridAxis;
use super::model::{ImportNumericAxis, View, PasteTransform};
use super::prelude::*;
use super::state::ImportWorkspaceMode;
use crate::ui::components::button::{primary_button, secondary_button};

impl View {
    /// An open import editor owns the central preview while keeping its parameters visible.
    pub(super) fn import_active(&self) -> bool {
        self.ui_state.right_panel_open && self.ui_state.active_right_panel.is_import()
    }

    pub(super) fn import_has_source(&self) -> bool {
        match self.ui_state.active_right_panel {
            MapViewerRightPanel::Generator => self.generator.source.is_some(),
            MapViewerRightPanel::ImageGenerator => self.image_generator.source.is_some(),
            MapViewerRightPanel::MapImage => self.map_image.source.is_some() || self.map_image.pending_bundle.is_some(),
            _ => false,
        }
    }

    /// Switch central content, rebuilding cancelled placement from the decoded result.
    /// This changes UI state only; confirmation owns the world write.
    pub(super) fn set_import_workspace_mode(
        &mut self,
        mode: ImportWorkspaceMode,
        cx: &mut Context<Self>,
    ) {
        self.cancel_pointer_captures("import workspace switch", cx);
        if mode == ImportWorkspaceMode::Placement && self.professional.paste_preview.is_none() {
            let anchor = match self.ui_state.active_right_panel {
                MapViewerRightPanel::Generator if self.generator.preview_result_active => {
                    self.generator.preview_anchor
                }
                MapViewerRightPanel::ImageGenerator
                    if self.image_generator.preview_result_active =>
                {
                    self.image_generator.preview_anchor
                }
                _ => None,
            };
            if let Some(anchor) = anchor {
                self.set_paste_preview(anchor, PasteTransform::default(), 0.0, None, cx);
            }
        }
        if mode != ImportWorkspaceMode::Placement {
            self.map_image.picking_frame_center = false;
        }
        self.ui_state.import_workspace_mode = mode;
        self.update_viewport_after_dock_change(cx);
        let colors = self.theme_colors(cx);
        self.sync_canvas_snapshot(colors, cx);
        cx.notify();
    }

    /// Some(false) means a converted structure has a default, unconfirmed anchor.
    /// Other workflows keep their own target validation protocols.
    pub(super) fn converter_target_selected(&self) -> Option<bool> {
        if !self.import_active() {
            return None;
        }
        match self.ui_state.active_right_panel {
            MapViewerRightPanel::Generator if self.generator.preview_result_active => {
                Some(
                    self.generator.preview_displayed_options == Some(self.generator.options)
                        && self.generator.target_selected_by_user,
                )
            }
            MapViewerRightPanel::ImageGenerator if self.image_generator.preview_result_active => {
                Some(self.image_generator.target_selected_by_user)
            }
            _ => None,
        }
    }

    pub(super) fn mark_converter_target_selected(&mut self) {
        if !self.import_canvas_stage_active() {
            return;
        }
        match self.ui_state.active_right_panel {
            MapViewerRightPanel::Generator if self.generator.preview_result_active => {
                self.generator.target_selected_by_user =
                    self.generator.preview_displayed_options == Some(self.generator.options);
            }
            MapViewerRightPanel::ImageGenerator if self.image_generator.preview_result_active => {
                self.image_generator.target_selected_by_user = true;
            }
            _ => {}
        }
    }

    /// Use the current world viewport as an explicit placement target. This is not
    /// a write: only the separate confirmation action submits the map edit task.
    pub(super) fn move_preview_to_view_center(&mut self, cx: &mut Context<Self>) {
        if !self.import_canvas_stage_active() || self.map_write_busy() {
            return;
        }
        let Some(preview) = self.professional.paste_preview.as_ref() else {
            return;
        };
        if preview.is_writing() {
            return;
        }
        let transform = preview.transform;
        let display_degrees = preview.display_degrees;
        let target = self.viewport_center_chunk_pos();
        if self.set_paste_preview(target, transform, display_degrees, None, cx) {
            self.mark_converter_target_selected();
            self.status = t!(
                "MapViewer.import.workspace.preview_moved_to_view_center",
                x = target.x,
                z = target.z,
            );
            cx.notify();
        }
    }

    /// Project import snapshots and camera state; interactions schedule conversion separately.
    pub(super) fn render_import_workspace(
        &self,
        colors: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let preview = self.ui_state.import_workspace_mode == ImportWorkspaceMode::Preview;
        let inventory_target = self.ui_state.active_right_panel == MapViewerRightPanel::MapImage
            && self.installing_to_player();
        let source_missing = !self.import_has_source();
        if source_missing {
            return self.render_import_source_empty_state(colors, cx);
        }
        let shows_world_canvas = !preview && !inventory_target;
        let body = if preview {
            self.render_import_result(colors, cx).into_any_element()
        } else if inventory_target {
            self.render_map_inventory_workspace(colors)
                .into_any_element()
        } else {
            self.canvas_view.clone().into_any_element()
        };
        div()
            .relative()
            .flex_1()
            .size_full()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .overflow_hidden()
            .flex()
            .flex_col()
            // Commands are part of layout, above the preview; never overlay the world.
            .child(self.render_import_workspace_toolbar(colors, cx))
            .child(self.render_import_actions(colors, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .h_full()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .h_full()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .child(body)
                            .when(shows_world_canvas, |stage| {
                                // Observe the actual post-layout map rectangle after
                                // conversion controls, rather than subtracting guessed
                                // toolbar heights from the entire window.
                                let owner = cx.entity().downgrade();
                                stage.child(
                                    gpui::bounds_observer(move |bounds, _window, cx| {
                                        let Some(view) = owner.upgrade() else {
                                            return;
                                        };
                                        if view.read(cx).import_canvas_bounds == Some(bounds) {
                                            return;
                                        }
                                        let owner = owner.clone();
                                        // Prepaint may not mutate the owning view directly.
                                        cx.defer(move |cx| {
                                            let _ = owner.update(cx, |this, cx| {
                                                if this.import_canvas_bounds == Some(bounds) {
                                                    return;
                                                }
                                                this.import_canvas_bounds = Some(bounds);
                                                if this.import_canvas_stage_active()
                                                    && this.viewport.set_size(bounds.size)
                                                {
                                                    this.invalidate_overlay_queries();
                                                    this.ensure_visible_tiles(cx);
                                                    this.refresh_professional_render_caches(cx);
                                                }
                                                let colors = this.theme_colors(cx);
                                                this.sync_canvas_snapshot(colors, cx);
                                                cx.notify();
                                            });
                                        });
                                    })
                                    .absolute()
                                    .inset_0(),
                                )
                            }),
                    )
                    .when(
                        !preview
                            && self.ui_state.active_right_panel == MapViewerRightPanel::MapImage
                            && !inventory_target
                            && self.placement_inspector_visible(),
                        |workspace| {
                            workspace.child(self.render_map_placement_thumbnail(colors))
                        },
                    ),
            )
    }

    fn render_import_workspace_toolbar(&self, colors: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let preview = self.ui_state.import_workspace_mode == ImportWorkspaceMode::Preview;
        let is_map_image = self.ui_state.active_right_panel == MapViewerRightPanel::MapImage;
        div()
            .flex_none()
            .occlude()
            .px(px(9.))
            .py(px(4.))
            .bg(colors.paper)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation()
            })
            .child(
                div().flex().items_center().gap(px(2.))
                    .children([
                        (ImportWorkspaceMode::Preview, if is_map_image {
                            t!("MapViewer.import.workspace.stage_tile_preview")
                        } else {
                            t!("MapViewer.import.workspace.stage_conversion_preview")
                        }),
                        (ImportWorkspaceMode::Placement, if is_map_image {
                            t!("MapViewer.import.workspace.stage_position_and_write")
                        } else {
                            t!("MapViewer.import.workspace.stage_world_placement")
                        }),
                    ].into_iter().map(|(mode, label)| {
                        super::panels::mode_button(colors, label, self.ui_state.import_workspace_mode == mode)
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                if this.ui_state.import_workspace_mode != mode {
                                    this.set_import_workspace_mode(mode, cx);
                                }
                                cx.stop_propagation();
                            }))
                    })),
            )
            // Source replacement lives in the dedicated right inspector card.
            // Avoid duplicating the same action in a cramped central toolbar.
            .child(div().flex_1())
            .when(
                preview && self.ui_state.active_right_panel == MapViewerRightPanel::Generator,
                |toolbar| toolbar.child(self.obj_import_actions(colors, cx)),
            )
            .when(preview && self.ui_state.active_right_panel == MapViewerRightPanel::ImageGenerator,
                |bar| bar.child(self.image_import_actions(colors, cx)))
            .when(is_map_image, |bar| {
                bar.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(colors.text_secondary)
                        .child(self.workflow_status_label()),
                )
            })
            .when(
                is_map_image && !preview && !self.installing_to_player(),
                |bar| {
                    bar.child(
                        choice::chip(
                            colors,
                            if self.placement_inspector_visible() {
                                t!("MapViewer.import.workspace.hide_thumbnail")
                            } else {
                                t!("MapViewer.import.workspace.show_thumbnail")
                            },
                            false,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _event, _window, cx| {
                                this.toggle_placement_inspector(cx)
                            }),
                        ),
                    )
                },
            )
            .when(
                preview && !is_map_image,
                |bar| {
                    bar.child(
                        choice::chip(colors, t!("MapViewer.import.workspace.reset_view"), false)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _event, _window, cx| {
                                    this.reset_preview_3d_camera(cx)
                                }),
                            ),
                    )
                },
            )
    }

    pub(super) fn render_import_result(&self, colors: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let body = match self.ui_state.active_right_panel {
            MapViewerRightPanel::MapImage => self.render_map_image_comparison(colors),
            MapViewerRightPanel::ImageGenerator => self.render_block_comparison(colors, cx),
            MapViewerRightPanel::Generator => self.render_obj_source_comparison(colors, cx),
            _ => self.render_import_block_canvas(colors, cx),
        };
        div()
            .size_full()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .p(px(8.0))
            .flex()
            .flex_col()
            .child(body)
    }

    pub(super) fn stack_source_and_result(&self) -> bool {
        if self.world3d.import_controls_3d {return true;}
        let width = self.window_width - super::layout::IDE_ACTIVITY_WIDTH
            - if self.ui_state.parameters_hidden { 0. } else { self.ui_state.right_panel_width + super::layout::IDE_SPLITTER_WIDTH };
        // Prefer side-by-side when stacking would leave two tiny letterboxes.
        let free_height = self.window_height - if self.ui_state.bottom_panel_open { self.ui_state.bottom_panel_height } else { 0. };
        width < 520. && free_height > 650.
    }

    /// Real OBJ source geometry versus the generated block mesh. Both consume
    /// immutable GPU scene snapshots; no triangulation or file IO occurs in Paint.
    fn render_obj_source_comparison(&self, colors: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let narrow = self.stack_source_and_result();
        div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .flex()
            .when(narrow, |pane| pane.flex_col())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .child(import_preview_label(
                        colors,
                        t!("MapViewer.import.workspace.source_model_label"),
                    ))
                    .when_some(
                        self.generator.original_preview.as_ref(),
                        |panel, original| {
                            // Both panes share the same camera orientation, zoom/FOV,
                            // scene rotation and mirror flags. The source mesh was
                            // normalized to [-1, 1] and has its own fit scale,
                            // but the viewing transform is otherwise identical
                            // to the voxel result (no independent orbit camera).
                            let (camera, transform) = super::preview_3d_source::viewport_parameters(
                                [0.0; 3],
                                0.72,
                                self.preview_3d.camera,
                                self.preview_3d.model_rotation,
                            );
                            let source = original.scene_view.with_camera(camera);
                            let scene = source
                                .with_scene_transform(transform * original.source_normalization)
                                .unwrap_or(source);
                            panel
                                .child(
                                    div().h(px(25.)).flex_none().px(px(9.)).line_height(px(25.))
                                        .truncate().text_size(px(11.5)).text_color(colors.text_secondary)
                                        .child(t!(
                                            "MapViewer.import.workspace.source_model_stats",
                                            triangles = original.total_triangles,
                                            preview = original.displayed_triangles,
                                            materials = if original.textured_materials > 0 {
                                                t!(
                                                    "MapViewer.import.workspace.textured_materials",
                                                    count = original.textured_materials
                                                )
                                            } else {
                                                t!("MapViewer.import.workspace.mtl_diffuse_materials")
                                            },
                                        )),
                                )
                                .child(
                                    self.preview_pointer_surface(colors, cx)
                                        .child(gpui_3d::scene_view::element(Arc::new(scene))),
                                )
                        },
                    )
                    .when(self.generator.original_preview.is_none(), |panel| {
                        panel.child(import_preview_label(
                            colors,
                            if self.generator.preview_result_active {
                                t!(
                                    "MapViewer.import.workspace.source_preview_unavailable"
                                )
                            } else {
                                t!("MapViewer.import.workspace.source_preview_preparing")
                            },
                        ))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .child(self.render_import_block_canvas(colors, cx)),
            )
    }

    /// Commit only complete, valid numeric values. Mid-edit strings never run conversions.
    pub(super) fn commit_import_numeric_axis(
        &mut self,
        axis: ImportNumericAxis,
        cx: &mut Context<Self>,
    ) {
        let (parsed, previous, min, max) = match axis {
            ImportNumericAxis::MapColumns => {
                let other = self.map_image.options.rows.max(1);
                let max = (1024 / other).min(64);
                (
                    self.num_map_columns.parse(cx, 1, max),
                    self.map_image.options.columns,
                    1,
                    max,
                )
            }
            ImportNumericAxis::MapRows => {
                let other = self.map_image.options.columns.max(1);
                let max = (1024 / other).min(64);
                (
                    self.num_map_rows.parse(cx, 1, max),
                    self.map_image.options.rows,
                    1,
                    max,
                )
            }
            ImportNumericAxis::ImageWidth => (
                self.num_image_width.parse(cx, 1, 512),
                self.image_generator.options.width,
                1,
                512,
            ),
            ImportNumericAxis::ImageHeight => (
                self.num_image_height.parse(cx, 1, 512),
                self.image_generator.options.height,
                1,
                512,
            ),
            ImportNumericAxis::ObjSize => (
                self.num_obj_size.parse(cx, 1, 384),
                u32::from(self.generator.options.longest_side_blocks),
                1,
                384,
            ),
        };
        if let Some(value) = parsed {
            if value != previous {
                match axis {
                    ImportNumericAxis::MapColumns => {
                        self.set_grid_size(GridAxis::Columns, value, cx);
                    }
                    ImportNumericAxis::MapRows => {
                        self.set_grid_size(GridAxis::Rows, value, cx);
                    }
                    ImportNumericAxis::ImageWidth => {
                        self.set_image_dimension(ImageAxis::Width, value, cx);
                    }
                    ImportNumericAxis::ImageHeight => {
                        self.set_image_dimension(ImageAxis::Height, value, cx);
                    }
                    ImportNumericAxis::ObjSize => {
                        self.set_obj_precision_size(value as u16, cx);
                    }
                }
            }
        } else {
            self.status = t!(
                "MapViewer.import.workspace.numeric_axis_invalid",
                min = min,
                max = max,
                previous = previous,
            );
        }
        // Normalize leading zeros and restore invalid edits without forcing a new task.
        match axis {
            ImportNumericAxis::MapColumns => self
                .num_map_columns
                .sync(self.map_image.options.columns, cx),
            ImportNumericAxis::MapRows => self.num_map_rows.sync(self.map_image.options.rows, cx),
            ImportNumericAxis::ImageWidth => self
                .num_image_width
                .sync(self.image_generator.options.width, cx),
            ImportNumericAxis::ImageHeight => self
                .num_image_height
                .sync(self.image_generator.options.height, cx),
            ImportNumericAxis::ObjSize => self
                .num_obj_size
                .sync(u32::from(self.generator.options.longest_side_blocks), cx),
        }
        cx.notify();
    }

    /// External files reuse exactly the same source-change and cancellable preview tasks as
    /// the picker. Never interpret a dropped image/OBJ as a structure write.
    pub(super) fn import_source_paths_from_drop(
        &mut self,
        paths: &[std::path::PathBuf],
        cx: &mut Context<Self>,
    ) {
        let panel = self.ui_state.active_right_panel;
        if paths.len() != 1 {
            self.status = t!("MapViewer.import.workspace.drop_single_source_only");
            cx.notify();
            return;
        }
        let path = &paths[0];
        if !is_import_source_path_for_panel(path, panel) {
            return;
        }
        let path = path.clone();
        match panel {
            MapViewerRightPanel::Generator => self.set_generator_obj_source(path, cx),
            MapViewerRightPanel::ImageGenerator => self.set_image_generator_source(path, cx),
            MapViewerRightPanel::MapImage => self.set_map_image_source(path, cx),
            _ => return,
        }
        // All three shared source setters now switch to Preview themselves.
    }

    /// Shared entry point for every import mode. The file picker is not buried in settings.
    fn choose_import_source_from_workspace(&mut self, cx: &mut Context<Self>) {
        match self.ui_state.active_right_panel {
            MapViewerRightPanel::Generator => self.choose_generator_obj(cx),
            MapViewerRightPanel::ImageGenerator => self.choose_generator_image(cx),
            MapViewerRightPanel::MapImage => self.choose_map_source(cx),
            _ => {}
        }
    }

    /// A single drop target: no source inspector, disabled exports or inactive
    /// placement commands until there is a document to operate on.
    fn render_import_source_empty_state(
        &self,
        colors: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let (icon, title, description, action) = match self.ui_state.workspace() {
            Workspace::Model => (
                lucide_gpui::icon!(blocks), t!("MapViewer.studio.model"),
                t!("MapViewer.studio.drop_model"), t!("MapViewer.studio.choose_model"),
            ),
            Workspace::Pixels => (
                lucide_gpui::icon!(image), t!("MapViewer.import.workspace.empty_image_block_title"),
                t!("MapViewer.studio.drop_image"), t!("MapViewer.import.workspace.choose_image_action"),
            ),
            _ => (
                lucide_gpui::icon!(layers), t!("MapViewer.import.workspace.empty_map_title"),
                t!("MapViewer.studio.drop_image"), t!("MapViewer.import.workspace.choose_image_action"),
            ),
        };
        div()
            .size_full()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .px(px(16.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(480.))
                    .max_h_full()
                    .overflow_y_scrollbar()
                    .py(px(12.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .text_center()
                    .gap(px(10.))
                    .child(div().flex_none().size(px(68.)).rounded(px(18.))
                        .bg(colors.accent.alpha(0.09)).flex().items_center().justify_center().mb(px(6.))
                        .child(crate::ui::components::icon::themed_icon(icon, 34., colors.accent)))
                    .child(
                        div()
                            .text_size(px(21.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text_primary)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .line_height(px(20.0))
                            .text_color(colors.text_secondary).mb(px(10.))
                            .child(description),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_center()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                primary_button(colors, "map-import-choose-source", action)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _event, _window, cx| {
                                            this.choose_import_source_from_workspace(cx);
                                        }),
                                    ),
                            )
                            .when(
                                self.ui_state.active_right_panel == MapViewerRightPanel::MapImage
                                    && !self.map_image_operation_busy()
                                    && !self.map_write_busy(),
                                |row| row.child(self.map_bundle_button(colors, cx)),
                            ),
                    ),
            )
    }

    pub(super) fn render_import_block_canvas(
        &self,
        colors: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let owner_ready = match self.ui_state.active_right_panel {
            MapViewerRightPanel::Generator => self.generator.preview_result_active,
            MapViewerRightPanel::ImageGenerator => self.image_generator.preview_result_active,
            _ => false,
        };
        div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .child(import_preview_label(
                colors,
                if owner_ready {
                    t!("MapViewer.import.workspace.block_result_controls_hint")
                } else {
                    t!("MapViewer.import.workspace.block_result_empty_hint")
                },
            ))
            .when(owner_ready && (self.ui_state.active_right_panel == MapViewerRightPanel::Generator
                || self.preview_3d.mesh.is_none()), |panel| {
                panel.child(
                    div().flex_none().px(px(9.)).min_h(px(25.)).flex().items_center()
                        .gap(px(8.0)).text_size(px(11.5)).text_color(colors.text_secondary)
                        .child(self.preview_3d_status_label())
                        .when(
                            self.preview_3d.mesh.is_none() && !self.preview_3d.render_in_flight,
                            |row| {
                                row.child(
                                    secondary_button(
                                        colors,
                                        "map-import-rebuild-3d-preview",
                                        t!("MapViewer.import.workspace.reload_3d_preview"),
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.refresh_import_preview_3d(cx);
                                        }),
                                    ),
                                )
                            },
                        ),
                )
            })
            .when(owner_ready, |panel| {
                panel.child(self.render_preview_3d_canvas(
                    colors,
                    self.preview_3d.mesh.clone(),
                    self.preview_3d.camera,
                    self.preview_3d.model_rotation,
                    cx,
                ))
            })
    }
}

pub(super) fn import_preview_label(colors: &ThemeColors, text: impl Into<SharedString>) -> Div {
    div().px(px(9.)).py(px(7.)).min_w(px(0.)).flex_none()
        .border_b_1().border_color(colors.border).bg(colors.paper)
        .text_size(px(12.)).line_height(px(17.)).font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text_primary).child(text.into())
}

pub(super) fn is_import_source_path_for_panel(
    path: &std::path::Path,
    panel: MapViewerRightPanel,
) -> bool {
    let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
        return false;
    };
    match panel {
        MapViewerRightPanel::Generator => matches!(
            extension.to_ascii_lowercase().as_str(),
            "obj" | "gltf" | "glb"
        ),
        MapViewerRightPanel::ImageGenerator | MapViewerRightPanel::MapImage => {
            ["png", "jpg", "jpeg", "tga", "webp"]
                .into_iter()
                .any(|allowed| extension.eq_ignore_ascii_case(allowed))
        }
        _ => false,
    }
}

#[cfg(test)]
mod import_drop_tests {
    use super::{MapViewerRightPanel, is_import_source_path_for_panel};
    use std::path::Path;

    #[test]
    fn each_import_tool_accepts_only_its_own_source_format() {
        assert!(is_import_source_path_for_panel(
            Path::new("avatar.OBJ"),
            MapViewerRightPanel::Generator
        ));
        assert!(!is_import_source_path_for_panel(
            Path::new("avatar.png"),
            MapViewerRightPanel::Generator
        ));
        for panel in [
            MapViewerRightPanel::MapImage,
            MapViewerRightPanel::ImageGenerator,
        ] {
            assert!(is_import_source_path_for_panel(
                Path::new("image.PNG"),
                panel
            ));
            assert!(is_import_source_path_for_panel(
                Path::new("image.webp"),
                panel
            ));
            assert!(!is_import_source_path_for_panel(
                Path::new("image.obj"),
                panel
            ));
            assert!(!is_import_source_path_for_panel(
                Path::new("data.mcstructure"),
                panel
            ));
        }
    }
}
