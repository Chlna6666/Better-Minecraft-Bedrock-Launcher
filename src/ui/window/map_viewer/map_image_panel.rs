use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

use crate::core::minecraft::map::image::{MapImageFit, MapResample};

use super::model::View;
use super::players::PlayerRecordHealth;
use super::prelude::*;
use super::tile_state::TilePriority;
use crate::core::minecraft::map::generator::image_to_map::{self, MapPreviewOptions};
use crate::ui::components::slider::Slider;

mod actions;
mod bundle;
mod comparison;
mod container_candidates;
mod controls;
mod placement;
mod players;
mod render;
mod target;

pub(super) struct MapImagePanelState {
    pub(super) source: Option<PathBuf>,
    /// User-selected external map bundle, pending explicit target confirmation.
    pub(super) pending_bundle: Option<PathBuf>,
    pub(super) options: MapPreviewOptions,
    task_id: Option<String>,
    preview_options: Option<MapPreviewOptions>,
    export_task_id: Option<String>,
    install_task_id: Option<String>,
    install_refresh: Option<MapImageInstallRefresh>,
    install_committed: Arc<std::sync::atomic::AtomicBool>,
    pub(super) install_destination: MapImageInstallDestination,
    selected_player: PlayerId,
    selected_block: Option<(ChunkPos, BlockPos)>,
    /// Explicit, stationary anchor for a new frame grid; never silently follows viewport panning.
    frame_anchor: Option<(i32, i32)>,
    frame_anchor_dimension: Option<Dimension>,
    pub(super) picking_frame_center: bool,
    pub(super) frame_drag_position: Option<Point<Pixels>>,
    pub(super) frame_auto_pan: Option<super::model::PastePreviewAutoPan>,
    tools_expanded: bool,
    /// Completed read-only check is bound to one exact world/grid/preview generation.
    frame_check_key: Option<String>,
    frame_check_task_id: Option<String>,
    pub(super) player_search: Entity<InputState>,
    /// Filter for loaded block-entity positions in the current visible overlay.
    pub(super) container_search: Entity<InputState>,
    player_scroll: UniformListScrollHandle,
    frame_support: &'static str,
    preview: Option<Arc<RenderImage>>,
    /// Actual translucent map pixels for world-space placement (without checkerboard or seams).
    placement_preview: Option<Arc<RenderImage>>,
    show_placement_inspector: bool,
    preview_done: u32,
    grid_estimated: bool,
    preview_note: Option<String>,
    /// Final localized summary was already applied for this preview generation.
    preview_finalized: bool,
}

impl MapImagePanelState {
    /// Preview task identifier used to match task snapshots without exposing mutable state.
    pub(super) fn task_id(&self) -> Option<&str> {
        self.task_id.as_deref()
    }

    pub(super) fn new(window: &mut Window, cx: &mut Context<View>) -> Self {
        let player_search = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_placeholder(t!("MapViewer.imagegen.panel.search_player_placeholder"), cx);
            input
        });
        let container_search = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_placeholder(
                t!("MapViewer.imagegen.panel.search_container_placeholder"),
                cx,
            );
            input
        });
        Self {
            source: None,
            pending_bundle: None,
            options: MapPreviewOptions {
                auto_fit: true,
                ..MapPreviewOptions::default()
            },
            task_id: None,
            preview_options: None,
            export_task_id: None,
            install_task_id: None,
            install_refresh: None,
            install_committed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            install_destination: MapImageInstallDestination::NewUpFrame,
            selected_player: PlayerId::Local,
            selected_block: None,
            frame_anchor: None,
            frame_anchor_dimension: None,
            picking_frame_center: false,
            frame_drag_position: None,
            frame_auto_pan: None,
            tools_expanded: false,
            frame_check_key: None,
            frame_check_task_id: None,
            player_search,
            container_search,
            player_scroll: UniformListScrollHandle::new(),
            frame_support: "minecraft:stone",
            preview: None,
            placement_preview: None,
            show_placement_inspector: false,
            preview_done: 0,
            grid_estimated: false,
            preview_note: None,
            preview_finalized: false,
        }
    }
}

