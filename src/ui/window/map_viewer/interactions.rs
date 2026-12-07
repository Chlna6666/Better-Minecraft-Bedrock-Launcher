use super::editor::{copy_chunks, pasted_chunk_targets};
use super::import_preview;
use super::input::{integer, optional_integer, zoom_scale};
use super::mcstructure;
use super::menus::context_menu_chunk;
use super::model::*;
use super::panels::*;
use super::prelude::*;
use super::region_package;
use super::render_support::backend_label;
use super::selection::SelectionBound;
use super::tile_cache::render_image_pixels;
use super::tile_render::{
    RenderTilePlan, TileBatchRequest, open_map_render_session, render_tile_batch_stream,
};
use super::tile_state::ReadyTile;
use super::viewport::{coordinate_text, screen_position};
use crate::core::version::launch_versions::LaunchVersionEntry;
use crate::tasks::TaskStage;
use crate::tasks::task_manager::ProgressUpdate;
use crate::ui::state::launcher::LauncherState;
use crate::ui::state::local_versions::LocalVersionsState;
use std::io::Cursor;

const SELECTION_RESIZE_HIT_TOLERANCE_PX: f32 = 12.0;

struct CopyChunkComplete {
    copied_chunk: CopiedChunkData,
    preview_images: BTreeMap<ChunkPos, CopiedChunkPreviewImage>,
    preview_error: Option<String>,
}

impl View {
    pub(super) fn begin_edit_toast(
        &mut self,
        message: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.status = message.into();
        cx.notify();
    }

    pub(super) fn resolve_edit_toast(
        &mut self,
        _kind: toast::ToastKind,
        message: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.status = message.into();
        cx.notify();
    }

    pub(super) fn begin_task_toast(
        &mut self,
        _task_id: &str,
        message: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.status = message.into();
        cx.notify();
    }

    pub(super) fn resolve_task_toast(
        &mut self,
        _task_id: &str,
        _kind: toast::ToastKind,
        message: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.status = message.into();
        cx.notify();
    }

    pub(super) fn map_shortcuts_allowed(&self, window: &Window, cx: &App) -> bool {
        !self.text_input_focused(window, cx) && self.map_focus_handle.is_focused(window)
    }

    pub(super) fn set_mode(&mut self, mode: ViewerMode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.invalidate_tiles(cx);
        self.ensure_visible_tiles(cx);
        cx.notify();
    }

    pub(super) fn set_dimension(&mut self, dimension: Dimension, cx: &mut Context<Self>) {
        if self.map_write_busy() {
            return;
        }
        if self.dimension == dimension {
            return;
        }
        self.dimension = dimension;
        self.context_menu = None;
        self.advanced_slime_scan = None;
        self.advanced_slime_scan_dialog = None;
        self.cancel_professional_overlay_query();
        self.cancel_slime_farm_candidate_query();
        self.professional.reset_for_dimension_change();
        self.replace_paste_preview_images(Vec::new(), cx);
        self.sync_2d_volume_selection(cx);
        self.sync_world3d_import_preview(cx);
        self.sync_world3d_chunk_clipboard(cx);
        self.set_professional_detail(None, cx);
        self.db_tree = DbTreeState::default();
        self.recenter_on_next_metadata = true;
        self.refresh_metadata(cx);
    }

    pub(super) fn step_y(&mut self, delta: i32, cx: &mut Context<Self>) {
        let (min_y, max_y) = ChunkPos {
            x: 0,
            z: 0,
            dimension: self.dimension,
        }
        .y_range(ChunkVersion::New);
        if min_y > max_y {
            return;
        }
        self.y_layer = self.y_layer.saturating_add(delta).clamp(min_y, max_y);
        if matches!(
            self.mode,
            ViewerMode::Biome | ViewerMode::Layer | ViewerMode::Cave
        ) {
            self.invalidate_tiles(cx);
            self.ensure_visible_tiles(cx);
        }
        cx.notify();
    }

    pub(super) fn zoom_at(&mut self, position: Point<Pixels>, factor: f32, cx: &mut Context<Self>) {
        self.mark_viewport_interaction();
        self.viewport.zoom_at(position, factor);
        self.mark_viewport_render_dirty();
        self.invalidate_overlay_queries();
        self.context_menu = None;
        self.ensure_visible_tiles_throttled(cx);
        self.professional.pending_overlay_refresh = true;
        self.schedule_viewport_idle_refresh(cx);
        let colors = self.theme_colors(cx);
        self.sync_interaction_snapshot(colors, cx);
        cx.notify();
    }

    pub(super) fn zoom_by_center(&mut self, factor: f32, cx: &mut Context<Self>) {
        self.zoom_at(
            point(
                px(self.viewport.width / 2.0),
                px(self.viewport.height / 2.0),
            ),
            factor,
            cx,
        );
    }

    pub(super) fn recenter_to_spawn(&mut self, cx: &mut Context<Self>) {
        self.recenter_on_next_metadata = true;
        self.refresh_metadata(cx);
    }

    pub(super) fn redraw_bypassing_cache(&mut self, cx: &mut Context<Self>) {
        self.bypass_cache_active = true;
        self.invalidate_tiles(cx);
        self.ensure_visible_tiles(cx);
        cx.notify();
    }

    pub(super) fn toggle_render_backend(&mut self, cx: &mut Context<Self>) {
        match (self.render_backend, self.render_gpu_backend) {
            (RenderBackend::Cpu, _) => {
                self.render_backend = RenderBackend::Auto;
                self.render_gpu_backend = RenderGpuBackend::Auto;
            }
            (RenderBackend::Auto, _) => {
                self.render_backend = RenderBackend::Wgpu;
                #[cfg(target_os = "windows")]
                {
                    self.render_gpu_backend = RenderGpuBackend::Dx11;
                }
                #[cfg(not(target_os = "windows"))]
                {
                    self.render_gpu_backend = RenderGpuBackend::Vulkan;
                }
            }
            (RenderBackend::Wgpu, RenderGpuBackend::Dx11) => {
                self.render_backend = RenderBackend::Cpu;
                self.render_gpu_backend = RenderGpuBackend::Auto;
            }
            _ => {
                self.render_backend = RenderBackend::Cpu;
                self.render_gpu_backend = RenderGpuBackend::Auto;
            }
        }
        self.status = t!(
            "MapViewer.msg.backend_fixed",
            backend = backend_label(self.render_backend, self.render_gpu_backend)
        );
        self.invalidate_tiles(cx);
        self.refresh_render_session(cx);
        self.ensure_visible_tiles(cx);
        cx.notify();
    }

    pub(super) fn toggle_top_more(&mut self, cx: &mut Context<Self>) {
        self.ui_state.top_more_open = !self.ui_state.top_more_open;
        self.context_menu = None;
        self.player_workspace.item_context_menu = None;
        self.player_workspace.item_context_copy_open = false;
        cx.notify();
    }

    pub(super) fn close_top_more(&mut self) {
        self.ui_state.top_more_open = false;
    }

    pub(super) fn close_all_menus(&mut self, cx: &mut Context<Self>) {
        let changed = self.context_menu.take().is_some()
            || self.professional.entity_context_target.take().is_some()
            || self.player_workspace.item_context_menu.take().is_some()
            || self.players.context_target.take().is_some()
            || self.ui_state.top_more_open
            || self.ui_state.context_more_open
            || self.ui_state.context_paste_open;
        self.ui_state.top_more_open = false;
        self.player_workspace.item_context_copy_open = false;
        self.ui_state.context_more_open = false;
        self.ui_state.context_paste_open = false;
        if changed {
            cx.notify();
        }
    }

    pub(super) fn handle_action(&mut self, action: MapViewerAction, cx: &mut Context<Self>) {
        match action {
            MapViewerAction::SetMode(mode) => self.set_mode(mode, cx),
            MapViewerAction::StepY(delta) => self.step_y(delta, cx),
            MapViewerAction::ZoomBy(factor) => self.zoom_by_center(factor, cx),
            MapViewerAction::ImportStructureFile => self.open_import_structure_dialog(cx),
            MapViewerAction::ShowWorld3dEditor => self.show_world3d_editor_window(cx),
            MapViewerAction::ToggleTopMore => self.toggle_top_more(cx),
            MapViewerAction::ToggleLeftPanel => self.toggle_left_panel(cx),
            MapViewerAction::ToggleLeftPanelKind(panel) => self.toggle_left_panel_kind(panel, cx),
            MapViewerAction::ToggleBottomTab(tab) => self.toggle_bottom_tab(tab, cx),
            MapViewerAction::ToggleRightPanel(panel) => self.toggle_right_panel_kind(panel, cx),
            MapViewerAction::BeginRightSelectionAt(position) => {
                let stage_bounds = Bounds::new(
                    self.center_stage_origin(),
                    size(px(self.viewport.width), px(self.viewport.height)),
                );
                if stage_bounds.contains(&position) {
                    self.begin_right_selection(position, cx);
                } else {
                    self.close_all_menus(cx);
                }
            }
            MapViewerAction::EndRightSelectionAt(position) => {
                if self.right_selection_drag.is_some() {
                    self.end_right_selection(position, cx);
                } else {
                    self.release_pointer_captures("menu overlay right mouse up", cx);
                }
            }
            MapViewerAction::CloseMenus => self.close_all_menus(cx),
        }
    }

    pub(super) fn toggle_axis(&mut self, cx: &mut Context<Self>) {
        self.overlay_options.axis = !self.overlay_options.axis;
        cx.notify();
    }

    pub(super) fn toggle_dense_grid(&mut self, cx: &mut Context<Self>) {
        self.overlay_options.dense_grid = !self.overlay_options.dense_grid;
        cx.notify();
    }

    pub(super) fn toggle_ruler(&mut self, cx: &mut Context<Self>) {
        self.overlay_options.ruler = !self.overlay_options.ruler;
        cx.notify();
    }