pub(super) enum MapImageInstallRefresh {
    Player(PlayerId),
    Chunks(Arc<std::sync::Mutex<BTreeSet<ChunkPos>>>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MapImageInstallDestination {
    Player,
    SelectedBlock,
    NewUpFrame,
}

#[derive(Clone, Copy)]
pub(super) enum GridAxis {
    Columns,
    Rows,
}

impl View {
    pub(super) fn installing_to_player(&self) -> bool {
        self.map_image.install_destination == MapImageInstallDestination::Player
    }

    /// World write is possible only after the conversion Task has completed and
    /// its pixels have been accepted into the active preview. An old or partial
    /// preview must not enable the placement action.
    pub(super) fn map_frame_preflight_key(&self) -> Option<String> {
        let (x, z) = self.map_frame_confirmed_center()?;
        Some(format!(
            "{}:{}:{}:{}:{}:{}:{}:{}:{}",
            self.dimension.id(),
            x,
            self.y_layer,
            z,
            self.map_image.options.columns,
            self.map_image.options.rows,
            self.map_image.frame_support,
            self.map_image.task_id.as_deref().unwrap_or_default(),
            self.professional.map_info_invalidation_generation,
        ))
    }

    pub(super) fn map_frame_preflight_snapshot(&self) -> Option<&TaskSnapshot> {
        let key = self.map_frame_preflight_key()?;
        if self.map_image.frame_check_key.as_deref() != Some(key.as_str()) {
            return None;
        }
        let task_id = self.map_image.frame_check_task_id.as_deref()?;
        self.task_snapshots
            .get(task_id)
            .map(|snapshot| snapshot.as_ref())
    }

    pub(super) fn map_frame_preflight_passed(&self) -> bool {
        self.map_frame_preflight_snapshot()
            .is_some_and(|snapshot| snapshot.status.as_ref() == "completed")
    }

    pub(super) fn frame_placement_ready(&self) -> bool {
        self.map_image.install_destination == MapImageInstallDestination::NewUpFrame
            && self.map_frame_confirmed_center().is_some()
            && !self.map_image.picking_frame_center
            && self.map_image.frame_drag_position.is_none()
            && self.map_image.pending_bundle.is_none()
            && self.map_image.source.is_some()
            && self.map_image.placement_preview.is_some()
            && !self.map_image_operation_busy()
            && !self.map_write_busy()
            && self.map_frame_preflight_passed()
            && self.map_image.task_id.as_deref().is_some_and(|id| {
                self.task_snapshots
                    .get(id)
                    .is_some_and(|task| task.status.as_ref() == "completed")
            })
    }

    pub(super) fn placement_inspector_visible(&self) -> bool {
        self.map_image.show_placement_inspector
    }

    pub(super) fn toggle_placement_inspector(&mut self, cx: &mut Context<Self>) {
        self.map_image.show_placement_inspector = !self.map_image.show_placement_inspector;
        cx.notify();
    }

    pub(super) fn workflow_status_label(&self) -> String {
        if self.map_image.pending_bundle.is_some() {
            t!("MapViewer.imagegen.panel.status_pending_bundle").to_string()
        } else if self.map_image.source.is_none() {
            t!("MapViewer.imagegen.panel.status_waiting_source").to_string()
        } else if self.map_image_busy() {
            t!("MapViewer.imagegen.panel.status_generating_pixels").to_string()
        } else if self.map_image.preview.is_some() && self.map_image.placement_preview.is_some() {
            t!(
                "MapViewer.imagegen.panel.status_preview_ready",
                columns = self.map_image.options.columns,
                rows = self.map_image.options.rows,
            )
            .to_string()
        } else {
            t!("MapViewer.imagegen.panel.status_preview_incomplete").to_string()
        }
    }

    fn set_map_install_destination(
        &mut self,
        destination: MapImageInstallDestination,
        cx: &mut Context<Self>,
    ) {
        if self.map_image_operation_busy() {
            return;
        }
        self.map_image.picking_frame_center = false;
        self.map_image.install_destination = destination;
        // Picking a destination always opens the matching review workspace.
        self.set_import_workspace_mode(super::state::ImportWorkspaceMode::Placement, cx);
        cx.notify();
    }

    pub(super) fn map_frame_confirmed_center(&self) -> Option<(i32, i32)> {
        (self.map_image.frame_anchor_dimension == Some(self.dimension))
            .then_some(self.map_image.frame_anchor)
            .flatten()
    }

    pub(super) fn begin_map_frame_center_pick(&mut self, cx: &mut Context<Self>) {
        if self.map_image_operation_busy() {
            return;
        }
        self.map_image.picking_frame_center = true;
        self.context_menu = None;
        self.set_import_workspace_mode(super::state::ImportWorkspaceMode::Placement, cx);
        self.status = t!("MapViewer.imagegen.panel.pick_center_hint");
        cx.notify();
    }

    pub(super) fn cancel_map_frame_center_pick(&mut self, cx: &mut Context<Self>) {
        self.map_image.picking_frame_center = false;
        cx.notify();
    }

    /// Explicit placement operation; moving or zooming the world viewport has no write side effect.
    fn center_map_frame_anchor(&mut self, cx: &mut Context<Self>) {
        if self.world3d.import_controls_3d {
            // Do not use the hidden 2D viewport center as a world coordinate.
            self.begin_map_frame_center_pick(cx);
            return;
        }
        let position = self.viewport.center_block(self.active_layout);
        self.set_map_frame_anchor(position, cx);
    }

    /// Single source of truth for the overlay, target label and eventual world write.
    pub(super) fn set_map_frame_anchor(&mut self, position: (i32, i32), cx: &mut Context<Self>) {
        if self.map_image_operation_busy() {
            return;
        }
        self.map_image.frame_anchor = Some(position);
        self.map_image.frame_anchor_dimension = Some(self.dimension);
        self.map_image.picking_frame_center = false;
        self.status = t!(
            "MapViewer.imagegen.panel.frame_center_set",
            x = position.0,
            z = position.1,
        );
        let colors = self.theme_colors(cx);
        self.sync_canvas_snapshot(colors, cx);
        cx.notify();
    }

    fn set_map_frame_support(&mut self, name: &'static str, cx: &mut Context<Self>) {
        if self.map_image_operation_busy() {
            return;
        }
        self.map_image.frame_support = name;
        cx.notify();
    }

    fn set_map_image_player(&mut self, player: PlayerId, cx: &mut Context<Self>) {
        if self.map_image_operation_busy() {
            return;
        }
        self.map_image.selected_player = player;
        cx.notify();
    }

    pub(super) fn map_frame_grid_preview(&self) -> Option<super::model::MapFrameGridPreview> {
        if !self.ui_state.right_panel_open
            || self.ui_state.active_right_panel != MapViewerRightPanel::MapImage
            || self.ui_state.import_workspace_mode != super::state::ImportWorkspaceMode::Placement
        {
            return None;
        }
        match self.map_image.install_destination {
            MapImageInstallDestination::Player => None,
            MapImageInstallDestination::SelectedBlock => {
                let (chunk, block) = self.map_image.selected_block?;
                if chunk.dimension != self.dimension {
                    return None;
                }
                Some(super::model::MapFrameGridPreview {
                    controls: None,
                    min_block_x: block.x,
                    min_block_z: block.z,
                    columns: 1,
                    rows: 1,
                    image: None,
                })
            }
            MapImageInstallDestination::NewUpFrame => {
                // An external NBT bundle has not been decoded for pixel preview.
                // Never project a previous image conversion as though it were the NBT payload.
                if self.map_image.source.is_none() || self.map_image.pending_bundle.is_some() {
                    return None;
                }
                let (center_x, center_z) = self.map_frame_confirmed_center()?;
                Some(super::model::MapFrameGridPreview {
                    controls: (!self.map_image_operation_busy() && !self.map_image_busy()).then(
                        || super::model::MapFrameControls {
                            transform: self.map_frame_transform(),
                            tools_expanded: self.map_image.tools_expanded,
                        },
                    ),
                    min_block_x: center_x
                        .saturating_sub((self.map_image.options.columns / 2) as i32),
                    min_block_z: center_z.saturating_sub((self.map_image.options.rows / 2) as i32),
                    columns: self.map_image.options.columns,
                    rows: self.map_image.options.rows,
                    image: self.map_image.placement_preview.clone(),
                })
            }
        }
    }

    pub(super) fn accept_install_snapshot(
        &mut self,
        snapshot: &TaskSnapshot,
        cx: &mut Context<Self>,
    ) {
        if self.map_image.install_task_id.as_deref() != Some(snapshot.id.as_ref())
            || !snapshot.is_terminal()
        {
            return;
        }
        if let Some(target) = self.map_image.install_refresh.take() {
            // History finalization can fail after the world commit has succeeded.
            // Only preflight/commit failures leave the placement active for retry.
            let committed = snapshot.status.as_ref() == "completed"
                || self
                    .map_image
                    .install_committed
                    .load(std::sync::atomic::Ordering::Acquire);
            if !committed {
                if snapshot.status.as_ref() == "error" {
                    let reason = snapshot
                        .message
                        .as_deref()
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            t!("MapViewer.imagegen.panel.unknown_write_error").to_string()
                        });
                    let reason = reason
                        .strip_prefix("validation failed: ")
                        .unwrap_or(&reason);
                    self.status = t!(
                        "MapViewer.imagegen.panel.write_not_executed",
                        reason = reason
                    );
                    toast::error(
                        cx,
                        t!(
                            "MapViewer.imagegen.panel.write_failed_toast",
                            reason = reason
                        ),
                    );
                }
                return;
            }
            if snapshot.status.as_ref() == "error" {
                let reason = snapshot
                    .message
                    .as_deref()
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        t!("MapViewer.imagegen.panel.undo_history_save_failed").to_string()
                    });
                self.status = SharedString::from(reason.clone());
                toast::error(cx, SharedString::from(reason));
            }
            if self.map_image.install_destination == MapImageInstallDestination::NewUpFrame {
                self.clear_map_frame_placement(cx);
            }
            match target {
                MapImageInstallRefresh::Player(player) => self.load_player_detail(player, cx),
                MapImageInstallRefresh::Chunks(chunks) => match chunks.lock() {
                    Ok(chunks) if !chunks.is_empty() => {
                        let invalidation = EditInvalidation::chunks(chunks.clone()).with_metadata();
                        self.apply_map_edit_invalidation(
                            &invalidation,
                            TilePriority::EditRefresh,
                            false,
                            cx,
                        );
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::error!(%error, "map import refresh scope is unavailable");
                    }
                },
            }
            self.refresh_history(cx);
        }
    }

    pub(super) fn release_map_image_preview(&mut self) {
        self.map_image.frame_drag_position = None;
        self.map_image.frame_auto_pan = None;
        if let Some(task_id) = self.map_image.task_id.take() {
            task_manager::cancel_task(&task_id);
            image_to_map::release_preview(&task_id);
        }
        self.map_image.preview = None;
        self.map_image.placement_preview = None;
        self.map_image.preview_options = None;
        self.map_image.preview_done = 0;
        self.map_image.grid_estimated = false;
        self.map_image.preview_note = None;
        self.map_image.preview_finalized = false;
    }

    pub(super) fn accept_image_snapshot(&mut self, snapshot: &TaskSnapshot) {
        if self.map_image.task_id.as_deref() != Some(snapshot.id.as_ref()) {
            return;
        }
        if snapshot.status.as_ref() != "completed" {
            if let Some(frame) = image_to_map::get_preview_frame(snapshot.id.as_ref()) {
                self.map_image.options.columns = frame.columns;
                self.map_image.options.rows = frame.rows;
                if frame.done == 0 {
                    self.map_image.grid_estimated = true;
                    self.map_image.preview_note = Some(
                        t!(
                            "MapViewer.imagegen.panel.preview_estimate",
                            source_width = frame.source_width,
                            source_height = frame.source_height,
                            columns = frame.columns,
                            rows = frame.rows,
                            tile_count = frame.columns * frame.rows,
                            crop_x = frame.crop.x,
                            crop_y = frame.crop.y,
                            crop_width = frame.crop.width,
                            crop_height = frame.crop.height,
                        )
                        .to_string(),
                    );
                } else if frame.done > self.map_image.preview_done {
                    if let Ok(image) = RenderImage::from_raw_pixels(
                        frame.width,
                        frame.height,
                        ImagePixelFormat::Rgba8,
                        frame.rgba.clone(),
                    ) {
                        self.map_image.preview = Some(Arc::new(image));
                        self.map_image.preview_done = frame.done;
                        self.map_image.grid_estimated = false;
                        let total = snapshot.total.unwrap_or_else(|| {
                            u64::from(self.map_image.options.columns * self.map_image.options.rows)
                        });
                        self.map_image.preview_note = Some(
                            t!(
                                "MapViewer.imagegen.panel.preview_merging",
                                done = frame.done,
                                total = total,
                            )
                            .to_string(),
                        );
                    }
                }
            }
            return;
        }
        if self.map_image.preview_finalized {
            return;
        }
        let Some(result) = image_to_map::get_preview(snapshot.id.as_ref()) else {
            self.map_image.preview_note =
                Some(t!("MapViewer.imagegen.panel.preview_expired").to_string());
            return;
        };
        // Create the actual world overlay once on task completion, not during canvas paint.
        // The UI comparison image deliberately contains visual seams and is kept separate.
        match RenderImage::from_raw_pixels(
            result.placement_width,
            result.placement_height,
            ImagePixelFormat::Rgba8,
            result.placement_rgba.clone(),
        ) {
            Ok(image) => self.map_image.placement_preview = Some(Arc::new(image)),
            Err(error) => {
                self.map_image.placement_preview = None;
                tracing::warn!(%error, "map placement image creation failed");
            }
        }
        match RenderImage::from_raw_pixels(
            result.preview_width,
            result.preview_height,
            ImagePixelFormat::Rgba8,
            result.preview_rgba.clone(),
        ) {
            Ok(image) => {
                self.map_image.options.columns = result.columns;
                self.map_image.options.rows = result.rows;
                self.map_image.preview = Some(Arc::new(image));
                self.map_image.preview_done = result.tiles.len() as u32;
                self.map_image.grid_estimated = false;
                let crop_scope = if self.map_image.options.fit == MapImageFit::Contain
                    && self.map_image.options.trim_transparent_edges
                {
                    t!("MapViewer.imagegen.panel.crop_scope_trimmed")
                } else {
                    t!("MapViewer.imagegen.panel.crop_scope_original")
                };
                self.map_image.preview_note = Some(
                    t!(
                        "MapViewer.imagegen.panel.preview_summary",
                        source_width = result.source_width,
                        source_height = result.source_height,
                        crop_scope = crop_scope,
                        crop_x = result.crop.x,
                        crop_y = result.crop.y,
                        crop_width = result.crop.width,
                        crop_height = result.crop.height,
                        columns = result.columns,
                        rows = result.rows,
                        output_width = result.columns * 128,
                        output_height = result.rows * 128,
                    )
                    .to_string(),
                );
                self.map_image.preview_finalized = true;
            }
            Err(error) => {
                self.map_image.preview_note = Some(
                    t!(
                        "MapViewer.imagegen.panel.preview_image_failed",
                        error = error
                    )
                    .to_string(),
                );
            }
        }
    }

    fn map_image_busy(&self) -> bool {
        self.map_image.task_id.as_ref().is_some_and(|id| {
            self.task_snapshots
                .get(id.as_str())
                .is_some_and(|snapshot| !snapshot.is_terminal())
        })
    }

    pub(super) fn map_image_operation_busy(&self) -> bool {
        self.map_write_busy()
            || [
                &self.map_image.export_task_id,
                &self.map_image.install_task_id,
            ]
            .into_iter()
            .flatten()
            .any(|id| {
                self.task_snapshots
                    .get(id.as_str())
                    .is_some_and(|snapshot| !snapshot.is_terminal())
            })
    }

    pub(super) fn map_bundle_write_busy(&self) -> bool {
        self.map_image.install_task_id.as_deref().is_some_and(|id| {
            self.task_snapshots
                .get(id)
                .is_none_or(|snapshot| !snapshot.is_terminal())
        })
    }

    pub(super) fn map_image_task_snapshot(&self) -> Option<&Arc<TaskSnapshot>> {
        [
            self.map_image.task_id.as_deref(),
            self.map_image.export_task_id.as_deref(),
            self.map_image.install_task_id.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter_map(|id| self.task_snapshots.get(id))
        .max_by_key(|task| {
            (
                !task.is_terminal(),
                task.started_at_unix,
                task.last_update_unix,
            )
        })
    }

    pub(super) fn choose_map_source(&mut self, cx: &mut Context<Self>) {
        if self.map_image_operation_busy() {
            return;
        }
        if let Some(path) = pick_file_path(
            None,
            t!("MapViewer.imagegen.panel.choose_source_filter").as_ref(),
            &["png", "jpg", "jpeg", "tga", "webp"],
        ) {
            self.set_map_image_source(PathBuf::from(path), cx);
        }
    }

    /// Shared by the picker and external drop. Never writes to the world.
    pub(super) fn set_map_image_source(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.map_image_operation_busy() {
            return;
        }
        self.map_image.source = Some(path);
        // Both picker and external drop return to the conversion inspector.
        self.set_import_workspace_mode(super::state::ImportWorkspaceMode::Preview, cx);
        self.map_image.pending_bundle = None;
        self.map_image.preview_options = None;
        self.map_image.options.auto_fit = true;
        self.start_map_preview(cx);
    }

    pub(super) fn sync_map_grid_numeric_fields(&self, cx: &mut Context<Self>) {
        self.num_map_columns
            .sync(self.map_image.options.columns, cx);
        self.num_map_rows.sync(self.map_image.options.rows, cx);
    }

    /// Task completion is informative, not an explicit user edit. Preserve typed values
    /// until Enter/blur commits them; leave preset/slider synchronization authoritative.
    pub(super) fn sync_grid_fields_if_pristine(&self, cx: &mut Context<Self>) {
        self.num_map_columns
            .sync_if_pristine(self.map_image.options.columns, cx);
        self.num_map_rows
            .sync_if_pristine(self.map_image.options.rows, cx);
    }

    pub(super) fn set_grid_size(&mut self, axis: GridAxis, value: u32, cx: &mut Context<Self>) {
        if self.map_image_operation_busy() {
            return;
        }
        let other = match axis {
            GridAxis::Columns => self.map_image.options.rows,
            GridAxis::Rows => self.map_image.options.columns,
        };
        let max = (1024 / other.max(1)).min(64);
        let target = match axis {
            GridAxis::Columns => &mut self.map_image.options.columns,
            GridAxis::Rows => &mut self.map_image.options.rows,
        };
        *target = value.clamp(1, max);
        self.map_image.options.auto_fit = false;
        self.sync_map_grid_numeric_fields(cx);
        self.start_map_preview(cx);
    }

    fn set_grid_size_from_slider(&mut self, axis: GridAxis, value: u32, cx: &mut Context<Self>) {
        if self.map_image_operation_busy() {
            return;
        }
        let other = match axis {
            GridAxis::Columns => self.map_image.options.rows,
            GridAxis::Rows => self.map_image.options.columns,
        };
        let max = (1024 / other.max(1)).min(64);
        let target = match axis {
            GridAxis::Columns => &mut self.map_image.options.columns,
            GridAxis::Rows => &mut self.map_image.options.rows,
        };
        let value = value.clamp(1, max);
        if *target != value || self.map_image.options.auto_fit {
            *target = value;
            self.map_image.options.auto_fit = false;
            self.sync_map_grid_numeric_fields(cx);
            self.release_map_image_preview();
            cx.notify();
        }
    }

    fn enable_grid_auto_fit(&mut self, cx: &mut Context<Self>) {
        if self.map_image_operation_busy() {
            return;
        }
        if !self.map_image.options.auto_fit {
            self.map_image.options.auto_fit = true;
            self.start_map_preview(cx);
        }
    }

    pub(super) fn ensure_map_image_preview(&mut self, cx: &mut Context<Self>) {
        if self.map_image.source.is_some() && self.map_image.task_id.is_none() {
            self.start_map_preview(cx);
        }
    }

    fn start_map_preview(&mut self, cx: &mut Context<Self>) {
        if self.map_image_operation_busy() {
            return;
        }
        let Some(source) = self.map_image.source.clone() else {
            self.status = t!("MapViewer.imagegen.panel.source_required");
            cx.notify();
            return;
        };
        let mut options = self.map_image.options;
        if options.auto_fit {
            options.columns = 1;
            options.rows = 1;
        }
        if self.map_image.preview_options == Some(options)
            && self
                .map_image
                .task_id
                .as_deref()
                .and_then(|id| self.task_snapshots.get(id))
                .is_some_and(|task| !matches!(task.status.as_ref(), "error" | "cancelled"))
        {
            return;
        }
        // Regenerating image pixels switches back to the image-conversion workflow;
        // a previously staged external NBT must not silently override the next write.
        self.map_image.pending_bundle = None;
        self.release_map_image_preview();
        self.map_image.export_task_id = None;
        match image_to_map::start_preview(source, options) {
            Ok(task_id) => {
                self.map_image.preview_options = Some(options);
                self.map_image.task_id = Some(task_id.clone());
                if let Some(snapshot) = task_manager::snapshot(&task_id) {
                    self.accept_image_snapshot(&snapshot);
                    self.task_snapshots
                        .insert(snapshot.id.clone(), Arc::new(snapshot));
                }
                self.status = t!("MapViewer.imagegen.panel.preview_started");
            }
            Err(error) => {
                self.status = SharedString::from(error.clone());
                toast::error(cx, SharedString::from(error));
            }
        }
        cx.notify();
    }
}