    pub(super) fn toggle_player_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay_options.players = !self.overlay_options.players;
        self.last_synced_canvas_snapshot_key = None;
        if self.overlay_options.players && self.players.players.is_empty() {
            self.refresh_players(cx);
            return;
        }
        let colors = self.theme_colors(cx);
        self.sync_canvas_snapshot(colors, cx);
        cx.notify();
    }

    pub(super) fn open_player_marker_context(
        &mut self,
        marker_index: usize,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(marker) = self
            .markers
            .get(&self.dimension)
            .and_then(|markers| markers.get(marker_index))
            .cloned()
        else {
            return;
        };
        let Some(player_id) = marker.player_id.clone() else {
            return;
        };
        self.drag = None;
        self.right_selection_drag = None;
        self.players.context_target = Some(player_id);
        self.professional.entity_context_target = None;
        self.context_menu = Some(ContextMenuState {
            position,
            block_x: marker.x,
            block_z: marker.z,
        });
        self.ui_state.top_more_open = false;
        self.ui_state.context_more_open = false;
        self.ui_state.context_paste_open = false;
        cx.notify();
    }

    pub(super) fn toggle_right_panel(&mut self, cx: &mut Context<Self>) {
        if self.ui_state.right_panel_open {
            self.close_right_panel(cx);
            return;
        }
        self.ui_state.set_right_panel_open(true);
        self.update_viewport_after_dock_change(cx);
        cx.notify();
    }

    pub(super) fn close_right_panel(&mut self, cx: &mut Context<Self>) {
        if !self.ui_state.right_panel_open {
            return;
        }
        if self.ui_state.active_right_panel == MapViewerRightPanel::Player {
            self.close_player_workspace(cx);
            return;
        }
        if self.ui_state.active_right_panel == MapViewerRightPanel::Preview3d {
            self.clear_preview_3d_resources(false);
        }
        if self.ui_state.active_right_panel == MapViewerRightPanel::MapImage {
            self.release_map_image_preview();
        }
        if matches!(
            self.ui_state.active_right_panel,
            MapViewerRightPanel::Generator | MapViewerRightPanel::ImageGenerator
        ) {
            self.release_live_preview(self.ui_state.active_right_panel);
        }
        self.ui_state.set_right_panel_open(false);
        self.update_viewport_after_dock_change(cx);
        cx.notify();
    }

    pub(super) fn open_right_nbt_panel(&mut self, cx: &mut Context<Self>) {
        if self.ui_state.active_right_panel == MapViewerRightPanel::Preview3d {
            self.clear_preview_3d_resources(false);
        }
        self.ui_state.active_right_panel = MapViewerRightPanel::Nbt;
        self.ui_state.set_right_panel_open(true);
        self.update_viewport_after_dock_change(cx);
        cx.notify();
    }

    pub(super) fn open_right_player_panel(&mut self, cx: &mut Context<Self>) {
        self.ensure_player_item_catalog(cx);
        if self.ui_state.active_right_panel == MapViewerRightPanel::Preview3d {
            self.clear_preview_3d_resources(false);
        }
        self.ui_state.active_right_panel = MapViewerRightPanel::Player;
        self.ui_state.set_right_panel_open(true);
        self.update_viewport_after_dock_change(cx);
        cx.notify();
    }

    pub(super) fn open_right_preview_3d_panel(&mut self, cx: &mut Context<Self>) {
        self.show_right_preview_3d_panel(cx);
        cx.notify();
    }

    pub(super) fn show_right_preview_3d_panel(&mut self, cx: &mut Context<Self>) {
        if self.import_active() {
            self.set_import_workspace_mode(super::state::ImportWorkspaceMode::Preview, cx);
            return;
        }
        self.ui_state.active_right_panel = MapViewerRightPanel::Preview3d;
        self.ui_state.set_right_panel_open(true);
        self.update_viewport_after_dock_change(cx);
    }

    pub(super) fn update_viewport_after_dock_change(&mut self, cx: &mut Context<Self>) {
        self.ui_state
            .clamp_sizes(self.window_width, self.window_height);
        let size = size(px(self.window_width), px(self.window_height));
        if self.viewport.set_size(self.center_stage_size(size)) {
            self.invalidate_overlay_queries();
            self.ensure_visible_tiles(cx);
            self.refresh_professional_render_caches(cx);
            self.refresh_professional_overlays(cx);
        }
    }

    pub(super) fn toggle_left_panel(&mut self, cx: &mut Context<Self>) {
        self.ui_state.left_panel_open = !self.ui_state.left_panel_open;
        let size = size(px(self.window_width), px(self.window_height));
        if self.viewport.set_size(self.center_stage_size(size)) {
            self.invalidate_overlay_queries();
            self.ensure_visible_tiles(cx);
            self.refresh_professional_render_caches(cx);
            self.refresh_professional_overlays(cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_left_panel_kind(
        &mut self,
        panel: MapViewerLeftPanel,
        cx: &mut Context<Self>,
    ) {
        if self.ui_state.left_panel_open && self.ui_state.active_left_panel == panel {
            if panel == MapViewerLeftPanel::Players {
                self.close_player_workspace(cx);
            } else {
                self.toggle_left_panel(cx);
            }
            return;
        }
        self.ui_state.active_left_panel = panel;
        self.ui_state.left_panel_open = true;
        if panel == MapViewerLeftPanel::Players {
            self.ensure_player_item_catalog(cx);
            self.player_workspace.center = PlayerWorkspaceCenter::Inventory;
            if self.players.players.is_empty() {
                self.player_workspace.open_first_after_refresh = true;
                self.refresh_players(cx);
            } else if let Some(id) = super::players::preferred_player_id(&self.players.players) {
                self.player_workspace.open_first_after_refresh = false;
                self.open_player_workspace(id, PlayerWorkspaceCenter::Inventory, cx);
                return;
            }
        } else if self.ui_state.active_right_panel == MapViewerRightPanel::Player {
            self.clear_player_workspace_context(cx);
            self.ui_state.set_right_panel_open(false);
        }
        self.update_viewport_after_dock_change(cx);
        cx.notify();
    }

    pub(super) fn toggle_bottom_panel(&mut self, cx: &mut Context<Self>) {
        self.ui_state.bottom_panel_open = !self.ui_state.bottom_panel_open;
        let size = size(px(self.window_width), px(self.window_height));
        if self.viewport.set_size(self.center_stage_size(size)) {
            self.invalidate_overlay_queries();
            self.ensure_visible_tiles(cx);
            self.refresh_professional_render_caches(cx);
            self.refresh_professional_overlays(cx);
        }
        cx.notify();
    }

    pub(super) fn set_bottom_tab(&mut self, tab: MapViewerBottomTab, cx: &mut Context<Self>) {
        self.ui_state.active_bottom_tab = tab;
        self.ui_state.bottom_panel_open = true;
        if tab == MapViewerBottomTab::History {
            self.refresh_history(cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_bottom_tab(&mut self, tab: MapViewerBottomTab, cx: &mut Context<Self>) {
        if self.ui_state.bottom_panel_open && self.ui_state.active_bottom_tab == tab {
            self.toggle_bottom_panel(cx);
        } else {
            self.set_bottom_tab(tab, cx);
        }
    }

    pub(super) fn toggle_right_panel_kind(
        &mut self,
        panel: MapViewerRightPanel,
        cx: &mut Context<Self>,
    ) {
        if panel == MapViewerRightPanel::Preview3d && self.import_active() {
            self.set_import_workspace_mode(super::state::ImportWorkspaceMode::Preview, cx);
            return;
        }
        if self.ui_state.right_panel_open && self.ui_state.active_right_panel == panel {
            self.close_right_panel(cx);
            return;
        }
        if self.ui_state.active_right_panel == MapViewerRightPanel::MapImage
            && panel != MapViewerRightPanel::MapImage
        {
            self.release_map_image_preview();
        }
        if self.ui_state.active_right_panel != panel
            && matches!(
                self.ui_state.active_right_panel,
                MapViewerRightPanel::Generator | MapViewerRightPanel::ImageGenerator
            )
        {
            self.release_live_preview(self.ui_state.active_right_panel);
            self.clear_live_structure_preview(cx);
        }
        if panel == MapViewerRightPanel::MapImage
            && self.players.players.is_empty()
            && !self.players.loading
        {
            self.refresh_players(cx);
        }
        match panel {
            MapViewerRightPanel::Nbt => self.open_right_nbt_panel(cx),
            MapViewerRightPanel::Player => self.open_right_player_panel(cx),
            MapViewerRightPanel::Preview3d => self.open_right_preview_3d_panel(cx),
            MapViewerRightPanel::Generator
            | MapViewerRightPanel::ImageGenerator
            | MapViewerRightPanel::MapImage => {
                if self.ui_state.active_right_panel == MapViewerRightPanel::Preview3d {
                    self.clear_preview_3d_resources(false);
                }
                self.ui_state.active_right_panel = panel;
                self.ui_state.import_workspace_mode = super::state::ImportWorkspaceMode::Preview;
                self.ui_state.set_right_panel_open(true);
                self.update_viewport_after_dock_change(cx);
                if panel == MapViewerRightPanel::Generator
                    && self.generator.preview_task_id.is_none()
                {
                    self.start_obj_live_preview(cx);
                }
                if panel == MapViewerRightPanel::ImageGenerator
                    && self.image_generator.preview_task_id.is_none()
                {
                    self.start_image_live_preview(cx);
                }
                if panel == MapViewerRightPanel::MapImage {
                    self.ensure_map_image_preview(cx);
                }
                cx.notify();
            }
        }
    }

    pub(super) fn toggle_context_more(&mut self, cx: &mut Context<Self>) {
        self.ui_state.context_more_open = !self.ui_state.context_more_open;
        cx.notify();
    }

    pub(super) fn toggle_context_paste(&mut self, cx: &mut Context<Self>) {
        self.ui_state.context_paste_open = !self.ui_state.context_paste_open;
        cx.notify();
    }

    pub(super) fn select_chunk_tree_tile_at(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let tile = self.viewport.screen_to_tile(position, self.active_layout);
        self.refresh_chunk_tree_for_tile(tile);
        self.ui_state.active_bottom_tab = MapViewerBottomTab::ChunkTree;
        self.ui_state.bottom_panel_open = true;
        self.status = t!("MapViewer.msg.tile_selected", x = tile.0, z = tile.1);
        let colors = self.theme_colors(cx);
        self.sync_canvas_snapshot(colors, cx);
        cx.notify();
    }

    pub(super) fn begin_right_panel_resize(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.mark_viewport_interaction();
        self.begin_exclusive_pointer_interaction();
        self.ui_state.dock_drag = Some(DockDragState {
            drag: DockDrag::RightPanel,
            start_x: position.x / px(1.0),
            start_y: position.y / px(1.0),
            start_size: self.ui_state.right_panel_width,
        });
        cx.notify();
    }

    pub(super) fn begin_bottom_panel_resize(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.mark_viewport_interaction();
        self.begin_exclusive_pointer_interaction();
        self.ui_state.dock_drag = Some(DockDragState {
            drag: DockDrag::BottomPanel,
            start_x: position.x / px(1.0),
            start_y: position.y / px(1.0),
            start_size: self.ui_state.bottom_panel_height,
        });
        cx.notify();
    }

    pub(super) fn update_dock_drag(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(drag) = self.ui_state.dock_drag else {
            return false;
        };
        match drag.drag {
            DockDrag::RightPanel => {
                self.mark_viewport_interaction();
                let delta = drag.start_x - position.x / px(1.0);
                self.ui_state.right_panel_width =
                    clamp_right_panel_width(drag.start_size + delta, self.window_width);
                let size = size(px(self.window_width), px(self.window_height));
                if self.viewport.set_size(self.center_stage_size(size)) {
                    self.invalidate_overlay_queries();
                    self.ensure_visible_tiles_throttled(cx);
                    self.professional.pending_overlay_refresh = true;
                    self.schedule_viewport_idle_refresh(cx);
                    let colors = self.theme_colors(cx);
                    self.sync_interaction_snapshot(colors, cx);
                }
            }
            DockDrag::BottomPanel => {
                self.mark_viewport_interaction();
                let delta = drag.start_y - position.y / px(1.0);
                self.ui_state.bottom_panel_height =
                    clamp_bottom_panel_height(drag.start_size + delta, self.window_height);
                let size = size(px(self.window_width), px(self.window_height));
                if self.viewport.set_size(self.center_stage_size(size)) {
                    self.invalidate_overlay_queries();
                    self.ensure_visible_tiles_throttled(cx);
                    self.professional.pending_overlay_refresh = true;
                    self.schedule_viewport_idle_refresh(cx);
                    let colors = self.theme_colors(cx);
                    self.sync_interaction_snapshot(colors, cx);
                }
            }
        }
        cx.notify();
        true
    }

    pub(super) fn end_dock_drag(&mut self, cx: &mut Context<Self>) -> bool {
        if self.ui_state.dock_drag.take().is_some() {
            #[cfg(target_os = "windows")]
            self.preview_3d.clear_surface();
            self.last_viewport_interaction = None;
            self.ensure_visible_tiles(cx);
            let colors = self.theme_colors(cx);
            self.sync_canvas_snapshot(colors, cx);
            cx.notify();
            return true;
        }
        false
    }

    pub(super) fn release_pointer_captures(
        &mut self,
        source: &'static str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.map_image.frame_auto_pan = None;
        let release = take_pointer_captures(
            &mut self.drag,
            &mut self.right_selection_drag,
            &mut self.preview_3d.drag,
            &mut self.ui_state.dock_drag,
        );
        let changed = self.map_image.frame_drag_position.take().is_some() || release.changed();
        if changed {
            log_pointer_capture_release(source, release);
            if release.dock_drag {
                #[cfg(target_os = "windows")]
                self.preview_3d.clear_surface();
            }
            if release.map_drag {
                self.mark_viewport_interaction();
            } else if release.dock_drag {
                self.last_viewport_interaction = None;
            }
            if release.map_drag || release.dock_drag {
                self.ensure_visible_tiles(cx);
                self.refresh_professional_render_caches(cx);
                self.schedule_viewport_idle_refresh(cx);
                self.last_drag_canvas_snapshot_sync = None;
                let colors = self.theme_colors(cx);
                self.sync_canvas_snapshot(colors, cx);
            }
            cx.notify();
        }
        changed
    }

    pub(super) fn cancel_pointer_captures(
        &mut self,
        source: &'static str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.map_image.frame_auto_pan = None;
        let release = take_pointer_captures(
            &mut self.drag,
            &mut self.right_selection_drag,
            &mut self.preview_3d.drag,
            &mut self.ui_state.dock_drag,
        );
        let changed = self.map_image.frame_drag_position.take().is_some() || release.changed();
        if changed {
            log_pointer_capture_release(source, release);
            if release.dock_drag {
                #[cfg(target_os = "windows")]
                self.preview_3d.clear_surface();
            }
            if release.map_drag {
                self.mark_viewport_interaction();
            } else if release.dock_drag {
                self.last_viewport_interaction = None;
            }
            if release.map_drag || release.dock_drag {
                self.ensure_visible_tiles(cx);
                self.refresh_professional_render_caches(cx);
                self.schedule_viewport_idle_refresh(cx);
                self.last_drag_canvas_snapshot_sync = None;
                let colors = self.theme_colors(cx);
                self.sync_canvas_snapshot(colors, cx);
            }
            cx.notify();
        }
        changed
    }

    pub(super) fn release_preview_3d_pointer_capture(
        &mut self,
        source: &'static str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !take_preview_3d_pointer_capture(&mut self.preview_3d.drag) {
            return false;
        }
        tracing::debug!(
            target: "bmcbl::ui::window::map_viewer::view",
            source,
            "map_viewer preview_3d_pointer_capture_released"
        );
        cx.notify();
        true
    }

    pub(super) fn begin_exclusive_pointer_interaction(&mut self) {
        self.map_image.frame_drag_position = None;
        self.map_image.frame_auto_pan = None;
        self.drag = None;
        self.right_selection_drag = None;
        self.preview_3d.drag = None;
        self.ui_state.dock_drag = None;
        self.context_menu = None;
        self.players.context_target = None;
        self.ui_state.top_more_open = false;
    }

    pub(super) fn begin_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.ui_state.dock_drag.is_some() {
            return;
        }
        if let Some(drag) = self.existing_selection_drag(position, SelectionPointerButton::Left) {
            self.mark_viewport_interaction();
            self.begin_exclusive_pointer_interaction();
            self.right_selection_drag = Some(drag);
            cx.notify();
            return;
        }
        self.mark_viewport_interaction();
        self.begin_exclusive_pointer_interaction();
        self.drag = Some(DragState {
            start: position,
            offset_x: self.viewport.offset_x,
            offset_y: self.viewport.offset_y,
            moved: false,
            last_position: position,
            last_movement_x: 0.0,
            last_movement_y: 0.0,
        });
        let colors = self.theme_colors(cx);
        self.sync_interaction_snapshot(colors, cx);
        cx.notify();
    }

    pub(super) fn update_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.update_dock_drag(position, cx) {
            return;
        }
        let Some(mut drag) = self.drag else {
            let old_chunk = (
                self.hover_block_x.div_euclid(16),
                self.hover_block_z.div_euclid(16),
            );
            let hover_changed = self.update_hover_block(position);
            if hover_changed {
                self.last_drag_canvas_snapshot_sync = None;
                self.sync_canvas_hover_label(cx);
                if self.overlay_options.load_risk
                    && old_chunk
                        != (
                            self.hover_block_x.div_euclid(16),
                            self.hover_block_z.div_euclid(16),
                        )
                {
                    cx.notify();
                }
            }
            return;
        };
        let dx = (position.x - drag.start.x) / px(1.0);
        let dy = (position.y - drag.start.y) / px(1.0);
        let mut overlay_invalidated = false;
        if !drag.moved && dx.hypot(dy) > MAP_CLICK_DRAG_THRESHOLD_PX {
            drag.moved = true;
            self.drag = Some(drag);
            self.mark_viewport_render_dirty();
            self.invalidate_overlay_queries();
            overlay_invalidated = true;
        }
        if let Some(active_drag) = self.drag.as_mut() {
            let movement_x = position.x - active_drag.last_position.x;
            let movement_y = position.y - active_drag.last_position.y;
            active_drag.last_position = position;
            active_drag.last_movement_x = movement_x.into();
            active_drag.last_movement_y = movement_y.into();
        }
        self.viewport.offset_x = drag.offset_x + (position.x - drag.start.x) / px(1.0);
        self.viewport.offset_y = drag.offset_y + (position.y - drag.start.y) / px(1.0);
        self.update_hover_block(position);
        self.mark_viewport_interaction();
        self.pending_viewport_refresh = true;
        self.professional.pending_overlay_refresh = true;
        self.schedule_viewport_idle_refresh(cx);
        let colors = self.theme_colors(cx);
        let now = Instant::now();
        let should_sync = self.last_drag_canvas_snapshot_sync.is_none_or(|last_sync| {
            now.saturating_duration_since(last_sync) >= DRAG_CANVAS_SYNC_INTERVAL
        });
        if should_sync {
            self.last_drag_canvas_snapshot_sync = Some(now);
            if overlay_invalidated {
                self.last_synced_canvas_snapshot_key = None;
                self.last_synced_tile_layer_snapshot_key = None;
                self.sync_canvas_snapshot(colors, cx);
            } else {
                self.sync_interaction_snapshot(colors, cx);
            }
            cx.notify();
            self.ensure_visible_tiles_throttled(cx);
        }
    }

    pub(super) fn end_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.end_dock_drag(cx) {
            return;
        }
        if let Some(drag) = self.drag.take() {
            self.mark_viewport_interaction();
            let dx = (position.x - drag.start.x) / px(1.0);
            let dy = (position.y - drag.start.y) / px(1.0);
            if !drag.moved && dx.hypot(dy) <= MAP_CLICK_DRAG_THRESHOLD_PX {
                self.select_chunk_tree_tile_at(position, cx);
                return;
            }
            self.ensure_visible_tiles(cx);
            self.refresh_professional_render_caches(cx);
            self.schedule_viewport_idle_refresh(cx);
            self.last_drag_canvas_snapshot_sync = None;
            let colors = self.theme_colors(cx);
            self.sync_canvas_snapshot(colors, cx);
            cx.notify();
        }
    }

    pub(super) fn chunk_at_stage_position(&self, position: Point<Pixels>) -> ChunkPos {
        let (block_x, block_z) = self.viewport.screen_to_block(position, self.active_layout);
        chunk_from_block(block_x, block_z, self.dimension)
    }

    fn selection_screen_bounds(&self, selection: ChunkSelection) -> Option<SelectionScreenBounds> {
        let bounds = selection.bounds();
        let (left, top) = screen_position(
            self.viewport,
            self.active_layout,
            bounds.min_chunk_x.saturating_mul(16),
            bounds.min_chunk_z.saturating_mul(16),
        )?;
        let (right, bottom) = screen_position(
            self.viewport,
            self.active_layout,
            bounds.max_chunk_x.saturating_add(1).saturating_mul(16),
            bounds.max_chunk_z.saturating_add(1).saturating_mul(16),
        )?;
        Some(SelectionScreenBounds {
            left,
            top,
            right,
            bottom,
        })
    }

    fn existing_selection_drag(
        &self,
        local_position: Point<Pixels>,
        button: SelectionPointerButton,
    ) -> Option<RightSelectionDrag> {
        let selection = self.professional.selection?;
        let chunk = self.chunk_at_stage_position(local_position);
        let target = self.selection_screen_bounds(selection).map_or(
            ExistingSelectionTarget::Outside,
            |bounds| {
                existing_selection_target(local_position, bounds, SELECTION_RESIZE_HIT_TOLERANCE_PX)
            },
        );
        Some(RightSelectionDrag::existing_for_button(
            local_position,
            chunk,
            selection,
            target,
            button,
        ))
    }

    pub(super) fn set_selection_from_drag(
        &mut self,
        drag: RightSelectionDrag,
        cx: &mut Context<Self>,
    ) {
        self.professional.selection = Some(drag.selection());
        self.sync_2d_volume_selection(cx);
        self.professional.detail_generation = self.professional.detail_generation.saturating_add(1);
        self.cancel_slime_farm_candidate_query();
        self.professional.slime_farm_candidates = None;
        self.professional.selection_stats = None;
        self.clear_paste_preview_state(cx);
        self.invalidate_preview_3d_mesh();
        let bounds = drag.selection().bounds();
        self.status = t!(
            "MapViewer.msg.chunk_selected",
            x1 = bounds.min_chunk_x,
            x2 = bounds.max_chunk_x,
            z1 = bounds.min_chunk_z,
            z2 = bounds.max_chunk_z
        );
        let colors = self.theme_colors(cx);
        self.sync_canvas_snapshot(colors, cx);
    }

    pub(super) fn begin_right_selection(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.ui_state.dock_drag.is_some() {
            return;
        }
        let local_position = self.stage_local_position(position);
        let chunk = self.chunk_at_stage_position(local_position);
        let drag = self
            .existing_selection_drag(local_position, SelectionPointerButton::Right)
            .unwrap_or_else(|| RightSelectionDrag::new(local_position, chunk));
        self.begin_exclusive_pointer_interaction();
        self.right_selection_drag = Some(drag);
        tracing::debug!(
            target: "bmcbl::ui::window::map_viewer::view",
            chunk_x = chunk.x,
            chunk_z = chunk.z,
            intent = ?drag.intent,
            "map_viewer right_selection_begin"
        );
        cx.notify();
    }

    pub(super) fn update_right_selection(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(mut drag) = self.right_selection_drag else {
            return;
        };
        let local_position = self.stage_local_position(position);
        let chunk = self.chunk_at_stage_position(local_position);
        if right_selection_moved(
            drag.start_position,
            local_position,
            MAP_CLICK_DRAG_THRESHOLD_PX,
        ) {
            drag.moved = true;
        }
        if drag.current_chunk == chunk {
            self.right_selection_drag = Some(drag);
            return;
        }
        drag.current_chunk = chunk;
        self.right_selection_drag = Some(drag);
        if drag.moved
            && drag.changes_selection()
            && self.professional.selection != Some(drag.selection())
        {
            self.set_selection_from_drag(drag, cx);
        }
        tracing::debug!(
            target: "bmcbl::ui::window::map_viewer::view",
            start_x = drag.start_chunk.x,
            start_z = drag.start_chunk.z,
            current_x = drag.current_chunk.x,
            current_z = drag.current_chunk.z,
            moved = drag.moved,
            "map_viewer right_selection_update"
        );
        cx.notify();
    }

    pub(super) fn end_right_selection(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(mut drag) = self.right_selection_drag.take() else {
            return;
        };
        let local_position = self.stage_local_position(position);
        drag.current_chunk = self.chunk_at_stage_position(local_position);
        if right_selection_moved(
            drag.start_position,
            local_position,
            MAP_CLICK_DRAG_THRESHOLD_PX,
        ) {
            drag.moved = true;
        }
        tracing::debug!(
            target: "bmcbl::ui::window::map_viewer::view",
            start_x = drag.start_chunk.x,
            start_z = drag.start_chunk.z,
            end_x = drag.current_chunk.x,
            end_z = drag.current_chunk.z,
            moved = drag.moved,
            "map_viewer right_selection_end"
        );
        match right_selection_release_action(drag.button, drag.intent, drag.moved) {
            RightSelectionReleaseAction::CancelSelection => {
                self.clear_professional_selection(cx);
                self.status = t!("MapViewer.msg.selection_cancelled");
                tracing::debug!(
                    target: "bmcbl::ui::window::map_viewer::view",
                    "map_viewer right_selection_cancelled"
                );
                cx.notify();
            }
            RightSelectionReleaseAction::OpenMenu => {
                self.open_context_menu(position, cx);
            }
            RightSelectionReleaseAction::ApplySelectionAndOpenMenu => {
                self.set_selection_from_drag(drag, cx);
                self.open_context_menu(position, cx);
            }
            RightSelectionReleaseAction::ApplySelection => {
                self.set_selection_from_drag(drag, cx);
                cx.notify();
            }
            RightSelectionReleaseAction::KeepSelection => {
                cx.notify();
            }
        }
    }

    pub(super) fn schedule_viewport_idle_refresh(&mut self, cx: &mut Context<Self>) {
        self.viewport_idle_generation = self.viewport_idle_generation.saturating_add(1);
        let generation = self.viewport_idle_generation;
        self.viewport_idle_task = Some(cx.spawn(async move |handle, cx| {
            Timer::after(VIEWPORT_INTERACTION_IDLE_DELAY).await;
            let Some(view) = handle.upgrade() else {
                return Ok(());
            };
            view.update(cx, move |this, cx| {
                if this.viewport_idle_generation != generation
                    || this.drag.is_some()
                    || this.right_selection_drag.is_some()
                    || this.ui_state.dock_drag.is_some()
                {
                    return;
                }
                this.last_viewport_interaction = None;
                if this.pending_viewport_refresh {
                    this.ensure_visible_tiles(cx);
                }
                this.refresh_professional_render_caches(cx);
                this.refresh_professional_overlays(cx);
                let colors = this.theme_colors(cx);
                this.sync_canvas_snapshot(colors, cx);
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        }));
    }

    pub(super) fn sync_input_values(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for field in [
            InputField::CenterX,
            InputField::CenterZ,
            InputField::ZoomPercent,
            InputField::DimensionId,
            InputField::SelectionMinY,
            InputField::SelectionMaxY,
            InputField::PasteOriginY,
        ] {
            let value = self.input_display_value(field);
            self.sync_input_value(field, value, window, cx);
        }
    }

    fn input_display_value(&self, field: InputField) -> String {
        let (center_x, center_z) = self.viewport.center_block(self.active_layout);
        match field {
            InputField::CenterX => center_x.to_string(),
            InputField::CenterZ => center_z.to_string(),
            InputField::ZoomPercent => format!("{:.0}", self.viewport.scale * 100.0),
            InputField::DimensionId => self.dimension.id().to_string(),
            InputField::SelectionMinY => self
                .professional
                .volume_selection
                .map_or(self.y_layer, |volume| volume.min[1])
                .to_string(),
            InputField::SelectionMaxY => self
                .professional
                .volume_selection
                .map_or(self.y_layer, |volume| volume.max[1])
                .to_string(),
            InputField::PasteOriginY if self.import_active() => self.import_height().to_string(),
            InputField::PasteOriginY => self
                .professional
                .imported_structure
                .as_ref()
                .map_or(self.y_layer, |import| import.origin_y)
                .to_string(),
        }
    }

    pub(super) fn sync_input_value(
        &mut self,
        field: InputField,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.input_fields.focused_field == Some(field)
            || self.input_fields.dirty_fields.contains(&field)
        {
            return;
        }
        let input = self.input_fields.entity(field).clone();
        if input.read(cx).value().as_ref() == value {
            return;
        }
        input.update(cx, |input, cx| {
            input.set_value(SharedString::from(value), window, cx);
        });
    }

    pub(super) fn handle_input_event(
        &mut self,
        field: InputField,
        input: Entity<InputState>,
        event: &InputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Focus => {
                self.input_fields.focused_field = Some(field);
                cx.notify();
            }
            InputEvent::Change => {
                if input.read(cx).value().as_ref() == self.input_display_value(field) {
                    self.input_fields.dirty_fields.remove(&field);
                    return;
                }
                self.input_fields.dirty_fields.insert(field);
                if self.input_fields.validation.invalid_field == Some(field) {
                    self.input_fields.validation = InputValidationState::default();
                    cx.notify();
                }
            }
            InputEvent::Blur => {
                let value = input.read(cx).value();
                self.apply_input_value(field, value, cx);
                if self.input_fields.focused_field == Some(field) {
                    self.input_fields.focused_field = None;
                }
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                let value = input.read(cx).value();
                self.apply_input_value(field, value, cx);
                cx.notify();
            }
        }
    }

    pub(super) fn apply_input_value(
        &mut self,
        field: InputField,
        value: SharedString,
        cx: &mut Context<Self>,
    ) {
        let trimmed = value.as_ref().trim();
        let result: Result<String, (InputField, SharedString)> = match field {
            InputField::CenterX | InputField::CenterZ => {
                self.apply_coordinate_inputs(field, trimmed, cx)
            }
            InputField::ZoomPercent => {
                let scale = if trimmed.is_empty() {
                    Ok(self.viewport.scale)
                } else {
                    zoom_scale(trimmed)
                };
                scale
                    .map(|scale| {
                        let factor = scale / self.viewport.scale.max(f32::EPSILON);
                        self.zoom_by_center(factor, cx);
                        t!(
                            "MapViewer.msg.zoom_set",
                            percent = format!("{:.0}", self.viewport.scale * 100.0)
                        )
                        .to_string()
                    })
                    .map_err(|message| (field, message))
            }
            InputField::DimensionId => integer(trimmed, t!("MapViewer.msg.field_dimension_id"))
                .map(|dimension_id| {
                    self.custom_dimension_id = dimension_id;
                    let dimension = Dimension::from_id(dimension_id);
                    if self.dimension != dimension {
                        self.set_dimension(dimension, cx);
                    }
                    t!(
                        "MapViewer.msg.dimension_set",
                        dimension = dimension_label(dimension)
                    )
                    .to_string()
                })
                .map_err(|message| (field, message)),
            InputField::SelectionMinY | InputField::SelectionMaxY => {
                integer(trimmed, t!("MapViewer.msg.field_selection_height"))
                    .map_err(|message| (field, message))
                    .and_then(|value| {
                        let Some(volume) = self.professional.volume_selection else {
                            return Err((field, t!("MapViewer.msg.selection_required")));
                        };
                        let (world_min, world_max) = ChunkPos {
                            x: 0,
                            z: 0,
                            dimension: volume.dimension,
                        }
                        .y_range(ChunkVersion::New);
                        let upper = field == InputField::SelectionMaxY;
                        let valid = (world_min..=world_max).contains(&value)
                            && if upper {
                                value >= volume.min[1]
                            } else {
                                value <= volume.max[1]
                            };
                        if !valid {
                            return Err((
                                field,
                                t!(
                                    "MapViewer.msg.height_range_invalid",
                                    min = world_min,
                                    max = world_max
                                ),
                            ));
                        }
                        self.set_selection_bound(
                            if upper {
                                SelectionBound::Upper
                            } else {
                                SelectionBound::Lower
                            },
                            value,
                            cx,
                        );
                        Ok(t!(
                            "MapViewer.msg.selection_height_set",
                            min = self
                                .professional
                                .volume_selection
                                .map_or(value, |volume| volume.min[1]),
                            max = self
                                .professional
                                .volume_selection
                                .map_or(value, |volume| volume.max[1])
                        )
                        .to_string())
                    })
            }
            InputField::PasteOriginY => integer(trimmed, t!("MapViewer.msg.field_paste_height"))
                .map_err(|message| (field, message))
                .and_then(|value| {
                    let result = if self.import_active() {
                        self.set_import_height(value, cx)
                    } else {
                        self.set_2d_paste_height(value, cx)
                    };
                    result.map_err(|message| (field, SharedString::from(message)))?;
                    Ok(t!("MapViewer.msg.paste_height_set", height = value).to_string())
                }),
        };

        match result {
            Ok(message) => {
                if matches!(field, InputField::CenterX | InputField::CenterZ) {
                    self.input_fields.dirty_fields.remove(&InputField::CenterX);
                    self.input_fields.dirty_fields.remove(&InputField::CenterZ);
                } else {
                    self.input_fields.dirty_fields.remove(&field);
                }
                self.input_fields.validation = InputValidationState::default();
                self.status = SharedString::from(message);
            }
            Err((invalid_field, message)) => {
                self.input_fields.validation.invalid_field = Some(invalid_field);
                self.input_fields.validation.message = Some(message.clone());
                self.input_fields.dirty_fields.insert(invalid_field);
                self.status = message;
            }
        }
    }

    fn apply_coordinate_inputs(
        &mut self,
        active_field: InputField,
        active_value: &str,
        cx: &mut Context<Self>,
    ) -> Result<String, (InputField, SharedString)> {
        let (current_x, current_z) = self.viewport.center_block(self.active_layout);
        let x_value = if active_field == InputField::CenterX {
            SharedString::from(active_value.to_string())
        } else {
            self.input_fields.center_x.read(cx).value()
        };
        let z_value = if active_field == InputField::CenterZ {
            SharedString::from(active_value.to_string())
        } else {
            self.input_fields.center_z.read(cx).value()
        };
        let block_x = optional_integer(x_value.as_ref().trim(), SharedString::from("X"), current_x)
            .map_err(|message| (InputField::CenterX, message))?;
        let block_z = optional_integer(z_value.as_ref().trim(), SharedString::from("Z"), current_z)
            .map_err(|message| (InputField::CenterZ, message))?;
        self.center_viewport_on_block(block_x, block_z, cx);
        Ok(t!("MapViewer.msg.jumped_to", x = block_x, z = block_z).to_string())
    }

    pub(super) fn center_viewport_on_block(
        &mut self,
        block_x: i32,
        block_z: i32,
        cx: &mut Context<Self>,
    ) {
        self.mark_viewport_interaction();
        self.viewport
            .center_on_block(block_x, block_z, self.active_layout);
        self.mark_viewport_render_dirty();
        self.invalidate_overlay_queries();
        self.context_menu = None;
        self.ensure_visible_tiles(cx);
        self.professional.pending_overlay_refresh = true;
        self.refresh_professional_render_caches(cx);
        self.schedule_viewport_idle_refresh(cx);
        let colors = self.theme_colors(cx);
        self.sync_canvas_snapshot(colors, cx);
    }

    pub(super) fn update_hover_block(&mut self, position: Point<Pixels>) -> bool {
        let (block_x, block_z) = self.viewport.screen_to_block(position, self.active_layout);
        let changed = self.hover_block_x != block_x || self.hover_block_z != block_z;
        if changed {
            self.hover_block_x = block_x;
            self.hover_block_z = block_z;
            self.hover_label = SharedString::from(coordinate_text(block_x, block_z));
        }
        changed
    }

    pub(super) fn hover_chunk_pos(&self) -> ChunkPos {
        chunk_from_block(self.hover_block_x, self.hover_block_z, self.dimension)
    }

    pub(super) fn active_target_chunk_pos(&self) -> ChunkPos {
        self.context_chunk_pos()
            .unwrap_or_else(|| self.hover_chunk_pos())
    }

    pub(super) fn viewport_center_chunk_pos(&self) -> ChunkPos {
        let (block_x, block_z) = self.viewport.center_block(self.active_layout);
        chunk_from_block(block_x, block_z, self.dimension)
    }

    pub(super) fn center_view_on_preview(&mut self, cx: &mut Context<Self>) {
        let Some((center_block_x, center_block_z)) = self.preview_center_block() else {
            return;
        };
        self.viewport
            .center_on_block(center_block_x, center_block_z, self.active_layout);
        self.ensure_visible_tiles(cx);
        self.professional.pending_overlay_refresh = true;
        let colors = self.theme_colors(cx);
        self.sync_canvas_snapshot(colors, cx);
    }

    fn preview_center_block(&self) -> Option<(i32, i32)> {
        let preview = self.professional.paste_preview.as_ref()?;
        let min_x = preview.targets.iter().map(|chunk| chunk.x).min()?;
        let max_x = preview.targets.iter().map(|chunk| chunk.x).max()?;
        let min_z = preview.targets.iter().map(|chunk| chunk.z).min()?;
        let max_z = preview.targets.iter().map(|chunk| chunk.z).max()?;
        let center_x = min_x
            .saturating_add(max_x)
            .saturating_add(1)
            .saturating_mul(8);
        let center_z = min_z
            .saturating_add(max_z)
            .saturating_add(1)
            .saturating_mul(8);
        Some((center_x, center_z))
    }

    pub(super) fn text_input_focused(&self, window: &Window, cx: &App) -> bool {
        let input_focused = [
            InputField::CenterX,
            InputField::CenterZ,
            InputField::ZoomPercent,
            InputField::DimensionId,
            InputField::PasteOriginY,
        ]
        .into_iter()
        .any(|field| {
            self.input_fields
                .entity(field)
                .focus_handle(cx)
                .is_focused(window)
        });

        let import_numeric_focused = [
            &self.num_map_columns.state,
            &self.num_map_rows.state,
            &self.num_image_width.state,
            &self.num_image_height.state,
            &self.num_obj_size.state,
        ]
        .into_iter()
        .any(|input| input.focus_handle(cx).is_focused(window));

        self.editor_state.focus_handle(cx).is_focused(window)
            || self
                .map_image
                .player_search
                .focus_handle(cx)
                .is_focused(window)
            || self
                .player_workspace
                .search
                .focus_handle(cx)
                .is_focused(window)
            || input_focused
            || import_numeric_focused
    }

    pub(super) fn rebuild_paste_preview_images(&mut self, cx: &mut Context<Self>) {
        self.replace_paste_preview_images(self.build_paste_preview_images(), cx);
    }

    pub(super) fn replace_paste_preview_images(
        &mut self,
        images: Vec<PastePreviewImage>,
        _cx: &mut Context<Self>,
    ) {
        replace_paste_preview_image_set(&mut self.paste_preview_images, images);
        self.paste_preview_images_generation =
            self.paste_preview_images_generation.saturating_add(1);
    }

    pub(super) fn clear_paste_preview_state(&mut self, cx: &mut Context<Self>) {
        self.professional.paste_preview = None;
        self.replace_paste_preview_images(Vec::new(), cx);
        self.sync_world3d_import_preview(cx);
        self.sync_world3d_chunk_clipboard(cx);
    }

    fn build_paste_preview_images(&self) -> Vec<PastePreviewImage> {
        let Some(preview) = self.professional.paste_preview.as_ref() else {
            return Vec::new();
        };
        let Some(copied_chunk) = self.professional.copied_chunk.as_ref() else {
            return Vec::new();
        };
        let source_bounds = copied_chunk_bounds(copied_chunk);
        copied_chunk
            .chunks
            .iter()
            .filter_map(|chunk| {
                let source_image = self
                    .professional
                    .copied_chunk_preview_images
                    .get(&chunk.chunk)
                    .cloned()
                    .or_else(|| {
                        source_bounds.and_then(|bounds| {
                            fallback_copied_chunk_preview_image(
                                chunk.chunk,
                                preview.source_anchor,
                                bounds,
                            )
                        })
                    })?;
                let delta_x = chunk.chunk.x.saturating_sub(preview.source_anchor.x);
                let delta_z = chunk.chunk.z.saturating_sub(preview.source_anchor.z);
                let (target_delta_x, target_delta_z) =
                    preview.transform.transform_chunk_delta(delta_x, delta_z);
                let target = ChunkPos {
                    x: preview.target_anchor.x.saturating_add(target_delta_x),
                    z: preview.target_anchor.z.saturating_add(target_delta_z),
                    dimension: preview.target_anchor.dimension,
                };
                paste_preview_image_for_chunk(&source_image, target, preview.transform)
            })
            .collect()
    }

    fn preview_images_for_chunks(
        &self,
        chunks: &[ChunkPos],
    ) -> BTreeMap<ChunkPos, CopiedChunkPreviewImage> {
        chunks
            .iter()
            .filter_map(|chunk| self.preview_image_for_chunk(*chunk))
            .map(|image| (image.chunk, image))
            .collect()
    }

    fn preview_image_for_chunk(&self, source: ChunkPos) -> Option<CopiedChunkPreviewImage> {
        let chunks_per_tile = i32::try_from(self.active_layout.chunks_per_tile)
            .ok()?
            .max(1);
        let tile_coord = (
            source.x.div_euclid(chunks_per_tile),
            source.z.div_euclid(chunks_per_tile),
        );
        let tile = self
            .canvas_tile_snapshot
            .tiles
            .iter()
            .find(|tile| tile.coord == tile_coord)?;
        let (pixels, pixel_format) = render_image_pixels(
            tile.image.as_ref(),
            tile.pixel_format,
            tile.width,
            tile.height,
        )
        .ok()?;
        copy_chunk_preview_image_from_tile(
            source,
            tile.coord,
            chunks_per_tile,
            pixels,
            pixel_format,
            tile.width,
            tile.height,
        )
    }

    pub(super) fn set_paste_preview(
        &mut self,
        target_anchor: ChunkPos,
        transform: PasteTransform,
        display_degrees: f32,
        drag: Option<PastePreviewDrag>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.map_write_busy()
            || self
                .professional
                .paste_preview
                .as_ref()
                .is_some_and(|preview| preview.is_writing())
        {
            self.status = t!("MapViewer.msg.paste_locked_writing");
            cx.notify();
            return false;
        }
        let Some(copied_chunk) = self.professional.copied_chunk.as_ref() else {
            self.status = t!("MapViewer.msg.no_copied_chunk");
            toast::error(cx, self.status.clone());
            cx.notify();
            return false;
        };
        let source_anchor = copied_chunk.anchor_chunk();
        let tools_expanded = self
            .professional
            .paste_preview
            .as_ref()
            .is_some_and(|preview| preview.tools_expanded);
        let auto_pan = self
            .professional
            .paste_preview
            .as_ref()
            .and_then(|preview| preview.auto_pan);
        let write_progress = self
            .professional
            .paste_preview
            .as_ref()
            .and_then(|preview| preview.write_progress);
        let targets = self
            .professional
            .imported_structure
            .as_ref()
            .map(|import| {
                mcstructure::imported_structure_targets(import, target_anchor, transform)
                    .into_iter()
                    .collect::<Vec<_>>()
            })
            .filter(|targets| !targets.is_empty())
            .unwrap_or_else(|| {
                pasted_chunk_targets(copied_chunk, source_anchor, target_anchor, transform)
            });
        self.professional.paste_preview = Some(PastePreview {
            source_anchor,
            target_anchor,
            rotation: transform.rotation,
            transform,
            display_degrees,
            drag,
            targets,
            tools_expanded,
            auto_pan,
            write_progress,
        });
        self.context_menu = None;
        self.ui_state.context_paste_open = false;
        self.rebuild_paste_preview_images(cx);
        self.sync_import_preview_3d_transform(transform);
        self.sync_world3d_import_preview(cx);
        self.sync_world3d_chunk_clipboard(cx);
        self.ensure_world3d_import_preview(cx);
        let colors = self.theme_colors(cx);
        self.sync_canvas_snapshot(colors, cx);
        true
    }

    pub(super) fn start_paste_preview(&mut self, cx: &mut Context<Self>) {
        let target = self.viewport_center_chunk_pos();
        if !self.set_paste_preview(
            target,
            PasteTransform::default(),
            paste_rotation_degrees(PasteRotation::NoRotation),
            None,
            cx,
        ) {
            toast::error(cx, t!("MapViewer.msg.no_paste_source"));
            return;
        }
        self.status = t!("MapViewer.msg.paste_hint");
        cx.notify();
    }

    pub(super) fn rotate_paste_preview(&mut self, clockwise: bool, cx: &mut Context<Self>) {
        let Some(preview) = self.professional.paste_preview.as_ref() else {
            self.start_paste_preview(cx);
            return;
        };
        let transform = if clockwise {
            preview.transform.rotate_clockwise()
        } else {
            preview.transform.rotate_counter_clockwise()
        };
        let target = preview.target_anchor;
        if !self.set_paste_preview(
            target,
            transform,
            paste_rotation_degrees(transform.rotation),
            None,
            cx,
        ) {
            return;
        }
        self.status = t!(
            "MapViewer.msg.paste_hint_with_transform",
            transform = transform.label()
        );
        cx.notify();
    }

    pub(super) fn toggle_paste_preview_mirror_x(&mut self, cx: &mut Context<Self>) {
        self.transform_paste_preview(|transform| transform.toggle_mirror_x(), cx);
    }

    pub(super) fn toggle_paste_preview_mirror_z(&mut self, cx: &mut Context<Self>) {
        self.transform_paste_preview(|transform| transform.toggle_mirror_z(), cx);
    }

    pub(super) fn toggle_paste_preview_tools(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = self.professional.paste_preview.as_mut() else {
            return;
        };
        preview.tools_expanded = !preview.tools_expanded;
        let colors = self.theme_colors(cx);
        self.sync_canvas_snapshot(colors, cx);
        cx.notify();
    }

    fn transform_paste_preview(
        &mut self,
        update: impl FnOnce(PasteTransform) -> PasteTransform,
        cx: &mut Context<Self>,
    ) {
        let Some(preview) = self.professional.paste_preview.clone() else {
            self.start_paste_preview(cx);
            return;
        };
        let transform = update(preview.transform);
        if !self.set_paste_preview(
            preview.target_anchor,
            transform,
            paste_rotation_degrees(transform.rotation),
            preview.drag,
            cx,
        ) {
            return;
        }
        self.status = t!(
            "MapViewer.msg.paste_hint_with_transform",
            transform = transform.label()
        );
        cx.notify();
    }

    pub(super) fn confirm_paste_preview(&mut self, cx: &mut Context<Self>) {
        // Automatically suggested targets remain read-only until the user explicitly
        // picks a position. This guard also protects keyboard/overlay confirmation.
        if self.converter_target_selected() == Some(false) {
            self.status = t!("MapViewer.msg.paste_choose_position");
            toast::error(cx, self.status.clone());
            cx.notify();
            return;
        }
        if self.map_write_busy()
            || self
                .professional
                .paste_preview
                .as_ref()
                .is_some_and(|preview| preview.is_writing())
        {
            return;
        }
        self.snap_paste_preview_rotation(cx);
        let Some(preview) = self.professional.paste_preview.clone() else {
            return;
        };
        let Some(copied_chunk) = self.professional.copied_chunk.as_ref() else {
            self.status = t!("MapViewer.msg.no_copied_chunk");
            toast::error(cx, self.status.clone());
            cx.notify();
            return;
        };
        let action = if self.professional.imported_structure.is_some() {
            QuickWriteAction::PasteImportedStructure {
                source_anchor: preview.source_anchor,
                target_anchor: preview.target_anchor,
                chunk_count: copied_chunk.chunk_count(),
                transform: preview.transform,
            }
        } else {
            QuickWriteAction::PasteCopiedChunks {
                source_anchor: preview.source_anchor,
                target_anchor: preview.target_anchor,
                chunk_count: copied_chunk.chunk_count(),
                transform: preview.transform,
            }
        };
        self.run_quick_write_action(action, cx);
    }

    pub(super) fn cancel_paste_preview(&mut self, cx: &mut Context<Self>) -> bool {
        if self
            .professional
            .paste_preview
            .as_ref()
            .is_some_and(|preview| preview.is_writing())
        {
            self.status = t!("MapViewer.msg.paste_started");
            cx.notify();
            return false;
        }
        let changed =
            self.professional.paste_preview.is_some() || !self.paste_preview_images.is_empty();
        self.clear_paste_preview_state(cx);
        if changed {
            if self.import_active() {
                self.ui_state.import_workspace_mode = super::state::ImportWorkspaceMode::Preview;
            }
            self.status = t!("MapViewer.msg.paste_preview_cancelled");
            let colors = self.theme_colors(cx);
            self.sync_canvas_snapshot(colors, cx);
            cx.notify();
        }
        changed
    }

    fn update_paste_preview_target(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(preview) = self.professional.paste_preview.as_ref() else {
            return false;
        };
        let target = self.hover_chunk_pos();
        if target == preview.target_anchor {
            return false;
        }
        let transform = preview.transform;
        let display_degrees = preview.display_degrees;
        let drag = preview.drag;
        let moved = self.set_paste_preview(target, transform, display_degrees, drag, cx);
        if moved {
            self.mark_converter_target_selected();
        }
        moved
    }

    fn move_paste_preview(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        if self.professional.paste_preview.is_none() {
            return false;
        }
        let auto_pan = self.paste_preview_auto_pan(position);
        if let Some(preview) = self.professional.paste_preview.as_mut() {
            preview.auto_pan = auto_pan;
        }
        let changed_hover = self.update_hover_block(position);
        if changed_hover {
            return self.update_paste_preview_target(cx);
        }
        false
    }

    pub(super) fn paste_preview_auto_pan(
        &self,
        position: Point<Pixels>,
    ) -> Option<PastePreviewAutoPan> {
        const EDGE_PX: f32 = 44.0;
        const MAX_SPEED_PX: f32 = 34.0;
        let x = position.x / px(1.0);
        let y = position.y / px(1.0);
        let edge_speed = |value: f32, max: f32| -> f32 {
            if value < EDGE_PX {
                ((EDGE_PX - value) / EDGE_PX).clamp(0.0, 1.0) * MAX_SPEED_PX
            } else if value > max - EDGE_PX {
                -((value - (max - EDGE_PX)) / EDGE_PX).clamp(0.0, 1.0) * MAX_SPEED_PX
            } else {
                0.0
            }
        };
        let velocity_x = edge_speed(x, self.viewport.width);
        let velocity_y = edge_speed(y, self.viewport.height);
        if velocity_x.abs() < 0.1 && velocity_y.abs() < 0.1 {
            return None;
        }
        Some(PastePreviewAutoPan {
            velocity_x,
            velocity_y,
            local_position: position,
        })
    }

    pub(super) fn tick_paste_preview_auto_pan(&mut self, cx: &mut Context<Self>) -> bool {
        let frame_position = self.map_image.frame_drag_position;
        let auto_pan = if frame_position.is_some() {
            self.map_image.frame_auto_pan
        } else {
            self.professional
                .paste_preview
                .as_ref()
                .and_then(|preview| preview.auto_pan)
        };
        let Some(auto_pan) = auto_pan else {
            return false;
        };
        self.viewport.offset_x += auto_pan.velocity_x;
        self.viewport.offset_y += auto_pan.velocity_y;
        self.pending_viewport_refresh = true;
        self.professional.pending_overlay_refresh = true;
        if let Some(position) = frame_position {
            self.move_map_frame_drag(position, cx);
        } else {
            self.move_paste_preview(auto_pan.local_position, cx);
        }
        let colors = self.theme_colors(cx);
        self.sync_canvas_snapshot(colors, cx);
        true
    }

    fn begin_paste_preview_move_at(
        &mut self,
        window_position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(preview) = self.professional.paste_preview.as_ref() else {
            return false;
        };
        if preview.is_writing() {
            return false;
        }
        let local_position = self.stage_local_position(window_position);
        let chunk = self.chunk_at_stage_position(local_position);
        if !preview.targets.contains(&chunk) {
            return false;
        }
        self.begin_exclusive_pointer_interaction();
        self.set_paste_preview_drag(Some(PastePreviewDrag::Move), cx);
        self.move_paste_preview(local_position, cx);
        self.status = t!("MapViewer.msg.paste_moving");
        cx.notify();
        true
    }

    fn begin_paste_preview_move(&mut self, cx: &mut Context<Self>) -> bool {
        if self
            .professional
            .paste_preview
            .as_ref()
            .is_none_or(PastePreview::is_writing)
        {
            return false;
        }
        self.begin_exclusive_pointer_interaction();
        self.set_paste_preview_drag(Some(PastePreviewDrag::Move), cx);
        self.status = t!("MapViewer.msg.paste_moving");
        cx.notify();
        true
    }

    fn set_paste_preview_drag(&mut self, drag: Option<PastePreviewDrag>, cx: &mut Context<Self>) {
        let Some(preview) = self.professional.paste_preview.as_mut() else {
            return;
        };
        preview.drag = drag;
        if drag.is_none() {
            preview.auto_pan = None;
        }
        let colors = self.theme_colors(cx);
        self.sync_canvas_snapshot(colors, cx);
        cx.notify();
    }

    fn snap_paste_preview_rotation(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(preview) = self.professional.paste_preview.as_mut() else {
            return false;
        };
        let rotation = snapped_paste_rotation(preview.display_degrees);
        preview.rotation = rotation;
        preview.transform.rotation = rotation;
        preview.display_degrees = paste_rotation_degrees(rotation);
        preview.drag = None;
        let source_anchor = preview.source_anchor;
        let target_anchor = preview.target_anchor;
        let copied_chunk = self.professional.copied_chunk.as_ref();
        preview.targets = copied_chunk
            .map(|copied_chunk| {
                pasted_chunk_targets(
                    copied_chunk,
                    source_anchor,
                    target_anchor,
                    preview.transform,
                )
            })
            .unwrap_or_default();
        let transform = preview.transform;
        self.rebuild_paste_preview_images(cx);
        self.sync_import_preview_3d_transform(transform);
        let colors = self.theme_colors(cx);
        self.sync_canvas_snapshot(colors, cx);
        cx.notify();
        true
    }

    pub(super) fn sync_import_preview_3d_transform(&mut self, transform: PasteTransform) {
        if self.professional.imported_structure.is_none()
            && !self.professional.imported_region_package
        {
            return;
        }
        self.preview_3d.model_rotation.yaw = paste_rotation_radians(transform.rotation);
        self.preview_3d.model_rotation.mirror_x = transform.mirror_x;
        self.preview_3d.model_rotation.mirror_z = transform.mirror_z;
        #[cfg(target_os = "windows")]
        self.preview_3d.clear_surface();
    }

    fn entity_context_target_at(&self, position: Point<Pixels>) -> Option<EntityContextTarget> {
        if !self.overlay_options.entities {
            return None;
        }
        let paint = self.professional.overlay_paint.as_ref()?;
        let local = self.stage_local_position(position);
        let pointer_x = local.x / px(1.0);
        let pointer_y = local.y / px(1.0);
        let hit_radius = 18.0_f32;
        let hit_radius_sq = hit_radius * hit_radius;
        paint
            .entity_points
            .iter()
            .filter_map(|entity| {
                let (screen_x, screen_y) = screen_position(
                    self.viewport,
                    self.active_layout,
                    entity.block_x.floor() as i32,
                    entity.block_z.floor() as i32,
                )?;
                let dx = screen_x - pointer_x;
                let dy = screen_y - pointer_y;
                let distance_sq = dx * dx + dy * dy;
                (distance_sq <= hit_radius_sq).then_some((distance_sq, entity))
            })
            .min_by(|left, right| left.0.total_cmp(&right.0))
            .map(|(_, entity)| EntityContextTarget {
                source_chunk: entity.source_chunk,
                unique_id: entity.unique_id,
                identifier: entity.identifier.clone(),
                position: [entity.block_x, entity.block_y, entity.block_z],
                cache_status: entity.cache_status,
                cache_summary: paint.entity_cache_summary,
            })
    }

    pub(super) fn open_context_menu(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let local_position = self.stage_local_position(position);
        let (block_x, block_z) = self
            .viewport
            .screen_to_block(local_position, self.active_layout);
        self.ui_state.top_more_open = false;
        self.players.context_target = None;
        self.professional.entity_context_target = self.entity_context_target_at(position);
        self.ui_state.context_more_open = false;
        self.ui_state.context_paste_open = false;
        self.context_menu = Some(ContextMenuState {
            position,
            block_x,
            block_z,
        });
        self.hover_block_x = block_x;
        self.hover_block_z = block_z;
        if self.professional.selection.is_none() {
            let chunk = chunk_from_block(block_x, block_z, self.dimension);
            self.professional.selection = Some(ChunkSelection {
                start: chunk,
                end: chunk,
            });
            self.sync_2d_volume_selection(cx);
            self.professional.selection_stats = None;
        }
        cx.notify();
    }

    pub(super) fn close_context_menu(&mut self, cx: &mut Context<Self>) {
        let changed = self.context_menu.take().is_some()
            || self.professional.entity_context_target.take().is_some()
            || self.ui_state.context_more_open
            || self.ui_state.context_paste_open;
        self.ui_state.context_more_open = false;
        self.ui_state.context_paste_open = false;
        if changed {
            cx.notify();
        }
    }

    pub(super) fn handle_canvas_action(&mut self, action: MapCanvasAction, cx: &mut Context<Self>) {
        if self.handle_map_frame_action(&action, cx) {
            return;
        }
        match action {
            MapCanvasAction::BeginDrag(position) => {
                if !self.begin_map_frame_drag(position, cx)
                    && !self.begin_paste_preview_move_at(position, cx)
                {
                    self.begin_drag(self.stage_local_position(position), cx);
                }
            }
            MapCanvasAction::EndDrag(position) => {
                if self.map_image.frame_drag_position.is_some() {
                    if self.map_image.frame_drag_position != Some(position) {
                        self.move_map_frame_drag(position, cx);
                    }
                    self.release_pointer_captures("map frame mouse up", cx);
                    return;
                }
                let paste_drag = self
                    .professional
                    .paste_preview
                    .as_ref()
                    .and_then(|preview| preview.drag);
                if matches!(paste_drag, Some(PastePreviewDrag::Move)) {
                    self.set_paste_preview_drag(None, cx);
                } else if self.right_selection_drag.is_some() {
                    self.end_right_selection(position, cx);
                } else if self.drag.is_some() || self.ui_state.dock_drag.is_some() {
                    self.end_drag(self.stage_local_position(position), cx);
                } else {
                    self.release_pointer_captures("map canvas left mouse up", cx);
                }
            }
            MapCanvasAction::ZoomAt(position, factor) => {
                self.zoom_at(self.stage_local_position(position), factor, cx);
            }
            MapCanvasAction::BeginRightSelection(position) => {
                if self.professional.paste_preview.is_some() {
                    self.close_context_menu(cx);
                } else {
                    self.begin_right_selection(position, cx)
                }
            }
            MapCanvasAction::EndRightSelection(position) => {
                if self.right_selection_drag.is_some() {
                    self.end_right_selection(position, cx);
                } else {
                    self.release_pointer_captures("map canvas right mouse up", cx);
                }
            }
            MapCanvasAction::OpenPlayerMarkerContext {
                marker_index,
                position,
            } => self.open_player_marker_context(marker_index, position, cx),
            MapCanvasAction::PointerMoved {
                position,
                pressed_button,
            } => self.handle_canvas_pointer_moved(position, pressed_button, cx),
            MapCanvasAction::BeginPastePreviewMove(_) => {
                self.begin_paste_preview_move(cx);
            }
            MapCanvasAction::ConfirmPastePreview => self.confirm_paste_preview(cx),
            MapCanvasAction::CancelPastePreview => {
                self.cancel_paste_preview(cx);
            }
            MapCanvasAction::RotatePastePreviewClockwise => self.rotate_paste_preview(true, cx),
            MapCanvasAction::RotatePastePreviewCounterClockwise => {
                self.rotate_paste_preview(false, cx)
            }
            MapCanvasAction::MirrorPastePreviewX => self.toggle_paste_preview_mirror_x(cx),
            MapCanvasAction::MirrorPastePreviewZ => self.toggle_paste_preview_mirror_z(cx),
            MapCanvasAction::TogglePastePreviewTools => self.toggle_paste_preview_tools(cx),
            MapCanvasAction::ExportPastePreviewImage => self.export_chunks_image(cx),
            MapCanvasAction::OpenPastePreview3d => {
                self.show_right_preview_3d_panel(cx);
                self.refresh_import_preview_3d(cx);
            }
        }
    }

    pub(super) fn handle_canvas_pointer_moved(
        &mut self,
        position: Point<Pixels>,
        pressed_button: Option<MouseButton>,
        cx: &mut Context<Self>,
    ) {
        if self.map_image.frame_drag_position.is_some() {
            if pressed_button == Some(MouseButton::Left) && self.map_image_positioning_frames() {
                self.move_map_frame_drag(position, cx);
            } else {
                self.release_pointer_captures("map frame drag ended", cx);
            }
            return;
        }
        if let Some(drag) = self
            .professional
            .paste_preview
            .as_ref()
            .and_then(|preview| preview.drag)
        {
            match (drag, pressed_button) {
                (PastePreviewDrag::Move, Some(MouseButton::Left)) => {
                    let local_position = self.stage_local_position(position);
                    if self.move_paste_preview(local_position, cx) {
                        return;
                    }
                }
                (_, None) => {
                    self.set_paste_preview_drag(None, cx);
                    return;
                }
                _ => {}
            }
        }
        match canvas_pointer_move_action(
            pressed_button,
            self.drag.is_some(),
            self.right_selection_drag.is_some(),
            self.preview_3d.drag.is_some(),
            self.ui_state.dock_drag.is_some(),
        ) {
            CanvasPointerMoveAction::UpdateMapPointer => {
                let position = if self.ui_state.dock_drag.is_some() {
                    position
                } else {
                    self.stage_local_position(position)
                };
                self.update_drag(position, cx);
            }
            CanvasPointerMoveAction::UpdateRightSelection => {
                self.update_right_selection(position, cx);
            }
            CanvasPointerMoveAction::Ignore => {}
            CanvasPointerMoveAction::ReleaseStaleCaptures => {
                let hover_changed = self.update_hover_block(self.stage_local_position(position));
                let released = self
                    .release_pointer_captures("map canvas mouse move without pressed button", cx);
                if hover_changed && !released {
                    self.sync_canvas_hover_label(cx);
                }
            }
        }
    }

    pub(super) fn copy_context_tp(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = self.context_menu {
            cx.write_to_clipboard(ClipboardItem::new_string(format!(
                "/tp {} ~ {}",
                menu.block_x, menu.block_z
            )));
            self.status = t!("MapViewer.msg.tp_copied");
        }
        self.context_menu = None;
        cx.notify();
    }

    pub(super) fn export_selection_as_obj(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.professional.selection else {
            self.status = t!("MapViewer.msg.no_export_selection");
            cx.notify();
            return;
        };
        let Ok(exact_selection) = ::bedrock_world::ExactChunkSelection::new(selection.chunks())
        else {
            self.status = t!("MapViewer.msg.no_export_chunks_in_selection");
            cx.notify();
            return;
        };
        let default_file_name = format!(
            "chunk-selection-{}-{}-{}-{}.obj",
            selection.bounds().min_chunk_x,
            selection.bounds().min_chunk_z,
            selection.bounds().max_chunk_x,
            selection.bounds().max_chunk_z
        );
        let Some(path) = pick_save_path("Wavefront OBJ", &["obj"], &default_file_name, cx) else {
            self.status = t!("MapViewer.msg.obj_cancel");
            cx.notify();
            return;
        };
        let path = PathBuf::from(path);
        let chunk_count = exact_selection.len();
        let task_total = task_progress_units(chunk_count.saturating_add(2));
        let task_id = task_manager::create_task(
            task_manager::TaskOptions::new(t!("MapViewer.task.export_obj"), TaskStage::MAP_EXPORT)
                .detail(
                    t!(
                        "MapViewer.msg.task_detail_chunks_file",
                        count = chunk_count,
                        file = path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("selection.obj")
                    )
                    .to_string(),
                )
                .total(task_total),
        )
        .expect("task id must be unique");
        let cancel = CancelFlag::new();
        task_manager::register_cooperative_cancel(task_id.clone());
        task_manager::register_cancel_hook(task_id.clone(), {
            let cancel = cancel.clone();
            move || cancel.cancel()
        });
        self.context_menu = None;
        self.set_chunk_transfer_progress(ChunkTransferProgress {
            phase: TransferPhase::EXPORT_OBJ,
            completed: 0,
            total: chunk_count.saturating_add(2),
        });
        self.begin_task_toast(
            &task_id,
            t!("MapViewer.msg.exporting_obj_chunks", count = chunk_count),
            cx,
        );
        self.status = t!("MapViewer.msg.exporting_obj");
        let generation = self.metadata_generation;
        let world_path = self.world_path.clone();
        let package_paths = preview_3d_resource_package_paths(&world_path, cx);
        cx.notify();

        cx.spawn(async move |handle, cx| {
            enum ObjExportEvent {
                Progress(ChunkTransferProgress),
                Complete(Result<ObjExportComplete, String>),
            }

            struct ObjExportComplete {
                export_dir: PathBuf,
                material_count: usize,
                textured_material_count: usize,
            }

            let (event_sender, mut event_receiver) = unbounded::<ObjExportEvent>();
            let progress_sender = event_sender.clone();
            let completion_sender = event_sender.clone();
            let task_id_for_background = task_id.clone();
            let cancel_for_background = cancel.clone();
            let task = cx.background_spawn(async move {
                let task_id_for_task = task_id_for_background;
                let cancel_for_task = cancel_for_background;
                let result = (|| {
                    check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                    // Use the same selected game version as World3d.
                    let capture_package_paths = package_paths;
                    let resolver = bedrock_block_model::ObjTextureResolver::try_with_package_roots(
                        &capture_package_paths,
                        "textures",
                    )
                    .map_err(|error| {
                        t!(
                            "MapViewer.msg.resource_load_failed",
                            error = error.to_string()
                        )
                        .to_string()
                    })?;
                    let mut block_models = resolver.models().clone();
                    super::world3d::attach_capture_catalog(
                        &mut block_models,
                        &capture_package_paths,
                    );
                    let block_models = Arc::new(block_models);

                    let completed_chunks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                    let mesh = super::exact_selection_ops::load_preview_3d_mesh_exact(
                        super::exact_selection_ops::ExactPreview3dLoadOptions {
                            world_path: &world_path,
                            selection: exact_selection,
                            block_models: Some(block_models),
                            cancel: Some(cancel_for_task.clone()),
                            for_export: true,
                        },
                        {
                            let progress_sender = progress_sender.clone();
                            let completed_chunks = completed_chunks.clone();
                            let task_id_for_progress = task_id_for_task.clone();
                            move |mesh, _status| {
                                let completed = mesh.processed_chunk_count.min(chunk_count);
                                let previous = completed_chunks
                                    .swap(completed, std::sync::atomic::Ordering::Relaxed);
                                task_manager::update_progress(
                                    &task_id_for_progress,
                                    ProgressUpdate::advance(task_progress_units(
                                        completed.saturating_sub(previous),
                                    ))
                                    .total(task_total)
                                    .stage(TaskStage::MAP_EXPORT),
                                );
                                if progress_sender
                                    .unbounded_send(ObjExportEvent::Progress(
                                        ChunkTransferProgress {
                                            phase: TransferPhase::BUILD_OBJ_MODEL,
                                            completed,
                                            total: chunk_count.saturating_add(2),
                                        },
                                    ))
                                    .is_err()
                                {
                                    tracing::debug!("obj export mesh progress receiver dropped");
                                }
                            }
                        },
                    )
                    .map_err(|error| error.to_string())?;
                    check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                    if mesh.omitted_face_count != 0 || mesh.truncated_chunk_count != 0 {
                        return Err(t!(
                            "MapViewer.msg.mesh_incomplete",
                            faces = mesh.omitted_face_count,
                            chunks = mesh.truncated_chunk_count
                        )
                        .to_string());
                    }
                    let previous =
                        completed_chunks.swap(chunk_count, std::sync::atomic::Ordering::Relaxed);
                    task_manager::update_progress(
                        &task_id_for_task,
                        ProgressUpdate::advance(task_progress_units(
                            chunk_count.saturating_sub(previous),
                        ))
                        .total(task_total)
                        .stage(TaskStage::MAP_EXPORT),
                    );
                    if progress_sender
                        .unbounded_send(ObjExportEvent::Progress(ChunkTransferProgress {
                            phase: TransferPhase::GENERATE_OBJ_TEXT,
                            completed: chunk_count,
                            total: chunk_count.saturating_add(2),
                        }))
                        .is_err()
                    {
                        tracing::debug!("obj export text progress receiver dropped");
                    }
                    let export_target = bedrock_block_model::ObjExportTarget::from_path(&path)
                        .map_err(|error| error.to_string())?;
                    check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                    let texture_directory_name = "textures";
                    let export = export_preview_3d_obj(
                        Preview3dObjOptions {
                            mesh: &mesh,
                            material_library_name: &export_target.material_library_name,
                            texture_directory_name,
                            game_package_paths: &capture_package_paths,
                        },
                        |completed, total| {
                            let scaled = usize::from(total == 0 || completed >= total);
                            if progress_sender
                                .unbounded_send(ObjExportEvent::Progress(ChunkTransferProgress {
                                    phase: TransferPhase::GENERATE_OBJ_TEXT,
                                    completed: chunk_count.saturating_add(scaled.min(1)),
                                    total: chunk_count.saturating_add(2),
                                }))
                                .is_err()
                            {
                                tracing::debug!("obj export text progress receiver dropped");
                            }
                        },
                    )?;
                    task_manager::update_progress(
                        &task_id_for_task,
                        ProgressUpdate::advance(1)
                            .total(task_total)
                            .stage(TaskStage::MAP_EXPORT),
                    );
                    check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                    if progress_sender
                        .unbounded_send(ObjExportEvent::Progress(ChunkTransferProgress {
                            phase: TransferPhase::WRITE_OBJ_FILE,
                            completed: chunk_count.saturating_add(1),
                            total: chunk_count.saturating_add(2),
                        }))
                        .is_err()
                    {
                        tracing::debug!("obj export write progress receiver dropped");
                    }
                    bedrock_block_model::obj::write_export_files(
                        &export,
                        &export_target.obj_path,
                        &export_target.material_library_path,
                        &export_target.export_root,
                    )
                    .map_err(|error| error.to_string())?;
                    task_manager::update_progress(
                        &task_id_for_task,
                        ProgressUpdate::advance(1)
                            .total(task_total)
                            .stage(TaskStage::MAP_EXPORT),
                    );
                    Ok::<_, String>(ObjExportComplete {
                        export_dir: export_target.export_root,
                        material_count: export.material_count,
                        textured_material_count: export.textured_material_count,
                    })
                })();
                let status =
                    map_operation_status_for_result(&result, &cancel_for_task, &task_id_for_task);
                let message = match (&result, status) {
                    (Ok(complete), TaskFinishStatus::Completed) => Some(
                        t!(
                            "MapViewer.msg.obj_done_path",
                            path = complete.export_dir.display().to_string()
                        )
                        .to_string(),
                    ),
                    (Err(error), TaskFinishStatus::Cancelled) => Some(error.clone()),
                    (Err(error), _) => Some(error.clone()),
                    _ => None,
                };
                task_manager::finish_task(&task_id_for_task, status, message);
                if completion_sender
                    .unbounded_send(ObjExportEvent::Complete(result))
                    .is_err()
                {
                    tracing::debug!("obj export completion receiver dropped");
                }
            });
            task.detach();
            let Some(view) = handle.upgrade() else {
                return Ok(());
            };
            while let Some(event) = event_receiver.next().await {
                let is_complete = matches!(&event, ObjExportEvent::Complete(_));
                let task_id_for_ui = task_id.clone();
                view.update(cx, move |this, cx| {
                    if this.metadata_generation != generation {
                        return;
                    }
                    match event {
                        ObjExportEvent::Progress(progress) => {
                            this.set_chunk_transfer_progress(progress);
                        }
                        ObjExportEvent::Complete(result) => match result {
                            Ok(complete) => {
                                this.complete_chunk_transfer_progress();
                                let message = if complete.material_count > 0
                                    && complete.textured_material_count == 0
                                {
                                    t!(
                                        "MapViewer.msg.obj_done_no_materials",
                                        path = complete.export_dir.display().to_string()
                                    )
                                } else {
                                    t!(
                                        "MapViewer.msg.obj_done_materials",
                                        path = complete.export_dir.display().to_string(),
                                        found = complete.textured_material_count,
                                        total = complete.material_count
                                    )
                                };
                                this.status = message.clone();
                                this.resolve_task_toast(
                                    &task_id_for_ui,
                                    toast::ToastKind::Success,
                                    message,
                                    cx,
                                );
                            }
                            Err(error) => {
                                this.finish_chunk_transfer_progress();
                                if is_map_operation_cancelled_error(&error) {
                                    let message = t!("MapViewer.msg.obj_cancelled");
                                    this.status = message.clone();
                                    this.resolve_task_toast(
                                        &task_id_for_ui,
                                        toast::ToastKind::Info,
                                        message,
                                        cx,
                                    );
                                } else {
                                    this.status = SharedString::from(error.clone());
                                    this.resolve_task_toast(
                                        &task_id_for_ui,
                                        toast::ToastKind::Error,
                                        SharedString::from(error),
                                        cx,
                                    );
                                }
                            }
                        },
                    }
                    cx.notify();
                })?;
                if is_complete {
                    break;
                }
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn export_selection_region_package(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.professional.selection else {
            self.status = t!("MapViewer.msg.no_export_selection");
            cx.notify();
            return;
        };
        let chunks = selection.chunks();
        if chunks.is_empty() {
            self.status = t!("MapViewer.msg.no_export_chunks");
            cx.notify();
            return;
        }
        let default_file_name = region_package::default_file_name(selection);
        let Some(path) = pick_save_path(
            "BMCBL Region",
            &[region_package::REGION_PACKAGE_EXTENSION, "bmcbl-region"],
            &default_file_name,
            cx,
        ) else {
            self.status = t!("MapViewer.msg.region_cancel");
            cx.notify();
            return;
        };
        let path = PathBuf::from(path);
        let source_anchor = chunks[0];
        let chunk_count = chunks.len();
        let task_id = task_manager::create_task(
            task_manager::TaskOptions::new(
                t!("MapViewer.task.export_region"),
                TaskStage::MAP_EXPORT,
            )
            .detail(
                t!(
                    "MapViewer.msg.task_detail_chunks_file",
                    count = chunk_count,
                    file = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("selection.bmcblregion")
                )
                .to_string(),
            )
            .total(task_progress_units(chunk_count.max(1))),
        )
        .expect("task id must be unique");
        let cancel = CancelFlag::new();
        task_manager::register_cooperative_cancel(task_id.clone());
        task_manager::register_cancel_hook(task_id.clone(), {
            let cancel = cancel.clone();
            move || cancel.cancel()
        });
        self.context_menu = None;
        self.set_chunk_transfer_progress(ChunkTransferProgress {
            phase: TransferPhase::EXPORT_REGION_PACK,
            completed: 0,
            total: chunk_count,
        });
        self.begin_task_toast(
            &task_id,
            t!("MapViewer.msg.exporting_region_chunks", count = chunk_count),
            cx,
        );
        self.status = t!("MapViewer.msg.exporting_region");
        let generation = self.metadata_generation;
        let world_path = self.world_path.clone();
        let query_budget = self.map_query_budget.clone();
        cx.notify();

        cx.spawn(async move |handle, cx| {
            enum RegionPackageExportEvent {
                Progress(ChunkTransferProgress),
                Complete(Result<PathBuf, String>),
            }

            let _query_permit = query_budget.acquire().await;
            let (event_sender, mut event_receiver) = unbounded::<RegionPackageExportEvent>();
            let progress_sender = event_sender.clone();
            let completion_sender = event_sender.clone();
            let task_id_for_background = task_id.clone();
            let cancel_for_background = cancel.clone();
            let task = cx.background_spawn(async move {
                let task_id_for_task = task_id_for_background;
                let cancel_for_task = cancel_for_background;
                let result = (|| {
                    check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                    let mut progress_sync = ChunkTransferTaskProgressSync::default();
                    let bytes = region_package::export(
                        &world_path,
                        source_anchor,
                        chunks,
                        Some(&cancel_for_task),
                        |progress| {
                            sync_map_operation_task_progress(
                                &task_id_for_task,
                                &mut progress_sync,
                                &progress,
                                TaskStage::MAP_EXPORT,
                            );
                            if progress_sender
                                .unbounded_send(RegionPackageExportEvent::Progress(progress))
                                .is_err()
                            {
                                tracing::debug!("region package export progress receiver dropped");
                            }
                        },
                    )?;
                    check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                    region_package::write(&path, &bytes)?;
                    Ok::<PathBuf, String>(path)
                })();
                let status =
                    map_operation_status_for_result(&result, &cancel_for_task, &task_id_for_task);
                let message = match (&result, status) {
                    (Ok(path), TaskFinishStatus::Completed) => Some(
                        t!(
                            "MapViewer.msg.region_done_path",
                            path = path.display().to_string()
                        )
                        .to_string(),
                    ),
                    (Err(error), _) => Some(error.clone()),
                    _ => None,
                };
                task_manager::finish_task(&task_id_for_task, status, message);
                if completion_sender
                    .unbounded_send(RegionPackageExportEvent::Complete(result))
                    .is_err()
                {
                    tracing::debug!("region package export completion receiver dropped");
                }
            });
            task.detach();
            let Some(view) = handle.upgrade() else {
                return Ok(());
            };
            while let Some(event) = event_receiver.next().await {
                let is_complete = matches!(&event, RegionPackageExportEvent::Complete(_));
                let task_id_for_ui = task_id.clone();
                view.update(cx, move |this, cx| {
                    if this.metadata_generation != generation {
                        return;
                    }
                    match event {
                        RegionPackageExportEvent::Progress(progress) => {
                            this.set_chunk_transfer_progress(progress);
                        }
                        RegionPackageExportEvent::Complete(result) => match result {
                            Ok(path) => {
                                this.complete_chunk_transfer_progress();
                                let message = t!(
                                    "MapViewer.msg.region_done",
                                    path = path.display().to_string()
                                );
                                this.status = message.clone();
                                this.resolve_task_toast(
                                    &task_id_for_ui,
                                    toast::ToastKind::Success,
                                    message,
                                    cx,
                                );
                            }
                            Err(error) => {
                                this.finish_chunk_transfer_progress();
                                if is_map_operation_cancelled_error(&error) {
                                    let message = t!("MapViewer.msg.region_cancelled");
                                    this.status = message.clone();
                                    this.resolve_task_toast(
                                        &task_id_for_ui,
                                        toast::ToastKind::Info,
                                        message,
                                        cx,
                                    );
                                } else {
                                    this.status = SharedString::from(error.clone());
                                    this.resolve_task_toast(
                                        &task_id_for_ui,
                                        toast::ToastKind::Error,
                                        SharedString::from(error),
                                        cx,
                                    );
                                }
                            }
                        },
                    }
                    cx.notify();
                })?;
                if is_complete {
                    break;
                }
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn import_structure_paths_from_drop(
        &mut self,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            self.status = t!("MapViewer.msg.no_import_file");
            toast::error(cx, self.status.clone());
            cx.notify();
            return;
        }
        let target = self.active_target_chunk_pos();
        let Some(path) = paths
            .iter()
            .find(|path| region_package::is_path(path))
            .cloned()
        else {
            if let Some(path) = paths
                .iter()
                .find(|path| mcstructure::is_mcstructure_path(path))
                .cloned()
            {
                self.import_mcstructure_at(path, target, false, cx);
            } else {
                self.status = t!("MapViewer.msg.drag_unsupported");
                toast::error(cx, self.status.clone());
                cx.notify();
            }
            return;
        };
        self.import_region_package_at(path, target, cx);
    }

    pub(super) fn open_import_structure_dialog(&mut self, cx: &mut Context<Self>) {
        let target = self.viewport_center_chunk_pos();
        with_file(
            "Bedrock Region / Structure",
            &[
                region_package::REGION_PACKAGE_EXTENSION,
                "bmcbl-region",
                mcstructure::MCSTRUCTURE_EXTENSION,
            ],
            cx,
            move |this, path, cx| {
                let Some(path) = path else {
                    this.status = t!("MapViewer.msg.import_cancel");
                    cx.notify();
                    return;
                };
                if region_package::is_path(&path) {
                    this.import_region_package_at(path, target, cx);
                } else if mcstructure::is_mcstructure_path(&path) {
                    this.import_mcstructure_at(path, target, false, cx);
                } else {
                    this.status = t!("MapViewer.msg.unsupported_import");
                    toast::error(cx, this.status.clone());
                    cx.notify();
                }
            },
        );
    }

    fn import_region_package_at(
        &mut self,
        path: PathBuf,
        target: ChunkPos,
        cx: &mut Context<Self>,
    ) {
        let task_id = task_manager::create_task(
            task_manager::TaskOptions::new(
                t!("MapViewer.task.import_region"),
                TaskStage::MAP_IMPORT,
            )
            .detail(
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("region.bmcblregion")
                    .to_string(),
            )
            .total(1),
        )
        .expect("task id must be unique");
        let cancel = CancelFlag::new();
        task_manager::register_cooperative_cancel(task_id.clone());
        task_manager::register_cancel_hook(task_id.clone(), {
            let cancel = cancel.clone();
            move || cancel.cancel()
        });
        self.context_menu = None;
        self.set_chunk_transfer_progress(ChunkTransferProgress {
            phase: TransferPhase::IMPORT_REGION_PACK,
            completed: 0,
            total: 1,
        });
        self.begin_task_toast(&task_id, t!("MapViewer.msg.importing_region"), cx);
        self.status = t!(
            "MapViewer.msg.importing_region_at",
            x = target.x,
            z = target.z
        );
        let generation = self.metadata_generation;
        cx.notify();

        cx.spawn(async move |handle, cx| {
            let task_id_for_task = task_id.clone();
            let cancel_for_task = cancel.clone();
            let result = cx
                .background_spawn(async move {
                    check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                    region_package::read(&path).and_then(|copied_chunk| {
                        check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                        let (preview_images, preview_error) =
                            match import_preview::copied_chunk_preview_images(&copied_chunk) {
                                Ok(images) => (images, None),
                                Err(error) => (BTreeMap::new(), Some(error)),
                            };
                        Ok((path, copied_chunk, preview_images, preview_error))
                    })
                })
                .await;
            let status = map_operation_status_for_result(&result, &cancel, &task_id);
            if status == TaskFinishStatus::Completed {
                task_manager::update_progress(
                    &task_id,
                    ProgressUpdate::advance(1)
                        .total(1)
                        .stage(TaskStage::MAP_IMPORT),
                );
            }
            let message = match (&result, status) {
                (Ok((path, copied_chunk, _, _)), TaskFinishStatus::Completed) => Some(
                    t!(
                        "MapViewer.msg.region_import_done_path",
                        chunks = copied_chunk.chunk_count(),
                        path = path.display().to_string()
                    )
                    .to_string(),
                ),
                (Err(error), _) => Some(error.clone()),
                _ => None,
            };
            task_manager::finish_task(&task_id, status, message);
            let Some(view) = handle.upgrade() else {
                return Ok(());
            };
            let task_id_for_ui = task_id.clone();
            view.update(cx, move |this, cx| {
                if this.metadata_generation != generation {
                    return;
                }
                match result {
                    Ok((path, copied_chunk, preview_images, preview_error)) => {
                        this.complete_chunk_transfer_progress();
                        let chunk_count = copied_chunk.chunk_count();
                        this.professional.copied_chunk = Some(copied_chunk);
                        this.professional.imported_region_package = true;
                        this.professional.imported_structure = None;
                        this.generator.preview_result_active = false;
                        this.image_generator.preview_result_active = false;
                        this.professional.copied_chunk_preview_images = preview_images;
                        this.clear_paste_preview_state(cx);
                        this.invalidate_preview_3d_mesh();
                        if this.set_paste_preview(
                            target,
                            PasteTransform::default(),
                            paste_rotation_degrees(PasteRotation::NoRotation),
                            None,
                            cx,
                        ) {
                            this.center_view_on_preview(cx);
                            let message = t!(
                                "MapViewer.msg.region_import_preview",
                                chunks = chunk_count,
                                preview = this.professional.copied_chunk_preview_images.len(),
                                x = target.x,
                                z = target.z
                            );
                            this.status = message.clone();
                            this.resolve_task_toast(
                                &task_id_for_ui,
                                toast::ToastKind::Success,
                                message,
                                cx,
                            );
                            cx.write_to_clipboard(ClipboardItem::new_string(format!(
                                "bmcbl-region {}",
                                path.display()
                            )));
                            if let Some(error) = preview_error {
                                toast::error(
                                    cx,
                                    t!("MapViewer.msg.preview_failed", error = error.to_string()),
                                );
                            }
                        }
                    }
                    Err(error) => {
                        this.finish_chunk_transfer_progress();
                        if is_map_operation_cancelled_error(&error) {
                            let message = t!("MapViewer.msg.region_import_cancelled");
                            this.status = message.clone();
                            this.resolve_task_toast(
                                &task_id_for_ui,
                                toast::ToastKind::Info,
                                message,
                                cx,
                            );
                        } else {
                            this.status = SharedString::from(error.clone());
                            this.resolve_task_toast(
                                &task_id_for_ui,
                                toast::ToastKind::Error,
                                SharedString::from(error),
                                cx,
                            );
                        }
                    }
                }
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn import_mcstructure_at(
        &mut self,
        path: PathBuf,
        target: ChunkPos,
        open_3d_after_import: bool,
        cx: &mut Context<Self>,
    ) {
        let task_id = task_manager::create_task(
            task_manager::TaskOptions::new(
                t!("MapViewer.task.import_structure"),
                TaskStage::MAP_IMPORT,
            )
            .detail(
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("structure.mcstructure")
                    .to_string(),
            )
            .total(1),
        )
        .expect("task id must be unique");
        let cancel = CancelFlag::new();
        task_manager::register_cooperative_cancel(task_id.clone());
        task_manager::register_cancel_hook(task_id.clone(), {
            let cancel = cancel.clone();
            move || cancel.cancel()
        });
        self.context_menu = None;
        self.set_chunk_transfer_progress(ChunkTransferProgress {
            phase: TransferPhase::IMPORT_STRUCTURE,
            completed: 0,
            total: 1,
        });
        self.begin_task_toast(&task_id, t!("MapViewer.msg.importing_mcstructure"), cx);
        self.status = t!(
            "MapViewer.msg.importing_structure_at",
            x = target.x,
            z = target.z,
            y = self.y_layer
        );
        let generation = self.metadata_generation;
        let origin_y = self.y_layer;
        cx.notify();

        cx.spawn(async move |handle, cx| {
            let task_id_for_task = task_id.clone();
            let cancel_for_task = cancel.clone();
            let result = cx
                .background_spawn(async move {
                    check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                    let import = mcstructure::read_import(&path, target, origin_y)?;
                    check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                    Ok::<_, String>((path, import))
                })
                .await;
            let status = map_operation_status_for_result(&result, &cancel, &task_id);
            if status == TaskFinishStatus::Completed {
                task_manager::update_progress(
                    &task_id,
                    ProgressUpdate::advance(1)
                        .total(1)
                        .stage(TaskStage::MAP_IMPORT),
                );
            }
            let message = match (&result, status) {
                (Ok((path, import)), TaskFinishStatus::Completed) => Some(
                    t!(
                        "MapViewer.msg.structure_import_done_path",
                        chunks = import.copied_chunk.chunk_count(),
                        path = path.display().to_string()
                    )
                    .to_string(),
                ),
                (Err(error), _) => Some(error.clone()),
                _ => None,
            };
            task_manager::finish_task(&task_id, status, message);
            let Some(view) = handle.upgrade() else {
                return Ok(());
            };
            let task_id_for_ui = task_id.clone();
            view.update(cx, move |this, cx| {
                if this.metadata_generation != generation {
                    return;
                }
                match result {
                    Ok((path, import)) => {
                        this.complete_chunk_transfer_progress();
                        let chunk_count = import.copied_chunk.chunk_count();
                        this.professional.copied_chunk = Some(import.copied_chunk);
                        this.professional.imported_region_package = false;
                        this.professional.imported_structure = Some(import.imported_structure);
                        this.generator.preview_result_active = false;
                        this.image_generator.preview_result_active = false;
                        this.professional.copied_chunk_preview_images = import.preview_images;
                        this.clear_paste_preview_state(cx);
                        this.invalidate_preview_3d_mesh();
                        if this.set_paste_preview(
                            target,
                            PasteTransform::default(),
                            paste_rotation_degrees(PasteRotation::NoRotation),
                            None,
                            cx,
                        ) {
                            this.center_view_on_preview(cx);
                            if open_3d_after_import {
                                this.show_right_preview_3d_panel(cx);
                                this.refresh_import_preview_3d(cx);
                            }
                            let message = t!(
                                "MapViewer.msg.structure_import_preview",
                                x = import.size.x,
                                y = import.size.y,
                                z = import.size.z,
                                chunks = chunk_count
                            );
                            this.status = message.clone();
                            this.resolve_task_toast(
                                &task_id_for_ui,
                                toast::ToastKind::Success,
                                message,
                                cx,
                            );
                            cx.write_to_clipboard(ClipboardItem::new_string(format!(
                                "mcstructure {}",
                                path.display()
                            )));
                        }
                    }
                    Err(error) => {
                        this.finish_chunk_transfer_progress();
                        if is_map_operation_cancelled_error(&error) {
                            let message = t!("MapViewer.msg.structure_import_cancelled");
                            this.status = message.clone();
                            this.resolve_task_toast(
                                &task_id_for_ui,
                                toast::ToastKind::Info,
                                message,
                                cx,
                            );
                        } else {
                            this.status = SharedString::from(error.clone());
                            this.resolve_task_toast(
                                &task_id_for_ui,
                                toast::ToastKind::Error,
                                SharedString::from(error),
                                cx,
                            );
                        }
                    }
                }
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn export_selection_mcstructure(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.professional.selection else {
            self.status = t!("MapViewer.msg.no_export_selection");
            cx.notify();
            return;
        };
        let export_center_y = self.y_layer;
        let default_file_name = mcstructure::default_file_name(selection, export_center_y);
        let Some(path) = pick_save_path(
            "Bedrock Structure",
            &[mcstructure::MCSTRUCTURE_EXTENSION],
            &default_file_name,
            cx,
        ) else {
            self.status = t!("MapViewer.msg.mcstructure_cancel");
            cx.notify();
            return;
        };
        let path = PathBuf::from(path);
        let bounds = selection.bounds();
        let chunk_count = selection.chunks().len();
        let task_id = task_manager::create_task(
            task_manager::TaskOptions::new(
                t!("MapViewer.task.export_structure"),
                TaskStage::MAP_EXPORT,
            )
            .detail(
                t!(
                    "MapViewer.msg.task_detail_chunks_file",
                    count = chunk_count,
                    file = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("selection.mcstructure")
                )
                .to_string(),
            )
            .total(task_progress_units(chunk_count.max(1))),
        )
        .expect("task id must be unique");
        let cancel = CancelFlag::new();
        task_manager::register_cooperative_cancel(task_id.clone());
        task_manager::register_cancel_hook(task_id.clone(), {
            let cancel = cancel.clone();
            move || cancel.cancel()
        });
        self.context_menu = None;
        self.set_chunk_transfer_progress(ChunkTransferProgress {
            phase: TransferPhase::EXPORT_STRUCTURE,
            completed: 0,
            total: chunk_count.max(1),
        });
        self.begin_task_toast(
            &task_id,
            t!(
                "MapViewer.msg.exporting_mcstructure",
                count = chunk_count,
                y = export_center_y
            ),
            cx,
        );
        self.status = t!("MapViewer.msg.exporting_structure_file");
        let generation = self.metadata_generation;
        let world_path = self.world_path.clone();
        cx.notify();

        cx.spawn(async move |handle, cx| {
            enum McStructureExportEvent {
                Progress(ChunkTransferProgress),
                Complete(Result<PathBuf, String>),
            }

            let (event_sender, mut event_receiver) = unbounded::<McStructureExportEvent>();
            let progress_sender = event_sender.clone();
            let completion_sender = event_sender.clone();
            let task_id_for_background = task_id.clone();
            let cancel_for_background = cancel.clone();
            let task = cx.background_spawn(async move {
                let task_id_for_task = task_id_for_background;
                let cancel_for_task = cancel_for_background;
                let mut progress_sync = ChunkTransferTaskProgressSync::default();
                let result = mcstructure::export_selection(
                    &world_path,
                    bounds,
                    export_center_y,
                    &path,
                    Some(&cancel_for_task),
                    |progress| {
                        sync_map_operation_task_progress(
                            &task_id_for_task,
                            &mut progress_sync,
                            &progress,
                            TaskStage::MAP_EXPORT,
                        );
                        if progress_sender
                            .unbounded_send(McStructureExportEvent::Progress(progress))
                            .is_err()
                        {
                            tracing::debug!("mcstructure export progress receiver dropped");
                        }
                    },
                );
                let status =
                    map_operation_status_for_result(&result, &cancel_for_task, &task_id_for_task);
                let message = match (&result, status) {
                    (Ok(path), TaskFinishStatus::Completed) => Some(
                        t!(
                            "MapViewer.msg.mcstructure_done_path",
                            path = path.display().to_string()
                        )
                        .to_string(),
                    ),
                    (Err(error), _) => Some(error.clone()),
                    _ => None,
                };
                task_manager::finish_task(&task_id_for_task, status, message);
                if completion_sender
                    .unbounded_send(McStructureExportEvent::Complete(result))
                    .is_err()
                {
                    tracing::debug!("mcstructure export completion receiver dropped");
                }
            });
            task.detach();
            let Some(view) = handle.upgrade() else {
                return Ok(());
            };
            while let Some(event) = event_receiver.next().await {
                let is_complete = matches!(&event, McStructureExportEvent::Complete(_));
                let task_id_for_ui = task_id.clone();
                view.update(cx, move |this, cx| {
                    if this.metadata_generation != generation {
                        return;
                    }
                    match event {
                        McStructureExportEvent::Progress(progress) => {
                            this.set_chunk_transfer_progress(progress);
                        }
                        McStructureExportEvent::Complete(result) => match result {
                            Ok(path) => {
                                this.complete_chunk_transfer_progress();
                                let message = t!(
                                    "MapViewer.msg.mcstructure_done",
                                    path = path.display().to_string()
                                );
                                this.status = message.clone();
                                this.resolve_task_toast(
                                    &task_id_for_ui,
                                    toast::ToastKind::Success,
                                    message,
                                    cx,
                                );
                            }
                            Err(error) => {
                                this.finish_chunk_transfer_progress();
                                if is_map_operation_cancelled_error(&error) {
                                    let message = t!("MapViewer.msg.structure_export_cancelled");
                                    this.status = message.clone();
                                    this.resolve_task_toast(
                                        &task_id_for_ui,
                                        toast::ToastKind::Info,
                                        message,
                                        cx,
                                    );
                                } else {
                                    this.status = SharedString::from(error.clone());
                                    this.resolve_task_toast(
                                        &task_id_for_ui,
                                        toast::ToastKind::Error,
                                        SharedString::from(error),
                                        cx,
                                    );
                                }
                            }
                        },
                    }
                    cx.notify();
                })?;
                if is_complete {
                    break;
                }
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn export_chunks_image(&mut self, cx: &mut Context<Self>) {
        let cached_export = self.chunk_image_export_source();
        let chunks = if cached_export.is_none() {
            self.professional
                .selection
                .map(ChunkSelection::chunks)
                .filter(|chunks| !chunks.is_empty())
                .unwrap_or_else(|| vec![self.active_target_chunk_pos()])
        } else {
            Vec::new()
        };
        let default_file_name = cached_export.as_ref().map_or_else(
            || export_file_name_for_chunks("chunk-image", &chunks),
            |export| export.file_name.clone(),
        );
        let Some(path) = pick_save_path("PNG Image", &["png"], &default_file_name, cx) else {
            self.status = t!("MapViewer.msg.image_cancel");
            cx.notify();
            return;
        };

        self.context_menu = None;
        let chunk_count = cached_export
            .as_ref()
            .map_or_else(|| chunks.len().max(1), |export| export.chunk_count);
        let task_id = task_manager::create_task(
            task_manager::TaskOptions::new(
                t!("MapViewer.task.export_images"),
                TaskStage::MAP_EXPORT,
            )
            .detail(
                t!(
                    "MapViewer.msg.task_detail_chunks_file",
                    count = chunk_count,
                    file = Path::new(&path)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("chunk-image.png")
                )
                .to_string(),
            )
            .total(task_progress_units(chunk_count.max(1))),
        )
        .expect("task id must be unique");
        let cancel = CancelFlag::new();
        task_manager::register_cooperative_cancel(task_id.clone());
        task_manager::register_cancel_hook(task_id.clone(), {
            let cancel = cancel.clone();
            move || cancel.cancel()
        });
        self.set_chunk_transfer_progress(ChunkTransferProgress {
            phase: TransferPhase::EXPORT_IMAGE,
            completed: 0,
            total: chunk_count,
        });
        self.begin_task_toast(
            &task_id,
            t!("MapViewer.msg.exporting_images_chunks", count = chunk_count),
            cx,
        );
        self.status = t!("MapViewer.msg.exporting_images");
        let world_path = self.world_path.clone();
        let render_backend = self.render_backend;
        let render_gpu_backend = self.render_gpu_backend;
        let mode = self.current_render_mode();
        let dimension = self.dimension;
        let layout = self.active_layout;
        let cpu_budget = self.cpu_budget;
        let tile_chunk_index =
            preview_tile_chunk_index_for_chunks(&chunks, layout, &self.tile_chunk_index);
        let canvas_preview_images = self.preview_images_for_chunks(&chunks);
        cx.notify();

        cx.spawn(async move |handle, cx| {
            enum ExportImageEvent {
                Progress(ChunkTransferProgress),
                Complete(Result<String, String>),
            }

            let (event_sender, mut event_receiver) = unbounded::<ExportImageEvent>();
            let progress_sender = event_sender.clone();
            let completion_sender = event_sender.clone();
            let task_id_for_background = task_id.clone();
            let cancel_for_background = cancel.clone();
            let task = cx.background_spawn(async move {
                let task_id_for_task = task_id_for_background;
                let cancel_for_task = cancel_for_background;
                let result = (|| {
                    check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                    let mut progress_sync = ChunkTransferTaskProgressSync::default();
                    let export = if let Some(export) = cached_export {
                        export
                    } else {
                        build_chunk_image_export(
                            world_path,
                            render_backend,
                            render_gpu_backend,
                            mode,
                            dimension,
                            layout,
                            cpu_budget,
                            tile_chunk_index,
                            canvas_preview_images,
                            chunks,
                            Some(&cancel_for_task),
                            |progress| {
                                sync_map_operation_task_progress(
                                    &task_id_for_task,
                                    &mut progress_sync,
                                    &progress,
                                    TaskStage::MAP_EXPORT,
                                );
                                if progress_sender
                                    .unbounded_send(ExportImageEvent::Progress(progress))
                                    .is_err()
                                {
                                    tracing::debug!("map image export progress receiver dropped");
                                }
                            },
                        )?
                    };
                    check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                    encode_chunk_image_export_png(&export)
                        .and_then(|bytes| {
                            check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                            std::fs::write(&path, bytes).map_err(|error| {
                                t!(
                                    "MapViewer.msg.write_image_failed",
                                    error = error.to_string()
                                )
                                .to_string()
                            })
                        })
                        .map(|()| {
                            task_manager::update_progress(
                                &task_id_for_task,
                                ProgressUpdate::advance(task_progress_units(chunk_count))
                                    .total(task_progress_units(chunk_count.max(1)))
                                    .stage(TaskStage::MAP_EXPORT),
                            );
                            path
                        })
                })();
                let status =
                    map_operation_status_for_result(&result, &cancel_for_task, &task_id_for_task);
                let message = match (&result, status) {
                    (Ok(path), TaskFinishStatus::Completed) => {
                        Some(t!("MapViewer.msg.image_done_path", path = path.clone()).to_string())
                    }
                    (Err(error), _) => Some(error.clone()),
                    _ => None,
                };
                task_manager::finish_task(&task_id_for_task, status, message);
                if completion_sender
                    .unbounded_send(ExportImageEvent::Complete(result))
                    .is_err()
                {
                    tracing::debug!("map image export completion receiver dropped");
                }
            });
            task.detach();
            let Some(view) = handle.upgrade() else {
                return Ok(());
            };
            while let Some(event) = event_receiver.next().await {
                let is_complete = matches!(&event, ExportImageEvent::Complete(_));
                let task_id_for_ui = task_id.clone();
                view.update(cx, move |this, cx| {
                    match event {
                        ExportImageEvent::Progress(progress) => {
                            this.set_chunk_transfer_progress(progress);
                        }
                        ExportImageEvent::Complete(result) => match result {
                            Ok(path) => {
                                this.complete_chunk_transfer_progress();
                                let message = t!("MapViewer.msg.image_done", path = path.clone());
                                this.status = message.clone();
                                this.resolve_task_toast(
                                    &task_id_for_ui,
                                    toast::ToastKind::Success,
                                    message,
                                    cx,
                                );
                            }
                            Err(error) => {
                                this.finish_chunk_transfer_progress();
                                if is_map_operation_cancelled_error(&error) {
                                    let message = t!("MapViewer.msg.image_export_cancelled");
                                    this.status = message.clone();
                                    this.resolve_task_toast(
                                        &task_id_for_ui,
                                        toast::ToastKind::Info,
                                        message,
                                        cx,
                                    );
                                } else {
                                    this.status = SharedString::from(error.clone());
                                    this.resolve_task_toast(
                                        &task_id_for_ui,
                                        toast::ToastKind::Error,
                                        SharedString::from(error),
                                        cx,
                                    );
                                }
                            }
                        },
                    }
                    cx.notify();
                })?;
                if is_complete {
                    break;
                }
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    fn chunk_image_export_source(&self) -> Option<ChunkImageExport> {
        if !self.paste_preview_images.is_empty() {
            return chunk_image_export_from_paste_preview(
                "paste-preview",
                self.paste_preview_images.as_ref(),
            );
        }
        if self.professional.copied_chunk_preview_images.is_empty() {
            return None;
        }
        chunk_image_export_from_copied_images(
            "copied-chunks",
            &self.professional.copied_chunk_preview_images,
        )
    }

    pub(super) fn copy_context_chunks(&mut self, cx: &mut Context<Self>) {
        let chunks = self
            .professional
            .selection
            .map(ChunkSelection::chunks)
            .filter(|chunks| !chunks.is_empty())
            .unwrap_or_else(|| vec![self.active_target_chunk_pos()]);
        self.copy_chunks(chunks, cx);
    }

    pub(super) fn copy_current_chunk(&mut self, cx: &mut Context<Self>) {
        self.copy_chunks(vec![self.active_target_chunk_pos()], cx);
    }

    pub(super) fn copy_chunks(&mut self, chunks: Vec<ChunkPos>, cx: &mut Context<Self>) {
        if chunks.is_empty() {
            self.status = t!("MapViewer.msg.no_copy_chunks");
            cx.notify();
            return;
        }
        if !self.world3d.try_start_copy() {
            self.report_clipboard_busy(cx);
            return;
        }
        let source_anchor = chunks[0];
        let chunk_count = chunks.len();
        let task_id = task_manager::create_task(
            task_manager::TaskOptions::new(t!("MapViewer.task.copy_chunks"), TaskStage::MAP_COPY)
                .detail(t!("MapViewer.msg.copy_detail", count = chunk_count).to_string())
                .total(task_progress_units(chunk_count.max(1))),
        )
        .expect("task id must be unique");
        let cancel = CancelFlag::new();
        task_manager::register_cooperative_cancel(task_id.clone());
        task_manager::register_cancel_hook(task_id.clone(), {
            let cancel = cancel.clone();
            move || cancel.cancel()
        });
        self.context_menu = None;
        self.set_chunk_transfer_progress(ChunkTransferProgress {
            phase: TransferPhase::COPY_CHUNKS,
            completed: 0,
            total: chunk_count,
        });
        self.begin_task_toast(
            &task_id,
            t!("MapViewer.msg.copying_chunks", count = chunk_count),
            cx,
        );
        self.status = if chunk_count == 1 {
            t!(
                "MapViewer.msg.copying_chunk_at",
                x = source_anchor.x,
                z = source_anchor.z
            )
        } else {
            t!("MapViewer.msg.copying_chunks", count = chunk_count)
        };
        let world_path = self.world_path.clone();
        let mode = self.current_render_mode();
        let dimension = self.dimension;
        let layout = self.active_layout;
        let cpu_budget = self.cpu_budget;
        let render_backend = self.render_backend;
        let render_gpu_backend = self.render_gpu_backend;
        let tile_chunk_index =
            preview_tile_chunk_index_for_chunks(&chunks, layout, &self.tile_chunk_index);
        let canvas_preview_images = self.preview_images_for_chunks(&chunks);
        cx.notify();

        cx.spawn(async move |handle, cx| {
            enum CopyChunkEvent {
                Progress(ChunkTransferProgress),
                Complete(Result<CopyChunkComplete, String>),
            }

            let (event_sender, mut event_receiver) = unbounded::<CopyChunkEvent>();
            let progress_sender = event_sender.clone();
            let completion_sender = event_sender.clone();
            let task_id_for_background = task_id.clone();
            let cancel_for_background = cancel.clone();
            let task = cx.background_spawn(async move {
                let task_id_for_task = task_id_for_background;
                let cancel_for_task = cancel_for_background;
                let result = (|| {
                    check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                    let world = World::open(&world_path, bedrock_world::OpenOptions::default())
                        .map_err(|error| error.to_string())?;
                    let editor = WorldEditor::from_world(world);
                    let mut progress_sync = ChunkTransferTaskProgressSync::default();
                    let copied_chunk = copy_chunks(
                        &editor,
                        source_anchor,
                        chunks,
                        Some(&cancel_for_task),
                        |progress| {
                            sync_map_operation_task_progress(
                                &task_id_for_task,
                                &mut progress_sync,
                                &progress,
                                TaskStage::MAP_COPY,
                            );
                            let _ =
                                progress_sender.unbounded_send(CopyChunkEvent::Progress(progress));
                        },
                    )
                    .map_err(|error| error.to_string())?;
                    drop(editor);
                    check_map_operation_cancelled(&cancel_for_task, &task_id_for_task)?;
                    let _ = progress_sender.unbounded_send(CopyChunkEvent::Progress(
                        ChunkTransferProgress {
                            phase: TransferPhase::BUILD_PASTE_PREVIEW,
                            completed: 0,
                            total: copied_chunk.chunk_count(),
                        },
                    ));
                    let (preview_images, preview_error) = match render_copy_previews(
                        world_path,
                        render_backend,
                        render_gpu_backend,
                        mode,
                        dimension,
                        layout,
                        cpu_budget,
                        tile_chunk_index,
                        &copied_chunk,
                        Some(&cancel_for_task),
                    ) {
                        Ok(mut preview_images) if !preview_images.is_empty() => {
                            for (chunk, image) in canvas_preview_images {
                                preview_images.entry(chunk).or_insert(image);
                            }
                            (preview_images, None)
                        }
                        Ok(_) => (canvas_preview_images, None),
                        Err(error) if is_map_operation_cancelled_error(&error) => {
                            return Err(error);
                        }
                        Err(error) => (canvas_preview_images, Some(error)),
                    };
                    task_manager::update_progress(
                        &task_id_for_task,
                        ProgressUpdate::advance(task_progress_units(copied_chunk.chunk_count()))
                            .total(task_progress_units(copied_chunk.chunk_count().max(1)))
                            .stage(TaskStage::MAP_COPY),
                    );
                    Ok(CopyChunkComplete {
                        copied_chunk,
                        preview_images,
                        preview_error,
                    })
                })();
                let status =
                    map_operation_status_for_result(&result, &cancel_for_task, &task_id_for_task);
                let message = match (&result, status) {
                    (Ok(complete), TaskFinishStatus::Completed) => Some(
                        t!(
                            "MapViewer.msg.copy_done",
                            count = complete.copied_chunk.chunk_count()
                        )
                        .to_string(),
                    ),
                    (Err(error), _) => Some(error.clone()),
                    _ => None,
                };
                task_manager::finish_task(&task_id_for_task, status, message);
                if completion_sender
                    .unbounded_send(CopyChunkEvent::Complete(result))
                    .is_err()
                {
                    tracing::debug!("copy chunk completion receiver dropped");
                }
            });
            task.detach();
            let Some(view) = handle.upgrade() else {
                return Ok(());
            };
            while let Some(event) = event_receiver.next().await {
                let is_complete = matches!(&event, CopyChunkEvent::Complete(_));
                let task_id_for_ui = task_id.clone();
                view.update(cx, move |this, cx| {
                    if is_complete {
                        this.world3d.finish_copy();
                    }
                    match event {
                        CopyChunkEvent::Progress(progress) => {
                            this.set_chunk_transfer_progress(progress);
                        }
                        CopyChunkEvent::Complete(result) => match result {
                            Ok(complete) => {
                                this.complete_chunk_transfer_progress();
                                let CopyChunkComplete {
                                    copied_chunk,
                                    preview_images,
                                    preview_error,
                                } = complete;
                                let source = copied_chunk.source;
                                let chunk_count = copied_chunk.chunk_count();
                                this.professional.copied_chunk = Some(copied_chunk);
                                this.professional.imported_region_package = false;
                                this.professional.imported_structure = None;
                                this.generator.preview_result_active = false;
                                this.image_generator.preview_result_active = false;
                                this.professional.copied_chunk_preview_images = preview_images;
                                this.clear_paste_preview_state(cx);
                                this.invalidate_preview_3d_mesh();
                                cx.write_to_clipboard(ClipboardItem::new_string(format!(
                                    "bmcbl-chunks {} {} {} {}",
                                    source.dimension.id(),
                                    source.x,
                                    source.z,
                                    chunk_count
                                )));
                                let mut status = if chunk_count == 1 {
                                    t!("MapViewer.msg.copied_chunk", x = source.x, z = source.z)
                                } else {
                                    t!(
                                        "MapViewer.msg.copied_chunks",
                                        count = chunk_count,
                                        x = source.x,
                                        z = source.z
                                    )
                                };
                                if let Some(error) = preview_error {
                                    let status_text = status.as_ref().to_string();
                                    status = t!(
                                        "MapViewer.msg.copy_preview_canvas",
                                        status = status_text,
                                        error = error.to_string()
                                    );
                                    toast::error(
                                        cx,
                                        t!(
                                            "MapViewer.msg.paste_preview_image_failed",
                                            error = error.to_string()
                                        ),
                                    );
                                }
                                this.status = status.clone();
                                this.resolve_task_toast(
                                    &task_id_for_ui,
                                    toast::ToastKind::Success,
                                    status,
                                    cx,
                                );
                            }
                            Err(error) => {
                                this.finish_chunk_transfer_progress();
                                if is_map_operation_cancelled_error(&error) {
                                    let message = t!("MapViewer.msg.copy_cancelled");
                                    this.status = message.clone();
                                    this.resolve_task_toast(
                                        &task_id_for_ui,
                                        toast::ToastKind::Info,
                                        message,
                                        cx,
                                    );
                                } else {
                                    this.status = SharedString::from(error.clone());
                                    this.resolve_task_toast(
                                        &task_id_for_ui,
                                        toast::ToastKind::Error,
                                        SharedString::from(error),
                                        cx,
                                    );
                                }
                            }
                        },
                    }
                    cx.notify();
                })?;
                if is_complete {
                    break;
                }
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn paste_copied_chunk_to_context(
        &mut self,
        rotation: PasteRotation,
        cx: &mut Context<Self>,
    ) {
        let Some(copied_chunk) = self.professional.copied_chunk.as_ref() else {
            self.status = t!("MapViewer.msg.no_copied_chunk");
            toast::error(cx, self.status.clone());
            cx.notify();
            return;
        };
        let chunk_count = copied_chunk.chunk_count();
        let target = self.active_target_chunk_pos();
        let transform = PasteTransform::from_rotation(rotation);
        if !self.set_paste_preview(
            target,
            transform,
            paste_rotation_degrees(rotation),
            None,
            cx,
        ) {
            return;
        }
        self.status = t!(
            "MapViewer.msg.paste_ready",
            count = chunk_count,
            transform = transform.label()
        );
        cx.notify();
    }

    pub(super) fn add_context_marker(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = self.context_menu {
            Arc::make_mut(self.markers.entry(self.dimension).or_default()).push(Marker {
                x: menu.block_x,
                z: menu.block_z,
                label: SharedString::from(format!("{}, {}", menu.block_x, menu.block_z)),
                player_id: None,
            });
            self.markers_generation = self.markers_generation.saturating_add(1);
            self.status = t!("MapViewer.msg.marker_added");
        }
        self.context_menu = None;
        cx.notify();
    }

    pub(super) fn clear_dimension_markers(&mut self, cx: &mut Context<Self>) {
        if self.markers.remove(&self.dimension).is_some() {
            self.markers_generation = self.markers_generation.saturating_add(1);
        }
        self.context_menu = None;
        self.status = t!("MapViewer.msg.markers_cleared");
        cx.notify();
    }

    pub(super) fn toggle_slime_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay_options.slime_chunks = !self.overlay_options.slime_chunks;
        cx.notify();
    }

    pub(super) fn toggle_entity_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay_options.entities = !self.overlay_options.entities;
        self.refresh_professional_overlays(cx);
        cx.notify();
    }

    pub(super) fn toggle_block_entity_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay_options.block_entities = !self.overlay_options.block_entities;
        self.refresh_professional_overlays(cx);
        cx.notify();
    }

    pub(super) fn toggle_pending_tick_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay_options.pending_ticks = !self.overlay_options.pending_ticks;
        self.refresh_professional_overlays(cx);
        cx.notify();
    }

    pub(super) fn toggle_load_risk_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay_options.load_risk = !self.overlay_options.load_risk;
        self.refresh_professional_overlays(cx);
        cx.notify();
    }

    pub(super) fn toggle_village_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay_options.villages = !self.overlay_options.villages;
        if self.overlay_options.villages {
            self.professional.overlay_bounds = None;
            self.refresh_village_index(cx);
        }
        self.refresh_professional_overlays(cx);
        cx.notify();
    }

    pub(super) fn toggle_hsa_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay_options.hardcoded_spawn_areas = !self.overlay_options.hardcoded_spawn_areas;
        self.refresh_professional_overlays(cx);
        cx.notify();
    }

    pub(super) fn set_slime_farm_search_mode(
        &mut self,
        mode: SlimeFarmSearchMode,
        cx: &mut Context<Self>,
    ) {
        if self.slime_farm_search_mode == mode {
            return;
        }
        self.slime_farm_search_mode = mode;
        self.professional.highlighted_slime_candidate = None;
        self.refresh_professional_render_caches(cx);
        cx.notify();
    }

    pub(super) fn set_slime_farm_scope_mode(
        &mut self,
        mode: SlimeFarmScopeMode,
        cx: &mut Context<Self>,
    ) {
        if self.slime_farm_scope_mode == mode && self.advanced_slime_scan.is_none() {
            return;
        }
        self.slime_farm_scope_mode = mode;
        self.advanced_slime_scan = None;
        self.cancel_slime_farm_candidate_query();
        self.professional.slime_farm_candidates = None;
        self.professional.highlighted_slime_candidate = None;

        if mode == SlimeFarmScopeMode::SelectedPlayer
            && self.selected_player_slime_bounds().is_none()
        {
            if let Some(id) = self.players.selected.clone() {
                self.load_player_detail(id, cx);
                return;
            }
        }

        self.refresh_professional_render_caches(cx);
        cx.notify();
    }

    pub(super) fn set_context_selection_start(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu else {
            return;
        };
        let chunk = context_menu_chunk(menu, self.dimension);
        self.clear_paste_preview_state(cx);
        self.professional.selection = Some(ChunkSelection {
            start: chunk,
            end: self
                .professional
                .selection
                .map_or(chunk, |selection| selection.end),
        });
        self.sync_2d_volume_selection(cx);
        self.invalidate_preview_3d_mesh();
        self.refresh_professional_render_caches(cx);
        self.context_menu = None;
        self.status = t!(
            "MapViewer.msg.selection_start_set",
            x = chunk.x,
            z = chunk.z
        );
        cx.notify();
    }

    pub(super) fn set_context_selection_end(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu else {
            return;
        };
        let chunk = context_menu_chunk(menu, self.dimension);
        self.clear_paste_preview_state(cx);
        self.professional.selection = Some(ChunkSelection {
            start: self
                .professional
                .selection
                .map_or(chunk, |selection| selection.start),
            end: chunk,
        });
        self.sync_2d_volume_selection(cx);
        self.invalidate_preview_3d_mesh();
        self.refresh_professional_render_caches(cx);
        self.context_menu = None;
        self.status = t!("MapViewer.msg.selection_end_set", x = chunk.x, z = chunk.z);
        cx.notify();
    }

    pub(super) fn clear_professional_selection(&mut self, cx: &mut Context<Self>) {
        self.professional.selection = None;
        self.professional.volume_selection = None;
        self.sync_2d_volume_selection(cx);
        self.professional.detail_generation = self.professional.detail_generation.saturating_add(1);
        self.cancel_slime_farm_candidate_query();
        self.professional.slime_farm_candidates = None;
        self.professional.highlighted_slime_candidate = None;
        self.professional.selection_stats = None;
        self.professional.pending_edit_confirmation = None;
        self.clear_paste_preview_state(cx);
        self.clear_preview_3d_resources(true);
        self.refresh_professional_render_caches(cx);
        self.status = t!("MapViewer.msg.selection_cleared");
        let colors = self.theme_colors(cx);
        self.sync_canvas_snapshot(colors, cx);
        cx.notify();
    }

    pub(super) fn open_context_hsa_editor(&mut self, cx: &mut Context<Self>) {
        let Some(chunk) = self.context_chunk_pos() else {
            self.status = t!("MapViewer.msg.chunk_unknown");
            cx.notify();
            return;
        };
        self.load_edit_detail(
            EditTarget::HsaChunk {
                chunk,
                source: None,
            },
            cx,
        );
    }

    pub(super) fn open_context_block_entities_editor(&mut self, cx: &mut Context<Self>) {
        let Some(chunk) = self.context_chunk_pos() else {
            self.status = t!("MapViewer.msg.chunk_unknown");
            cx.notify();
            return;
        };
        self.load_edit_detail(
            EditTarget::BlockEntities {
                chunk,
                source: None,
            },
            cx,
        );
    }

    pub(super) fn open_context_block_entity_editor(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu else {
            return;
        };
        let chunk = BlockPos {
            x: menu.block_x,
            y: self.y_layer,
            z: menu.block_z,
        }
        .to_chunk_pos(self.dimension);
        let block = BlockPos {
            x: menu.block_x,
            y: self.y_layer,
            z: menu.block_z,
        };
        if self.map_image_selecting_block() {
            self.select_map_image_block(chunk, block, cx);
        } else {
            self.load_edit_detail(EditTarget::BlockEntityAt { chunk, block }, cx);
        }
    }

    pub(super) fn open_context_actors_editor(&mut self, cx: &mut Context<Self>) {
        let Some(chunk) = self.context_chunk_pos() else {
            self.status = t!("MapViewer.msg.chunk_unknown");
            cx.notify();
            return;
        };
        self.load_edit_detail(EditTarget::Actors(chunk), cx);
    }

    pub(super) fn open_context_heightmap_editor(&mut self, cx: &mut Context<Self>) {
        let Some(chunk) = self.context_chunk_pos() else {
            self.status = t!("MapViewer.msg.chunk_unknown");
            cx.notify();
            return;
        };
        self.load_edit_detail(
            EditTarget::HeightMap {
                chunk,
                version: None,
            },
            cx,
        );
    }

    pub(super) fn open_context_biome_storage_editor(&mut self, cx: &mut Context<Self>) {
        let Some(chunk) = self.context_chunk_pos() else {
            self.status = t!("MapViewer.msg.chunk_unknown");
            cx.notify();
            return;
        };
        self.load_edit_detail(
            EditTarget::BiomeStorage {
                chunk,
                version: None,
            },
            cx,
        );
    }

    pub(super) fn context_chunk_pos(&self) -> Option<ChunkPos> {
        self.context_menu.map(|menu| {
            BlockPos {
                x: menu.block_x,
                y: self.y_layer,
                z: menu.block_z,
            }
            .to_chunk_pos(self.dimension)
        })
    }

    pub(super) fn set_professional_detail(
        &mut self,
        detail: Option<ProfessionalDetail>,
        cx: &mut Context<Self>,
    ) {
        self.professional.detail_generation = self.professional.detail_generation.saturating_add(1);
        self.professional.detail = detail;
        self.editor_document.loading = false;
        self.editor_document.saving = false;
        self.editor_document.dirty = false;
        if let Some(detail) = self.professional.detail.as_ref() {
            self.ui_state.active_right_panel = MapViewerRightPanel::Nbt;
            self.ui_state.set_right_panel_open(true);
            self.editor_document.target = detail.edit_target();
            self.editor_document.title = detail.title();
            self.editor_document.text = detail.json();
        } else {
            self.editor_document = EditorDocument::default();
        }
        let text = self.editor_document.text.clone();
        self.editor_state.update(cx, |editor, cx| {
            editor.set_language(CodeEditorLanguage::JsonNbt, cx);
            editor.set_value(text, cx);
        });
    }
}

pub(super) fn canvas_pointer_move_action(
    pressed_button: Option<MouseButton>,
    map_drag_active: bool,
    right_selection_active: bool,
    preview_3d_drag_active: bool,
    dock_drag_active: bool,
) -> CanvasPointerMoveAction {
    match pressed_button {
        Some(MouseButton::Left) if map_drag_active || dock_drag_active => {
            CanvasPointerMoveAction::UpdateMapPointer
        }
        Some(MouseButton::Left | MouseButton::Right) | None if right_selection_active => {
            CanvasPointerMoveAction::UpdateRightSelection
        }
        Some(MouseButton::Left | MouseButton::Right) if preview_3d_drag_active => {
            CanvasPointerMoveAction::Ignore
        }
        _ if map_drag_active
            || right_selection_active
            || preview_3d_drag_active
            || dock_drag_active =>
        {
            CanvasPointerMoveAction::ReleaseStaleCaptures
        }
        _ => CanvasPointerMoveAction::UpdateMapPointer,
    }
}

fn latest_preview_resource_package(versions: &[LaunchVersionEntry]) -> Option<PathBuf> {
    versions
        .iter()
        .filter(|entry| {
            crate::core::minecraft::paths::has_vanilla_resource_pack(Path::new(entry.path.as_ref()))
        })
        .min_by(|left, right| {
            crate::core::version::launch_versions::compare_versions_desc(
                left.version.as_ref(),
                right.version.as_ref(),
            )
            .then_with(|| left.path.cmp(&right.path))
        })
        .map(|entry| PathBuf::from(entry.path.as_ref()))
}

pub(super) fn preview_3d_resource_package_paths(world_path: &Path, cx: &App) -> Vec<PathBuf> {
    let mut package_paths = Vec::new();
    // Rendering uses the newest available vanilla stack, independently of the
    // version that last wrote this world. World decoding retains its own version semantics.
    let selected = cx.read_global(|state: &LocalVersionsState, _cx| {
        latest_preview_resource_package(state.versions.as_ref())
    });
    if let Some(path) = selected {
        bedrock_block_model::resource_pack::append_unique_path(&mut package_paths, path);
    }
    if let Some(path) = newest_bmcbl_resource_package() {
        bedrock_block_model::resource_pack::append_unique_path(&mut package_paths, path);
    }
    let launcher_path = cx.read_global(|state: &LauncherState, _cx| {
        let path = state.package_path.to_string();
        (!path.trim().is_empty()).then(|| PathBuf::from(path))
    });
    if let Some(path) = launcher_path {
        bedrock_block_model::resource_pack::append_unique_path(&mut package_paths, path);
    }

    for package_path in crate::core::minecraft::paths::infer_package_roots(world_path) {
        bedrock_block_model::resource_pack::append_unique_path(&mut package_paths, package_path);
    }

    select_preview_resource_package(package_paths)
}

fn select_preview_resource_package(candidates: Vec<PathBuf>) -> Vec<PathBuf> {
    // Each candidate is a complete game version. Only its own vanilla overlays
    // belong in the render stack; fallback installs must not override its assets.
    candidates
        .into_iter()
        .find(|path| crate::core::minecraft::paths::has_vanilla_resource_pack(path))
        .into_iter()
        .collect()
}

#[cfg(test)]
mod resource_package_tests {
    use super::{
        LaunchVersionEntry, latest_preview_resource_package, select_preview_resource_package,
    };
    use std::path::PathBuf;

    #[test]
    fn preview_resources_select_game_version_instead_of_custom_folder_names() {
        let temp = tempfile::tempdir().unwrap();
        let make = |folder: &str, version: &str| {
            let path = temp.path().join(folder);
            std::fs::create_dir_all(path.join("data/resource_packs/vanilla/textures")).unwrap();
            LaunchVersionEntry {
                folder: folder.into(),
                name: folder.into(),
                version: version.into(),
                manifest_version: version.into(),
                path: path.to_string_lossy().as_ref().into(),
                kind: "Release".into(),
                custom_icon_path: None,
                mod_loaders: std::sync::Arc::from([]),
                game_info: Default::default(),
            }
        };
        let older = make("99.0", "1.26.40");
        let newer = make("custom", "1.26.51");
        assert_eq!(
            latest_preview_resource_package(&[older, newer.clone()]),
            Some(PathBuf::from(newer.path.as_ref()))
        );
    }

    #[test]
    fn preview_resources_use_one_complete_version_and_skip_missing_candidates() {
        let temp = tempfile::tempdir().unwrap();
        let matched = temp.path().join("matched");
        let fallback = temp.path().join("fallback");
        for package in [&matched, &fallback] {
            std::fs::create_dir_all(package.join("data/resource_packs/vanilla/textures")).unwrap();
        }
        assert_eq!(
            select_preview_resource_package(vec![
                temp.path().join("missing"),
                matched.clone(),
                fallback
            ]),
            vec![matched]
        );
        assert!(select_preview_resource_package(vec![temp.path().join("missing")]).is_empty());
    }
}

/// Finds the newest complete BMCBL-managed resource installation.
fn newest_bmcbl_resource_package() -> Option<PathBuf> {
    let versions_dir = crate::utils::file_ops::bmcbl_subdir("versions");
    let entries = std::fs::read_dir(&versions_dir).ok()?;
    let mut newest: Option<(Vec<u32>, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let numbers: Vec<u32> = name
            .split('.')
            .filter_map(|part| part.parse::<u32>().ok())
            .collect();
        if numbers.is_empty() || !crate::core::minecraft::paths::has_vanilla_resource_pack(&path) {
            continue;
        }
        if newest
            .as_ref()
            .is_none_or(|(best_numbers, _)| numbers > *best_numbers)
        {
            newest = Some((numbers.clone(), path.clone()));
        }
    }
    newest.map(|(_, path)| path)
}

pub(super) fn take_pointer_captures(
    drag: &mut Option<DragState>,
    right_selection_drag: &mut Option<RightSelectionDrag>,
    preview_3d_drag: &mut Option<Preview3dDragState>,
    dock_drag: &mut Option<DockDragState>,
) -> PointerCaptureRelease {
    PointerCaptureRelease {
        map_drag: drag.take().is_some(),
        right_selection: right_selection_drag.take().is_some(),
        preview_3d_drag: preview_3d_drag.take().is_some(),
        dock_drag: dock_drag.take().is_some(),
    }
}

pub(super) fn take_preview_3d_pointer_capture(
    preview_3d_drag: &mut Option<Preview3dDragState>,
) -> bool {
    preview_3d_drag.take().is_some()
}

pub(super) fn log_pointer_capture_release(source: &'static str, release: PointerCaptureRelease) {
    tracing::debug!(
        target: "bmcbl::ui::window::map_viewer::view",
        source,
        map_drag = release.map_drag,
        right_selection = release.right_selection,
        preview_3d_drag = release.preview_3d_drag,
        dock_drag = release.dock_drag,
        "map_viewer pointer_capture_released"
    );
}

pub(super) fn replace_paste_preview_image_set(
    current: &mut Arc<Vec<PastePreviewImage>>,
    images: Vec<PastePreviewImage>,
) {
    *current = Arc::new(images);
}

fn paste_preview_image_for_chunk(
    source: &CopiedChunkPreviewImage,
    target: ChunkPos,
    transform: PasteTransform,
) -> Option<PastePreviewImage> {
    let source_pixels = source.image.as_bytes(0)?;
    let expected_len = usize::try_from(source.width)
        .ok()
        .and_then(|width| {
            usize::try_from(source.height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixel_count| pixel_count.checked_mul(4))?;
    if source_pixels.len() < expected_len {
        return None;
    }

    let (output_width, output_height) = match transform.rotation {
        PasteRotation::NoRotation | PasteRotation::Rotate180 => (source.width, source.height),
        PasteRotation::Clockwise90 | PasteRotation::CounterClockwise90 => {
            (source.height, source.width)
        }
    };
    let output_len = usize::try_from(output_width)
        .ok()
        .and_then(|width| {
            usize::try_from(output_height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixel_count| pixel_count.checked_mul(4))?;
    let mut output = vec![0_u8; output_len];
    let output_width_usize = usize::try_from(output_width).ok()?;
    let source_width_usize = usize::try_from(source.width).ok()?;
    for source_y in 0..source.height {
        for source_x in 0..source.width {
            let (target_x, target_y) = transformed_preview_pixel(
                source_x,
                source_y,
                source.width,
                source.height,
                transform,
            );
            let source_index = usize::try_from(source_y)
                .ok()?
                .checked_mul(source_width_usize)?
                .checked_add(usize::try_from(source_x).ok()?)?
                .checked_mul(4)?;
            let target_index = usize::try_from(target_y)
                .ok()?
                .checked_mul(output_width_usize)?
                .checked_add(usize::try_from(target_x).ok()?)?
                .checked_mul(4)?;
            output[target_index] = source_pixels[source_index];
            output[target_index + 1] = source_pixels[source_index + 1];
            output[target_index + 2] = source_pixels[source_index + 2];
            output[target_index + 3] =
                ((u16::from(source_pixels[source_index + 3]) * 184) / 255) as u8;
        }
    }
    let image = render_image_from_rgba_pixels(output_width, output_height, output)?;
    Some(PastePreviewImage {
        target,
        image,
        width: output_width,
        height: output_height,
    })
}

fn copied_chunk_bounds(copied_chunk: &CopiedChunkData) -> Option<(i32, i32, i32, i32)> {
    let mut chunks = copied_chunk.chunks.iter().map(|chunk| chunk.chunk);
    let first = chunks.next()?;
    let (mut min_x, mut max_x, mut min_z, mut max_z) = (first.x, first.x, first.z, first.z);
    for chunk in chunks {
        min_x = min_x.min(chunk.x);
        max_x = max_x.max(chunk.x);
        min_z = min_z.min(chunk.z);
        max_z = max_z.max(chunk.z);
    }
    Some((min_x, max_x, min_z, max_z))
}

fn fallback_copied_chunk_preview_image(
    chunk: ChunkPos,
    source_anchor: ChunkPos,
    bounds: (i32, i32, i32, i32),
) -> Option<CopiedChunkPreviewImage> {
    let (min_x, max_x, min_z, max_z) = bounds;
    let mut pixels = vec![0_u8; 16 * 16 * 4];
    let is_origin = chunk == source_anchor;
    let is_positive_x_edge = chunk.x == max_x;
    let is_positive_z_edge = chunk.z == max_z;
    for z in 0..16 {
        for x in 0..16 {
            let is_border = x == 0 || x == 15 || z == 0 || z == 15;
            let color = if is_origin && x <= 5 && z <= 5 {
                [34, 197, 94, 224]
            } else if is_positive_x_edge && x >= 11 {
                [239, 68, 68, 210]
            } else if is_positive_z_edge && z >= 11 {
                [59, 130, 246, 210]
            } else if is_border {
                [245, 158, 11, 160]
            } else {
                let width = max_x.saturating_sub(min_x).max(1);
                let depth = max_z.saturating_sub(min_z).max(1);
                let x_ratio = (chunk.x.saturating_sub(min_x) as f32 / width as f32).clamp(0.0, 1.0);
                let z_ratio = (chunk.z.saturating_sub(min_z) as f32 / depth as f32).clamp(0.0, 1.0);
                [
                    (220.0 + 24.0 * x_ratio) as u8,
                    (150.0 + 36.0 * (1.0 - z_ratio)) as u8,
                    (36.0 + 84.0 * z_ratio) as u8,
                    118,
                ]
            };
            let index = (z * 16 + x) * 4;
            pixels[index] = color[0];
            pixels[index + 1] = color[1];
            pixels[index + 2] = color[2];
            pixels[index + 3] = color[3];
        }
    }
    let image = render_image_from_rgba_pixels(16, 16, pixels)?;
    Some(CopiedChunkPreviewImage {
        chunk,
        image,
        width: 16,
        height: 16,
    })
}

#[allow(clippy::too_many_arguments)]
fn render_copy_previews(
    world_path: PathBuf,
    render_backend: RenderBackend,
    render_gpu_backend: RenderGpuBackend,
    mode: RenderMode,
    dimension: Dimension,
    layout: RenderLayout,
    cpu_budget: RenderCpuBudget,
    tile_chunk_index: TileChunkIndex,
    copied_chunk: &CopiedChunkData,
    cancel: Option<&CancelFlag>,
) -> Result<BTreeMap<ChunkPos, CopiedChunkPreviewImage>, String> {
    if cancel.is_some_and(CancelFlag::is_cancelled) {
        return Err(MAP_OPERATION_CANCELLED_MESSAGE.to_string());
    }
    let chunks_per_tile = i32::try_from(layout.chunks_per_tile)
        .map_err(|_| t!("MapViewer.image.preview_tile_layout_invalid").to_string())?
        .max(1);
    let mut chunks_by_tile: BTreeMap<(i32, i32), Vec<ChunkPos>> = BTreeMap::new();
    for chunk in &copied_chunk.chunks {
        let coord = (
            chunk.chunk.x.div_euclid(chunks_per_tile),
            chunk.chunk.z.div_euclid(chunks_per_tile),
        );
        chunks_by_tile.entry(coord).or_default().push(chunk.chunk);
    }
    if chunks_by_tile.is_empty() {
        return Ok(BTreeMap::new());
    }

    let render_session = Arc::new(open_map_render_session(
        world_path.clone(),
        render_backend,
        render_gpu_backend,
    )?);
    if cancel.is_some_and(CancelFlag::is_cancelled) {
        return Err(MAP_OPERATION_CANCELLED_MESSAGE.to_string());
    }
    let mut plans = Vec::with_capacity(chunks_by_tile.len());
    for (coord, chunks) in &chunks_by_tile {
        let indexed_positions = tile_chunk_index
            .get(coord)
            .map(Arc::clone)
            .unwrap_or_else(|| TileChunkPositions::from(chunks.clone()));
        plans.push(RenderTilePlan::new(
            dimension,
            mode,
            layout,
            *coord,
            indexed_positions,
        )?);
    }

    let center_tile = (
        copied_chunk.source.x.div_euclid(chunks_per_tile),
        copied_chunk.source.z.div_euclid(chunks_per_tile),
    );
    let render_cancel = RenderCancelFlag::new();
    let (event_sender, mut event_receiver) = unbounded::<TileRenderEvent>();
    let tile_cache_validation_seed =
        bedrock_map_render::cache::preset_validation_seed(render_backend, render_gpu_backend);
    render_tile_batch_stream(
        TileBatchRequest {
            render_session,
            dimension,
            layout,
            center_tile,
            cache_policy: RenderCachePolicy::Use,
            plans,
            cpu_budget,
            render_backend,
            render_gpu_backend,
            tile_cache_validation_seed,
            quick_reveal: true,
            render_cancel,
        },
        event_sender,
    )?;

    let mut preview_images = BTreeMap::new();
    while let Ok(event) = event_receiver.try_recv() {
        if cancel.is_some_and(CancelFlag::is_cancelled) {
            return Err(MAP_OPERATION_CANCELLED_MESSAGE.to_string());
        }
        if let TileRenderEvent::ReadyBatch { tiles } = event {
            for ReadyTile { coord, tile, .. } in tiles {
                let Some(chunks) = chunks_by_tile.get(&coord) else {
                    continue;
                };
                let Ok((pixels, pixel_format)) = render_image_pixels(
                    tile.image.as_ref(),
                    tile.pixel_format,
                    tile.width,
                    tile.height,
                ) else {
                    continue;
                };
                for chunk in chunks {
                    if let Some(image) = copy_chunk_preview_image_from_tile(
                        *chunk,
                        coord,
                        chunks_per_tile,
                        pixels,
                        pixel_format,
                        tile.width,
                        tile.height,
                    ) {
                        preview_images.insert(image.chunk, image);
                    }
                }
            }
        }
    }

    Ok(preview_images)
}

fn preview_tile_chunk_index_for_chunks(
    chunks: &[ChunkPos],
    layout: RenderLayout,
    tile_chunk_index: &TileChunkIndex,
) -> TileChunkIndex {
    let Ok(chunks_per_tile) = i32::try_from(layout.chunks_per_tile) else {
        return BTreeMap::new();
    };
    let chunks_per_tile = chunks_per_tile.max(1);
    chunks
        .iter()
        .filter_map(|chunk| {
            let coord = (
                chunk.x.div_euclid(chunks_per_tile),
                chunk.z.div_euclid(chunks_per_tile),
            );
            tile_chunk_index
                .get(&coord)
                .map(Arc::clone)
                .map(|indexed| (coord, indexed))
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn copy_chunk_preview_image_from_tile(
    source: ChunkPos,
    tile_coord: (i32, i32),
    chunks_per_tile: i32,
    pixels: &[u8],
    pixel_format: TilePixelFormat,
    tile_width: u32,
    tile_height: u32,
) -> Option<CopiedChunkPreviewImage> {
    if chunks_per_tile <= 0 {
        return None;
    }
    let expected_tile_x = source.x.div_euclid(chunks_per_tile);
    let expected_tile_z = source.z.div_euclid(chunks_per_tile);
    if tile_coord != (expected_tile_x, expected_tile_z) {
        return None;
    }

    let chunks_per_tile_u32 = u32::try_from(chunks_per_tile).ok()?;
    let chunk_width = tile_width.checked_div(chunks_per_tile_u32)?.max(1);
    let chunk_height = tile_height.checked_div(chunks_per_tile_u32)?.max(1);
    let local_chunk_x = u32::try_from(source.x.rem_euclid(chunks_per_tile)).ok()?;
    let local_chunk_z = u32::try_from(source.z.rem_euclid(chunks_per_tile)).ok()?;
    let source_left = local_chunk_x.checked_mul(chunk_width)?;
    let source_top = local_chunk_z.checked_mul(chunk_height)?;
    if source_left.checked_add(chunk_width)? > tile_width
        || source_top.checked_add(chunk_height)? > tile_height
    {
        return None;
    }
    let tile_width_usize = usize::try_from(tile_width).ok()?;
    let expected_len = usize::try_from(tile_width)
        .ok()
        .and_then(|width| {
            usize::try_from(tile_height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixel_count| pixel_count.checked_mul(4))?;
    if pixels.len() < expected_len {
        return None;
    }
    let chunk_len = usize::try_from(chunk_width)
        .ok()
        .and_then(|width| {
            usize::try_from(chunk_height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixel_count| pixel_count.checked_mul(4))?;
    let mut output = vec![0_u8; chunk_len];
    let output_width = usize::try_from(chunk_width).ok()?;
    for y in 0..chunk_height {
        for x in 0..chunk_width {
            let source_index = usize::try_from(source_top.checked_add(y)?)
                .ok()?
                .checked_mul(tile_width_usize)?
                .checked_add(usize::try_from(source_left.checked_add(x)?).ok()?)?
                .checked_mul(4)?;
            let target_index = usize::try_from(y)
                .ok()?
                .checked_mul(output_width)?
                .checked_add(usize::try_from(x).ok()?)?
                .checked_mul(4)?;
            let rgba = preview_source_pixel_to_rgba(pixel_format, &pixels[source_index..])?;
            output[target_index..target_index + 4].copy_from_slice(&rgba);
        }
    }
    let image = render_image_from_rgba_pixels(chunk_width, chunk_height, output)?;
    Some(CopiedChunkPreviewImage {
        chunk: source,
        image,
        width: chunk_width,
        height: chunk_height,
    })
}

fn transformed_preview_pixel(
    source_x: u32,
    source_y: u32,
    width: u32,
    height: u32,
    transform: PasteTransform,
) -> (u32, u32) {
    let source_x = if transform.mirror_x {
        width.saturating_sub(1).saturating_sub(source_x)
    } else {
        source_x
    };
    let source_y = if transform.mirror_z {
        height.saturating_sub(1).saturating_sub(source_y)
    } else {
        source_y
    };
    match transform.rotation {
        PasteRotation::NoRotation => (source_x, source_y),
        PasteRotation::Clockwise90 => (height.saturating_sub(1).saturating_sub(source_y), source_x),
        PasteRotation::Rotate180 => (
            width.saturating_sub(1).saturating_sub(source_x),
            height.saturating_sub(1).saturating_sub(source_y),
        ),
        PasteRotation::CounterClockwise90 => {
            (source_y, width.saturating_sub(1).saturating_sub(source_x))
        }
    }
}

fn preview_source_pixel_to_rgba(pixel_format: TilePixelFormat, pixel: &[u8]) -> Option<[u8; 4]> {
    let red = *pixel.first()?;
    let green = *pixel.get(1)?;
    let blue = *pixel.get(2)?;
    let alpha = *pixel.get(3)?;
    Some(match pixel_format {
        TilePixelFormat::Rgba8 => [red, green, blue, alpha],
        TilePixelFormat::Bgra8 => [blue, green, red, alpha],
    })
}

#[allow(clippy::too_many_arguments)]
fn build_chunk_image_export(
    world_path: PathBuf,
    render_backend: RenderBackend,
    render_gpu_backend: RenderGpuBackend,
    mode: RenderMode,
    dimension: Dimension,
    layout: RenderLayout,
    cpu_budget: RenderCpuBudget,
    tile_chunk_index: TileChunkIndex,
    canvas_preview_images: BTreeMap<ChunkPos, CopiedChunkPreviewImage>,
    chunks: Vec<ChunkPos>,
    cancel: Option<&CancelFlag>,
    mut progress: impl FnMut(ChunkTransferProgress),
) -> Result<ChunkImageExport, String> {
    if chunks.is_empty() {
        return Err(t!("MapViewer.image.no_export_image").to_string());
    }
    if cancel.is_some_and(CancelFlag::is_cancelled) {
        return Err(MAP_OPERATION_CANCELLED_MESSAGE.to_string());
    }
    let source_anchor = chunks[0];
    let chunk_count = chunks.len();
    progress(ChunkTransferProgress {
        phase: TransferPhase::READ_CHUNKS,
        completed: 0,
        total: chunk_count,
    });
    let world = World::open(&world_path, bedrock_world::OpenOptions::default())
        .map_err(|error| error.to_string())?;
    let editor = WorldEditor::from_world(world);
    let copied_chunk = copy_chunks(&editor, source_anchor, chunks, cancel, |copy_progress| {
        progress(copy_progress);
    })
    .map_err(|error| error.to_string())?;
    drop(editor);
    if cancel.is_some_and(CancelFlag::is_cancelled) {
        return Err(MAP_OPERATION_CANCELLED_MESSAGE.to_string());
    }
    progress(ChunkTransferProgress {
        phase: TransferPhase::GENERATE_IMAGE,
        completed: 0,
        total: chunk_count,
    });
    let mut preview_images = render_copy_previews(
        world_path,
        render_backend,
        render_gpu_backend,
        mode,
        dimension,
        layout,
        cpu_budget,
        tile_chunk_index,
        &copied_chunk,
        cancel,
    )?;
    for (chunk, image) in canvas_preview_images {
        preview_images.entry(chunk).or_insert(image);
    }
    if cancel.is_some_and(CancelFlag::is_cancelled) {
        return Err(MAP_OPERATION_CANCELLED_MESSAGE.to_string());
    }
    progress(ChunkTransferProgress {
        phase: TransferPhase::ENCODE_IMAGE,
        completed: chunk_count,
        total: chunk_count,
    });
    chunk_image_export_from_copied_images("chunk-image", &preview_images)
        .ok_or_else(|| t!("MapViewer.image.image_generation_failed").to_string())
}

pub(super) struct ChunkImageExport {
    file_name: String,
    chunks: Vec<ChunkImageExportChunk>,
    chunk_count: usize,
}

pub(super) struct ChunkImageExportChunk {
    pub(super) chunk: ChunkPos,
    pub(super) pixels: Vec<u8>,
    pub(super) width: u32,
    pub(super) height: u32,
}

fn chunk_image_export_from_paste_preview(
    prefix: &str,
    images: &[PastePreviewImage],
) -> Option<ChunkImageExport> {
    let chunks = images
        .iter()
        .filter_map(|image| {
            let pixels = image.image.as_bytes(0)?;
            Some(ChunkImageExportChunk {
                chunk: image.target,
                pixels: pixels.to_vec(),
                width: image.width,
                height: image.height,
            })
        })
        .collect::<Vec<_>>();
    chunk_image_export_from_chunks(prefix, chunks)
}

fn render_image_from_rgba_pixels(
    width: u32,
    height: u32,
    pixels: Vec<u8>,
) -> Option<Arc<RenderImage>> {
    RenderImage::from_raw_pixels(width, height, ImagePixelFormat::Rgba8, pixels)
        .ok()
        .map(Arc::new)
}

fn chunk_image_export_from_copied_images(
    prefix: &str,
    images: &BTreeMap<ChunkPos, CopiedChunkPreviewImage>,
) -> Option<ChunkImageExport> {
    let chunks = images
        .values()
        .filter_map(|image| {
            let pixels = image.image.as_bytes(0)?;
            Some(ChunkImageExportChunk {
                chunk: image.chunk,
                pixels: pixels.to_vec(),
                width: image.width,
                height: image.height,
            })
        })
        .collect::<Vec<_>>();
    chunk_image_export_from_chunks(prefix, chunks)
}

pub(super) fn chunk_image_export_from_chunks(
    prefix: &str,
    chunks: Vec<ChunkImageExportChunk>,
) -> Option<ChunkImageExport> {
    if chunks.is_empty() {
        return None;
    }
    let min_x = chunks.iter().map(|chunk| chunk.chunk.x).min()?;
    let min_z = chunks.iter().map(|chunk| chunk.chunk.z).min()?;
    let max_x = chunks.iter().map(|chunk| chunk.chunk.x).max()?;
    let max_z = chunks.iter().map(|chunk| chunk.chunk.z).max()?;
    let file_name = format!("{prefix}-{min_x}-{min_z}-{max_x}-{max_z}.png");
    let chunk_count = chunks.len();
    Some(ChunkImageExport {
        file_name,
        chunks,
        chunk_count,
    })
}

fn export_file_name_for_chunks(prefix: &str, chunks: &[ChunkPos]) -> String {
    let Some(min_x) = chunks.iter().map(|chunk| chunk.x).min() else {
        return format!("{prefix}.png");
    };
    let min_z = chunks.iter().map(|chunk| chunk.z).min().unwrap_or(0);
    let max_x = chunks.iter().map(|chunk| chunk.x).max().unwrap_or(min_x);
    let max_z = chunks.iter().map(|chunk| chunk.z).max().unwrap_or(min_z);
    format!("{prefix}-{min_x}-{min_z}-{max_x}-{max_z}.png")
}

pub(super) fn encode_chunk_image_export_png(export: &ChunkImageExport) -> Result<Vec<u8>, String> {
    let min_x = export
        .chunks
        .iter()
        .map(|chunk| chunk.chunk.x)
        .min()
        .ok_or_else(|| t!("MapViewer.image.no_export_image").to_string())?;
    let min_z = export
        .chunks
        .iter()
        .map(|chunk| chunk.chunk.z)
        .min()
        .ok_or_else(|| t!("MapViewer.image.no_export_image").to_string())?;
    let max_x = export
        .chunks
        .iter()
        .map(|chunk| chunk.chunk.x)
        .max()
        .ok_or_else(|| t!("MapViewer.image.no_export_image").to_string())?;
    let max_z = export
        .chunks
        .iter()
        .map(|chunk| chunk.chunk.z)
        .max()
        .ok_or_else(|| t!("MapViewer.image.no_export_image").to_string())?;
    let chunk_width = export
        .chunks
        .iter()
        .map(|chunk| chunk.width)
        .max()
        .ok_or_else(|| t!("MapViewer.image.image_width_invalid").to_string())?;
    let chunk_height = export
        .chunks
        .iter()
        .map(|chunk| chunk.height)
        .max()
        .ok_or_else(|| t!("MapViewer.image.image_height_invalid").to_string())?;
    if chunk_width == 0 || chunk_height == 0 {
        return Err(t!("MapViewer.image.image_size_invalid").to_string());
    }
    let grid_width = u32::try_from(max_x.saturating_sub(min_x).saturating_add(1))
        .map_err(|_| t!("MapViewer.image.image_range_too_large").to_string())?;
    let grid_height = u32::try_from(max_z.saturating_sub(min_z).saturating_add(1))
        .map_err(|_| t!("MapViewer.image.image_range_too_large").to_string())?;
    let width = grid_width
        .checked_mul(chunk_width)
        .ok_or_else(|| t!("MapViewer.image.image_width_too_large").to_string())?;
    let height = grid_height
        .checked_mul(chunk_height)
        .ok_or_else(|| t!("MapViewer.image.image_height_too_large").to_string())?;
    let mut output = gpui::image::RgbaImage::new(width, height);
    for chunk in &export.chunks {
        blit_export_chunk(&mut output, chunk, min_x, min_z, chunk_width, chunk_height)?;
    }
    let mut encoded = Cursor::new(Vec::new());
    output
        .write_to(&mut encoded, gpui::image::ImageFormat::Png)
        .map_err(|error| {
            t!("MapViewer.image.encode_failed", error = error.to_string()).to_string()
        })?;
    Ok(encoded.into_inner())
}

fn blit_export_chunk(
    output: &mut gpui::image::RgbaImage,
    chunk: &ChunkImageExportChunk,
    min_x: i32,
    min_z: i32,
    chunk_width: u32,
    chunk_height: u32,
) -> Result<(), String> {
    let expected_len = usize::try_from(chunk.width)
        .ok()
        .and_then(|width| {
            usize::try_from(chunk.height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixel_count| pixel_count.checked_mul(4))
        .ok_or_else(|| t!("MapViewer.image.image_pixel_size_too_large").to_string())?;
    if chunk.pixels.len() < expected_len {
        return Err(t!("MapViewer.image.image_pixel_data_incomplete").to_string());
    }
    let origin_x = u32::try_from(chunk.chunk.x.saturating_sub(min_x))
        .map_err(|_| t!("MapViewer.image.image_x_offset_invalid").to_string())?
        .checked_mul(chunk_width)
        .ok_or_else(|| t!("MapViewer.image.image_x_offset_too_large").to_string())?;
    let origin_y = u32::try_from(chunk.chunk.z.saturating_sub(min_z))
        .map_err(|_| t!("MapViewer.image.image_z_offset_invalid").to_string())?
        .checked_mul(chunk_height)
        .ok_or_else(|| t!("MapViewer.image.image_z_offset_too_large").to_string())?;
    let source_width = usize::try_from(chunk.width)
        .map_err(|_| t!("MapViewer.image.image_width_invalid").to_string())?;
    for y in 0..chunk.height {
        for x in 0..chunk.width {
            let source_index = usize::try_from(y)
                .ok()
                .and_then(|row| row.checked_mul(source_width))
                .and_then(|row| row.checked_add(usize::try_from(x).ok()?))
                .and_then(|index| index.checked_mul(4))
                .ok_or_else(|| t!("MapViewer.image.image_pixel_index_too_large").to_string())?;
            let pixel = gpui::image::Rgba([
                chunk.pixels[source_index],
                chunk.pixels[source_index + 1],
                chunk.pixels[source_index + 2],
                chunk.pixels[source_index + 3],
            ]);
            output.put_pixel(origin_x + x, origin_y + y, pixel);
        }
    }
    Ok(())
}
