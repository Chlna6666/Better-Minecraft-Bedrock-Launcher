//! 2D map document integration for the independent 3D editor.
//!
//! The map document owns the single world edit transaction/history and the shared
//! selection. The 3D window sends navigation and edit requests here; the map window
//! publishes its selection and receives a read-only camera snapshot for the overlay.

use super::super::model::{View, PasteTransform};
use super::super::prelude::*;
use super::super::selection::{ChunkSelection, SelectionBound};
use super::editor::{World3dEditorInit, World3dEditorView, open};
use super::import::{World3dImportAction, World3dImportPreview};
use super::registry::editor_for;
use super::types::{
    CameraOverlayMode, TeleportHeightMode, World3dBlockEditKind, World3dBlockEditRequest,
    World3dCameraSnapshot, World3dEditOutcome, World3dSelection, World3dWorldKey,
    WorldNavigationTarget,
};
use ::bedrock_world::block::BlockState;
use ::bedrock_world::chunk::Dimension as BwDimension;
use ::bedrock_world::editor::{BlockEdit, BlockEditOptions, apply_block_edits};
use ::bedrock_world::level::read;
use ::bedrock_world::world::{OpenOptions, World as BwWorld};
use ::bedrock_world::{BlockPos, ChunkPos as BwChunkPos, NbtTag, SubChunkDecodeMode, WriteGuard};
use std::path::Path;
use std::sync::Arc;

mod edit;
mod selection;

/// Map-window side state of the linked independent 3D editor.
#[derive(Default)]
pub(crate) struct World3dMapLink {
    pub(crate) world_key: Option<World3dWorldKey>,
    pub(crate) editor: Option<WeakEntity<World3dEditorView>>,
    pub(crate) window: Option<AnyWindowHandle>,
    pub(crate) camera: Option<World3dCameraSnapshot>,
    pub(crate) overlay_mode: CameraOverlayMode,
    pub(crate) overlay_hidden_by_user: bool,
    pub(crate) nav_generation: u64,
    pub(crate) opening: bool,
    pub(crate) follow_3d: bool,
    pub(crate) last_follow_center: Option<(i32, i32)>,
    pub(crate) import_mesh_origin_y: Option<i32>,
    pub(crate) import_controls_3d: bool,
    import_generation: u64,
    copy_in_progress: bool,
}

impl World3dMapLink {
    pub(crate) fn try_start_copy(&mut self) -> bool {
        !std::mem::replace(&mut self.copy_in_progress, true)
    }

    pub(crate) fn finish_copy(&mut self) {
        self.copy_in_progress = false;
    }

    pub(crate) fn next_navigation_generation(&mut self) -> u64 {
        self.nav_generation = self.nav_generation.saturating_add(1);
        self.nav_generation
    }

    pub(crate) fn is_open(&self) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|editor| editor.upgrade().is_some())
    }

    fn clear(&mut self) {
        self.world_key = None;
        self.import_controls_3d=false;
        self.editor = None;
        self.window = None;
        self.camera = None;
        self.last_follow_center = None;
        self.overlay_mode = CameraOverlayMode::Hidden;
        self.import_generation = self.import_generation.saturating_add(1);
    }
}

impl View {
    pub(crate) fn report_clipboard_busy(&mut self, cx: &mut Context<Self>) {
        let message = t!("MapViewer.world3d.link.clipboard_busy");
        self.status = message.clone();
        if let Some(editor) = self.world3d.editor.clone() {
            cx.defer(move |cx| {
                let _ = editor.update(cx, |editor, cx| {
                    editor.set_clipboard_copy_status(message.into(), false, cx);
                });
            });
        }
        cx.notify();
    }

    pub(crate) fn copy_world3d_selection(
        &mut self,
        selection: World3dSelection,
        cx: &mut Context<Self>,
    ) {
        if self.map_write_busy() {
            self.status = t!("MapViewer.world3d.link.copy_writing_3d_selection");
            cx.notify();
            return;
        }
        let size = selection.size();
        let Ok(size) = bedrock_world::structure::McStructureSize::new(size[0], size[1], size[2]) else {
            self.status = t!("MapViewer.world3d.link.copy_selection_invalid_size");
            cx.notify();
            return;
        };
        if selection.volume() > 1_048_576 {
            self.status = t!("MapViewer.world3d.link.copy_selection_too_large");
            cx.notify();
            return;
        }
        if !self.world3d.try_start_copy() {
            self.report_clipboard_busy(cx);
            return;
        }
        let source = ChunkPos {
            x: selection.min[0].div_euclid(16),
            z: selection.min[2].div_euclid(16),
            dimension: selection.dimension,
        };
        let path = self.world_path.clone();
        let editor = self.world3d.editor.clone();
        self.status = t!("MapViewer.world3d.link.copying_3d_selection");
        cx.notify();
        cx.spawn(async move |handle, cx| {
            let result = cx
                .background_spawn(async move {
                    let world =
                        bedrock_world::World::open(&path, bedrock_world::OpenOptions::default())
                            .map_err(|error| error.to_string())?;
                    let structure = bedrock_world::structure::McStructureFile::from_world_region(
                        &world,
                        selection.dimension,
                        selection.min[0],
                        selection.min[1],
                        selection.min[2],
                        size,
                    )
                    .map_err(|error| error.to_string())?;
                    super::super::mcstructure::prepare_import(
                        Arc::new(structure),
                        source,
                        selection.min[1],
                    )
                })
                .await;
            let Some(view) = handle.upgrade() else {
                return Ok(());
            };
            view.update(cx, move |this, cx| {
                this.world3d.finish_copy();
                let (message, ok) = match result {
                    Ok(import) => {
                        this.professional.copied_chunk = Some(import.copied_chunk);
                        this.professional.imported_structure = Some(import.imported_structure);
                        this.professional.imported_region_package = false;
                        this.generator.preview_result_active = false;
                        this.image_generator.preview_result_active = false;
                        this.professional.copied_chunk_preview_images = import.preview_images;
                        this.clear_paste_preview_state(cx);
                        this.invalidate_preview_3d_mesh();
                        (
                            t!(
                                "MapViewer.world3d.link.copy_selection_done",
                                size_x = size.x,
                                size_y = size.y,
                                size_z = size.z
                            )
                            .to_string(),
                            true,
                        )
                    }
                    Err(error) => (
                        t!("MapViewer.world3d.link.copy_selection_failed", error = error)
                            .to_string(),
                        false,
                    ),
                };
                this.status = SharedString::from(message.clone());
                if let Some(editor) = editor {
                    cx.defer(move |cx| {
                        let _ = editor.update(cx, |view, cx| {
                            view.set_clipboard_copy_status(message, ok, cx)
                        });
                    });
                }
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(crate) fn editor_is_open(&self) -> bool {
        self.world3d.is_open()
    }

    fn current_key(&self) -> World3dWorldKey {
        World3dWorldKey::from_path(&self.world_path)
    }

    fn focus_editor_window(&mut self, cx: &mut Context<Self>) {
        if let Some(window) = self.world3d.window {
            let _ = window.update(cx, |_root, window, _cx| {
                window.activate_window();
            });
        }
    }

    fn attach_editor_handle(
        &mut self,
        key: World3dWorldKey,
        editor: WeakEntity<World3dEditorView>,
        window: Option<AnyWindowHandle>,
        cx: &mut Context<Self>,
    ) {
        self.world3d.world_key = Some(key);
        self.world3d.editor = Some(editor);
        self.world3d.window = window;
        if self.world3d.overlay_mode == CameraOverlayMode::Hidden
            && !self.world3d.overlay_hidden_by_user
        {
            self.world3d.overlay_mode = CameraOverlayMode::PositionFrustum;
        }
        self.push_camera_overlay(cx);
        self.sync_world3d_import_preview(cx);
        self.sync_world3d_chunk_clipboard(cx);
        self.ensure_world3d_import_preview(cx);
        cx.notify();
    }

    pub(crate) fn ensure_world3d_import_preview(&mut self, cx: &mut Context<Self>) {
        if self.world3d.is_open()
            && self.professional.copied_chunk.is_some()
            && self.professional.paste_preview.is_some()
            && (self.preview_3d.source != Preview3dSource::ImportPreview
                || (self.preview_3d.mesh.is_none() && !self.preview_3d.render_in_flight))
        {
            self.refresh_import_preview_3d(cx);
        }
    }

    pub(crate) fn sync_world3d_chunk_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.world3d.editor.clone() else {
            return;
        };
        let count = self
            .professional
            .copied_chunk
            .as_ref()
            .map_or(0, |copy| copy.chunk_count());
        cx.defer(move |cx| {
            let _ = editor.update(cx, |view, cx| view.set_chunk_clipboard_count(count, cx));
        });
    }

    pub(crate) fn copy_world3d_chunks(&mut self, chunks: Vec<ChunkPos>, cx: &mut Context<Self>) {
        let Some(first) = chunks.first() else {
            return;
        };
        if self.map_write_busy() {
            self.status = t!("MapViewer.world3d.link.copy_chunks_writing");
            cx.notify();
            return;
        }
        if first.dimension != self.dimension {
            self.set_dimension(first.dimension, cx);
        }
        self.copy_chunks(chunks, cx);
    }

    pub(crate) fn sync_world3d_import_preview(&mut self, cx: &mut Context<Self>) {
        self.world3d.import_generation = self.world3d.import_generation.saturating_add(1);
        let generation = self.world3d.import_generation;
        let Some(editor) = self.world3d.editor.clone() else {
            return;
        };
        let preview = self
            .professional
            .paste_preview
            .as_ref()
            .zip(self.preview_3d.mesh.as_ref())
            .filter(|(placement, _)| {
                self.preview_3d.source == Preview3dSource::ImportPreview
                    && placement.target_anchor.dimension == self.dimension
            })
            .and_then(|(placement, mesh)| {
                if let Some(import) = self.professional.imported_structure.as_ref() {
                    (import.source_anchor == placement.source_anchor).then(|| {
                        World3dImportPreview {
                            mesh: mesh.clone(),
                            source_anchor: import.source_anchor,
                            target_anchor: placement.target_anchor,
                            size: [import.structure.size.x, import.structure.size.z],
                            height: import.structure.size.y,
                            mesh_origin_y: self
                                .world3d
                                .import_mesh_origin_y
                                .unwrap_or(import.origin_y),
                            origin_y: import.origin_y,
                            transform: placement.transform,
                            is_structure: true,
                            is_writing: placement.is_writing(),
                            chunk_count: self
                                .professional
                                .copied_chunk
                                .as_ref()
                                .map_or(0, |copy| copy.chunk_count()),
                        }
                    })
                } else {
                    self.professional.copied_chunk.as_ref().and_then(|copied| {
                        (copied.anchor_chunk() == placement.source_anchor).then(|| {
                            World3dImportPreview {
                                mesh: mesh.clone(),
                                source_anchor: copied.anchor_chunk(),
                                target_anchor: placement.target_anchor,
                                size: [16, 16],
                                height: 0,
                                mesh_origin_y: 0,
                                origin_y: 0,
                                transform: placement.transform,
                                is_structure: false,
                                is_writing: placement.is_writing(),
                                chunk_count: copied.chunk_count(),
                            }
                        })
                    })
                }
            });
        cx.defer(move |cx| {
            let _ = editor.update(cx, |view, cx| {
                view.set_import_preview(generation, preview, cx);
            });
        });
    }

    pub(super) fn apply_import_action(
        &mut self,
        action: World3dImportAction,
        cx: &mut Context<Self>,
    ) {
        if let World3dImportAction::StartAt(target) = action {
            if self.map_write_busy() || self.professional.copied_chunk.is_none() {
                self.status = t!("MapViewer.world3d.link.paste_no_copy");
                cx.notify();
                return;
            }
            if target.dimension != self.dimension {
                self.set_dimension(target.dimension, cx);
            }
            if self.set_paste_preview(target, PasteTransform::default(), 0.0, None, cx) {
                self.mark_converter_target_selected();
                self.status = t!("MapViewer.world3d.link.paste_preview_created");
                cx.notify();
            }
            return;
        }
        let Some(preview) = self.professional.paste_preview.as_ref() else {
            return;
        };
        if self.professional.copied_chunk.is_none()
            || preview.target_anchor.dimension != self.dimension
            || preview.is_writing()
            || self.map_write_busy()
        {
            return;
        }
        match action {
            World3dImportAction::StartAt(_) => {}
            World3dImportAction::MoveTo(target, y) if target.dimension == self.dimension => {
                let transform = preview.transform;
                let degrees = preview.display_degrees;
                if let Some(import) = self.professional.imported_structure.as_mut() {
                    let (min_y, max_y) = target.y_range(ChunkVersion::New);
                    let max_origin = max_y
                        .saturating_sub(import.structure.size.y)
                        .saturating_add(1);
                    if max_origin < min_y {
                        return;
                    }
                    import.origin_y = y.clamp(min_y, max_origin);
                }
                let next_y = self
                    .professional
                    .imported_structure
                    .as_ref()
                    .map_or(self.y_layer, |import| import.origin_y);
                self.step_y(next_y.saturating_sub(self.y_layer), cx);
                if self.set_paste_preview(target, transform, degrees, None, cx) {
                    self.mark_converter_target_selected();
                    self.status = t!(
                        "MapViewer.world3d.link.paste_preview_located",
                        chunk_x = target.x,
                        chunk_z = target.z
                    );
                    cx.notify();
                }
            }
            World3dImportAction::MoveTo(_, _) => {}
            World3dImportAction::Nudge(dx, dz) => {
                let target = ChunkPos {
                    x: preview.target_anchor.x.saturating_add(dx),
                    z: preview.target_anchor.z.saturating_add(dz),
                    dimension: self.dimension,
                };
                if self.set_paste_preview(
                    target,
                    preview.transform,
                    preview.display_degrees,
                    None,
                    cx,
                ) {
                    self.mark_converter_target_selected();
                    cx.notify();
                }
            }
            World3dImportAction::Raise(delta) => {
                let target = preview.target_anchor;
                let transform = preview.transform;
                let degrees = preview.display_degrees;
                let Some(import) = self.professional.imported_structure.as_ref() else {
                    return;
                };
                let (min_y, max_y) = preview.target_anchor.y_range(ChunkVersion::New);
                let max_origin = max_y
                    .saturating_sub(import.structure.size.y)
                    .saturating_add(1);
                if max_origin < min_y {
                    return;
                }
                let next = import
                    .origin_y
                    .saturating_add(delta)
                    .clamp(min_y, max_origin);
                if let Some(import) = self.professional.imported_structure.as_mut() {
                    import.origin_y = next;
                }
                self.step_y(next.saturating_sub(self.y_layer), cx);
                self.set_paste_preview(target, transform, degrees, None, cx);
            }
            World3dImportAction::Rotate(clockwise) => self.rotate_paste_preview(clockwise, cx),
            World3dImportAction::MirrorX => self.toggle_paste_preview_mirror_x(cx),
            World3dImportAction::MirrorZ => self.toggle_paste_preview_mirror_z(cx),
            World3dImportAction::Confirm => self.confirm_paste_preview(cx),
            World3dImportAction::Cancel => {
                self.cancel_paste_preview(cx);
            }
        }
    }

    pub(crate) fn set_2d_paste_height(
        &mut self,
        value: i32,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let preview = self
            .professional
            .paste_preview
            .as_ref()
            .ok_or_else(|| t!("MapViewer.world3d.link.paste_preview_missing").to_string())?;
        if preview.is_writing() || self.map_write_busy() {
            return Err(t!("MapViewer.world3d.link.paste_height_writing").to_string());
        }
        let import = self
            .professional
            .imported_structure
            .as_ref()
            .ok_or_else(|| t!("MapViewer.world3d.link.paste_height_unavailable").to_string())?;
        let target = preview.target_anchor;
        let (min_y, max_y) = target.y_range(ChunkVersion::New);
        let max_origin = max_y
            .saturating_sub(import.structure.size.y)
            .saturating_add(1);
        if !(min_y..=max_origin).contains(&value) {
            return Err(t!(
                "MapViewer.world3d.link.paste_height_out_of_range",
                min_y = min_y,
                max_origin = max_origin
            )
            .to_string());
        }
        self.apply_import_action(World3dImportAction::MoveTo(target, value), cx);
        Ok(())
    }

    pub(crate) fn adjust_2d_paste_height(&mut self, delta: i32, cx: &mut Context<Self>) {
        self.apply_import_action(World3dImportAction::Raise(delta), cx);
    }

    pub(crate) fn update_camera_snapshot(
        &mut self,
        snapshot: Option<World3dCameraSnapshot>,
        cx: &mut Context<Self>,
    ) {
        let mut notify_main = false;
        match snapshot {
            Some(snapshot) => {
                let dimension_matches = snapshot.dimension == self.dimension;
                let dimension_changed =
                    self.world3d.camera.map(|camera| camera.dimension) != Some(snapshot.dimension);
                self.world3d.camera = Some(snapshot);
                if self.world3d.overlay_mode == CameraOverlayMode::Hidden
                    && !self.world3d.overlay_hidden_by_user
                {
                    self.world3d.overlay_mode = CameraOverlayMode::PositionFrustum;
                    notify_main = true;
                }
                if self.world3d.world_key.is_none() {
                    self.world3d.world_key = Some(self.current_key());
                }
                if dimension_changed
                    && !dimension_matches
                    && self.world3d.overlay_mode.shows_frustum()
                {
                    self.status = t!(
                        "MapViewer.world3d.link.camera_hidden_frustum",
                        dimension = super::types::dimension_label(snapshot.dimension)
                    );
                    notify_main = true;
                }
                if self.world3d.follow_3d && dimension_matches {
                    let center = (
                        snapshot.position[0].floor() as i32,
                        snapshot.position[2].floor() as i32,
                    );
                    let should_recenter = self.world3d.last_follow_center.is_none_or(|(x, z)| {
                        (x - center.0).abs() >= 8 || (z - center.1).abs() >= 8
                    });
                    if should_recenter {
                        self.world3d.last_follow_center = Some(center);
                        self.center_viewport_on_block(center.0, center.1, cx);
                    }
                }
                self.push_camera_overlay(cx);
            }
            None => {
                self.world3d.camera = None;
                self.push_camera_overlay(cx);
            }
        }
        if notify_main {
            cx.notify();
        }
    }

    fn push_camera_overlay(&mut self, cx: &mut Context<Self>) {
        let camera = self.world3d.camera;
        let mode = self.world3d.overlay_mode;
        let dimension = self.dimension;
        self.canvas_view.update(cx, |canvas, cx| {
            canvas.set_world3d_camera(camera, mode, dimension, cx);
        });
    }

    pub(crate) fn set_camera_overlay_mode(
        &mut self,
        mode: CameraOverlayMode,
        cx: &mut Context<Self>,
    ) {
        self.world3d.overlay_mode = mode;
        self.world3d.overlay_hidden_by_user = mode == CameraOverlayMode::Hidden;
        self.push_camera_overlay(cx);
        self.status = t!("MapViewer.world3d.link.camera_overlay_set", mode = mode.label());
        cx.notify();
    }

    pub(crate) fn cycle_camera_overlay_mode(&mut self, cx: &mut Context<Self>) {
        let next = match self.world3d.overlay_mode {
            CameraOverlayMode::Hidden => CameraOverlayMode::Position,
            CameraOverlayMode::Position => CameraOverlayMode::PositionFrustum,
            CameraOverlayMode::PositionFrustum => CameraOverlayMode::PositionFrustumDistance,
            CameraOverlayMode::PositionFrustumDistance => CameraOverlayMode::Hidden,
        };
        self.set_camera_overlay_mode(next, cx);
    }

    pub(crate) fn handle_world3d_editor_closed(
        &mut self,
        key: &World3dWorldKey,
        cx: &mut Context<Self>,
    ) {
        if self.world3d.world_key.as_ref() == Some(key) {
            self.world3d.clear();
            self.canvas_view.update(cx, |canvas, cx| {
                canvas.set_world3d_camera(None, CameraOverlayMode::Hidden, self.dimension, cx);
            });
            self.status = t!("MapViewer.world3d.link.editor_closed");
            cx.notify();
        }
    }

    pub(crate) fn close_world3d_editor_window(&mut self, cx: &mut Context<Self>) {
        let Some(window) = self.world3d.window else {
            return;
        };
        if let Some(key) = self.world3d.world_key.clone() {
            self.handle_world3d_editor_closed(&key, cx);
        }
        let _ = window.update(cx, |_root, window, _cx| {
            window.remove_window();
        });
    }

    /// Opens the linked 3D editor or forwards a navigation command to the live window.
    pub(crate) fn teleport_world3d_editor(
        &mut self,
        block_x: i32,
        block_z: i32,
        height_mode: TeleportHeightMode,
        exact_y: Option<f64>,
        cx: &mut Context<Self>,
    ) {
        self.navigate_editor(block_x, block_z, height_mode, exact_y, None, cx);
    }

    pub(in crate::ui::window::map_viewer) fn frame_selection_in_3d(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.initial_selection() else { return };
        self.navigate_editor(
            selection.min[0].midpoint(selection.max[0]),
            selection.min[2].midpoint(selection.max[2]),
            TeleportHeightMode::Exact, Some(f64::from(selection.max[1]) + 1.6), Some(selection), cx,
        );
    }

    fn navigate_editor(
        &mut self, block_x: i32, block_z: i32, height_mode: TeleportHeightMode,
        exact_y: Option<f64>, frame: Option<World3dSelection>, cx: &mut Context<Self>,
    ) {
        let key = self.current_key();
        let generation = self.world3d.next_navigation_generation();
        let requested_y = match height_mode {
            TeleportHeightMode::CurrentMapLayer => Some(f64::from(self.y_layer) + 1.6),
            TeleportHeightMode::Exact => exact_y,
            TeleportHeightMode::SurfaceSafe => exact_y,
        };
        let target = WorldNavigationTarget {
            world_key: key.clone(),
            world_path: self.world_path.clone(),
            world_name: self.world_name.to_string(),
            dimension: self.dimension,
            block_x,
            block_z,
            height_mode,
            requested_y,
            activate: true,
            request_generation: generation,
        };
        if self.world3d.world_key.as_ref() == Some(&key)
            && let Some(editor) = self.world3d.editor.clone()
            && editor.upgrade().is_some()
        {
            let _ = editor.update(cx, |editor, cx| {
                editor.navigate_for_map(target, cx);
                if let Some(selection) = frame { editor.frame_from_map(selection, cx); }
            });
            self.focus_editor_window(cx);
            self.status = t!(
                "MapViewer.world3d.link.teleported_editor",
                block_x = block_x,
                block_z = block_z,
                height_mode = height_mode.label()
            );
            cx.notify();
            return;
        }
        if let Some(entry) = editor_for(&key)
            && entry.editor.upgrade().is_some()
        {
            let _ = entry.editor.update(cx, |editor, cx| {
                editor.navigate_for_map(target, cx);
                if let Some(selection) = frame { editor.frame_from_map(selection, cx); }
            });
            self.attach_editor_handle(key, entry.editor, entry.window, cx);
            self.focus_editor_window(cx);
            self.status = t!(
                "MapViewer.world3d.link.teleported_editor",
                block_x = block_x,
                block_z = block_z,
                height_mode = height_mode.label()
            );
            cx.notify();
            return;
        }
        self.open_editor(target, frame, cx);
    }

    fn open_editor(&mut self, target: WorldNavigationTarget, frame: Option<World3dSelection>, cx: &mut Context<Self>) {
        if self.world3d.opening {
            return;
        }
        self.world3d.opening = true;
        self.status = t!("MapViewer.world3d.link.opening_editor");
        cx.notify();
        let world_path = self.world_path.clone();
        let package_roots =
            super::super::interactions::preview_3d_resource_package_paths(&world_path, cx);
        let target_for_open = target.clone();
        cx.spawn(async move |handle, cx| {
            let world_path_for_spawn = world_path.clone();
            let (spawn, _spawn_dimension, spawn_source) = cx
                .background_spawn(async move { read_world_spawn(&world_path_for_spawn) })
                .await;
            let Some(view) = handle.upgrade() else {
                return Ok(());
            };
            view.update(cx, move |this, cx| {
                this.world3d.opening = false;
                let target = target_for_open;
                let initial_selection = this.initial_selection().filter(|s| s.dimension == target.dimension);
                let init = World3dEditorInit {
                    world_key: target.world_key.clone(),
                    world_path: target.world_path.clone(),
                    world_name: target.world_name.clone(),
                    dimension: target.dimension,
                    spawn,
                    spawn_source,
                    package_roots,
                    owner: Some(cx.entity().downgrade()),
                    initial_target: Some(target.clone()),
                    initial_selection,
                    view_radius: super::types::WORLD3D_DEFAULT_VIEW_RADIUS,
                };
                open(init, cx);
                if let Some(entry) = editor_for(&target.world_key) {
                    if let Some(selection) = frame.filter(|s| Some(*s) == initial_selection) {
                        let _ = entry.editor.update(cx, |editor, cx| editor.frame_from_map(selection, cx));
                    }
                    this.world3d.world_key = Some(target.world_key.clone());
                    this.world3d.editor = Some(entry.editor);
                    this.world3d.window = entry.window;
                    this.sync_world3d_import_preview(cx);
                    this.sync_world3d_chunk_clipboard(cx);
                    this.ensure_world3d_import_preview(cx);
                    this.focus_editor_window(cx);
                }
                this.status = t!(
                    "MapViewer.world3d.link.editor_opened",
                    block_x = target.block_x,
                    block_z = target.block_z
                );
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    fn initial_selection(&self) -> Option<World3dSelection> {
        let selection = self.professional.selection?;
        if !selection.is_rectangle() { return None; }
        if let Some(volume) = self.professional.volume_selection
            && volume.dimension == self.dimension
        {
            return Some(volume);
        }
        let min_chunk_x = selection.start.x.min(selection.end.x);
        let max_chunk_x = selection.start.x.max(selection.end.x);
        let min_chunk_z = selection.start.z.min(selection.end.z);
        let max_chunk_z = selection.start.z.max(selection.end.z);
        let half_height = 16;
        Some(World3dSelection {
            dimension: self.dimension,
            min: [
                min_chunk_x.saturating_mul(16),
                self.y_layer.saturating_sub(half_height),
                min_chunk_z.saturating_mul(16),
            ],
            max: [
                max_chunk_x
                    .saturating_add(1)
                    .saturating_mul(16)
                    .saturating_sub(1),
                self.y_layer.saturating_add(half_height),
                max_chunk_z
                    .saturating_add(1)
                    .saturating_mul(16)
                    .saturating_sub(1),
            ],
        })
    }

    pub(crate) fn sync_2d_volume_selection(&mut self, cx: &mut Context<Self>) {
        let previous_y = self
            .professional
            .volume_selection
            .filter(|volume| volume.dimension == self.dimension)
            .map(|volume| (volume.min[1], volume.max[1]))
            .unwrap_or((self.y_layer, self.y_layer));
        self.professional.volume_selection = self
            .professional
            .selection
            .map(|selection| volume_for_chunk_selection(selection, previous_y));
        self.sync_volume_selection_to_3d(cx);
    }

    pub(in crate::ui::window::map_viewer) fn sync_volume_selection_to_3d(&self, cx: &mut Context<Self>) {
        let Some(editor) = self.world3d.editor.clone() else {
            return;
        };
        // A single 3D box cannot represent holes in a painted chunk selection.
        let selection = self.professional.volume_selection.filter(|_| {
            self.professional.selection.is_some_and(ChunkSelection::is_rectangle)
        });
        let dimension = self.dimension;
        cx.defer(move |cx| {
            let _ = editor.update(cx, |view, cx| {
                view.set_selection_from_document(dimension, selection, cx)
            });
        });
    }

    pub(crate) fn adjust_selection_bound(
        &mut self,
        bound: SelectionBound,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        let Some(volume) = self.professional.volume_selection else {
            return;
        };
        let current = match bound {
            SelectionBound::Lower => volume.min[1],
            SelectionBound::Upper => volume.max[1],
        };
        self.set_selection_bound(bound, current.saturating_add(delta), cx);
    }

    pub(crate) fn set_selection_bound(
        &mut self,
        bound: SelectionBound,
        value: i32,
        cx: &mut Context<Self>,
    ) {
        let Some(mut volume) = self.professional.volume_selection else {
            return;
        };
        let (min_y, max_y) = ChunkPos {
            x: 0,
            z: 0,
            dimension: volume.dimension,
        }
        .y_range(ChunkVersion::New);
        if min_y > max_y {
            return;
        }
        match bound {
            SelectionBound::Lower => volume.min[1] = value.clamp(min_y, volume.max[1]),
            SelectionBound::Upper => volume.max[1] = value.clamp(volume.min[1], max_y),
        }
        self.professional.volume_selection = Some(volume);
        self.sync_volume_selection_to_3d(cx);
        cx.notify();
    }

    pub(crate) fn set_selection_bound_from_layer(
        &mut self,
        bound: SelectionBound,
        cx: &mut Context<Self>,
    ) {
        let Some(mut volume) = self.professional.volume_selection else {
            return;
        };
        match bound {
            SelectionBound::Lower => volume.min[1] = self.y_layer.min(volume.max[1]),
            SelectionBound::Upper => volume.max[1] = self.y_layer.max(volume.min[1]),
        }
        self.professional.volume_selection = Some(volume);
        self.sync_volume_selection_to_3d(cx);
        cx.notify();
    }

    pub(crate) fn show_selection_bound(&mut self, bound: SelectionBound, cx: &mut Context<Self>) {
        let Some(volume) = self.professional.volume_selection else {
            return;
        };
        let target = match bound {
            SelectionBound::Lower => volume.min[1],
            SelectionBound::Upper => volume.max[1],
        };
        self.step_y(target.saturating_sub(self.y_layer), cx);
        self.set_mode(super::super::model::ViewerMode::Layer, cx);
    }

    pub(crate) fn copy_2d_height_selection(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.professional.selection else {
            return;
        };
        let Some(volume) = self.professional.volume_selection else {
            return;
        };
        if super::super::selection::exact_selection_chunks(selection)
            .as_deref()
            .is_some_and(|chunks| {
                !super::super::selection::chunks_are_rectangular(selection, Some(chunks))
            })
        {
            self.status = t!("MapViewer.world3d.link.height_copy_rect_only");
            cx.notify();
            return;
        }
        self.copy_world3d_selection(volume, cx);
    }

    pub(crate) fn clear_2d_height_selection(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.professional.selection else {
            return;
        };
        let Some(volume) = self.professional.volume_selection else {
            return;
        };
        if super::super::selection::exact_selection_chunks(selection)
            .as_deref()
            .is_some_and(|chunks| {
                !super::super::selection::chunks_are_rectangular(selection, Some(chunks))
            })
        {
            self.status = t!("MapViewer.world3d.link.height_clear_rect_only");
            cx.notify();
            return;
        }
        if volume.volume() > super::types::WORLD3D_MAX_EDIT_BLOCKS as u64 {
            self.status = t!(
                "MapViewer.world3d.link.height_clear_too_large",
                limit = super::types::WORLD3D_MAX_EDIT_BLOCKS
            );
            cx.notify();
            return;
        }
        self.apply_world3d_edit_request(
            World3dBlockEditRequest {
                regions:Vec::new(), material: None,
                request_id: 0,
                dimension: volume.dimension,
                min: volume.min,
                max: volume.max,
                kind: World3dBlockEditKind::Clear,
            },
            cx,
        );
    }

    pub(crate) fn fill_2d_height_selection(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.professional.selection else {
            return;
        };
        let Some(volume) = self.professional.volume_selection else {
            return;
        };
        if super::super::selection::exact_selection_chunks(selection)
            .as_deref()
            .is_some_and(|chunks| {
                !super::super::selection::chunks_are_rectangular(selection, Some(chunks))
            })
        {
            self.status = t!("MapViewer.world3d.link.height_fill_rect_only");
            cx.notify();
            return;
        }
        if volume.volume() > super::types::WORLD3D_MAX_EDIT_BLOCKS as u64 {
            self.status = t!(
                "MapViewer.world3d.link.height_fill_too_large",
                limit = super::types::WORLD3D_MAX_EDIT_BLOCKS
            );
            cx.notify();
            return;
        }
        let Some(material)=self.input_fields.height_fill_block.read(cx).current().cloned() else{
            self.status=t!("MapViewer.world3d.link.invalid_block_id");
            cx.notify();
            return;
        };
        self.apply_world3d_edit_request(
            World3dBlockEditRequest {
                regions:Vec::new(), material: Some(material.clone()),
                request_id: 0,
                dimension: volume.dimension,
                min: volume.min,
                max: volume.max,
                kind: World3dBlockEditKind::Fill {
                    block_name: material.name,
                },
            },
            cx,
        );
    }
}

fn volume_for_chunk_selection(selection: ChunkSelection, y: (i32, i32)) -> World3dSelection {
    let bounds = selection.bounds();
    World3dSelection {
        dimension: bounds.dimension,
        min: [
            bounds.min_chunk_x.saturating_mul(16),
            y.0,
            bounds.min_chunk_z.saturating_mul(16),
        ],
        max: [
            bounds
                .max_chunk_x
                .saturating_add(1)
                .saturating_mul(16)
                .saturating_sub(1),
            y.1,
            bounds
                .max_chunk_z
                .saturating_add(1)
                .saturating_mul(16)
                .saturating_sub(1),
        ],
    }
}

#[cfg(test)]
mod height_selection_tests {
    use super::ChunkSelection;
    use super::volume_for_chunk_selection;
    use super::{BwChunkPos, BwDimension};
    // Disambiguate the built-in test attribute from the glob-imported macro of the same name.
    use core::prelude::v1::test;

    #[test]
    fn chunk_selection_preserves_height_and_negative_chunk_bounds() {
        let selection = ChunkSelection {
            start: BwChunkPos {
                x: -2,
                z: 3,
                dimension: BwDimension::Overworld,
            },
            end: BwChunkPos {
                x: -1,
                z: 4,
                dimension: BwDimension::Overworld,
            },
        };
        let volume = volume_for_chunk_selection(selection, (-20, 12));
        assert_eq!(volume.min, [-32, -20, 48]);
        assert_eq!(volume.max, [-1, 12, 79]);
    }
}

impl View {
    /// Invalidates 3D chunk meshes after any 2D document write.
    pub(crate) fn notify_world3d_mutation(
        &mut self,
        invalidation: &EditInvalidation,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.world3d.editor.clone() else {
            return;
        };
        // The 2D owner and the 3D editor can be watching different dimensions.
        // The worker must also refresh its disk snapshot for later dimension changes.
        let chunks = invalidation.affected_chunks().iter().copied().collect::<Vec<_>>();
        if chunks.is_empty() {
            return;
        }
        let _ = editor.update(cx, |editor, cx| {
            editor.invalidate_chunks_from_document(chunks, invalidation.block_extent(), cx);
        });
    }

    /// Opens the existing professional chunk data editor for a 3D target chunk.
    pub(crate) fn open_world3d_chunk_detail(&mut self, chunk: ChunkPos, cx: &mut Context<Self>) {
        self.ui_state.right_panel_open = true;
        self.ui_state.active_right_panel = MapViewerRightPanel::Nbt;
        self.load_edit_detail(super::super::model::EditTarget::BlockEntities { chunk, source: None }, cx);
        cx.notify();
    }

    pub(crate) fn toggle_world3d_follow(&mut self, cx: &mut Context<Self>) {
        self.world3d.follow_3d = !self.world3d.follow_3d;
        self.world3d.last_follow_center = None;
        self.status = if self.world3d.follow_3d {
            t!("MapViewer.world3d.link.follow_camera_enabled")
        } else {
            t!("MapViewer.world3d.link.follow_camera_disabled")
        };
        if self.world3d.follow_3d {
            if let Some(camera) = self
                .world3d
                .camera
                .filter(|camera| camera.dimension == self.dimension)
            {
                let x = camera.position[0].floor() as i32;
                let z = camera.position[2].floor() as i32;
                self.world3d.last_follow_center = Some((x, z));
                self.center_viewport_on_block(x, z, cx);
            }
        }
        cx.notify();
    }
}

fn read_world_spawn(world_path: &Path) -> (Option<[f64; 3]>, Option<BwDimension>, String) {
    let level_dat = world_path.join("level.dat");
    let document = match read(&level_dat) {
        Ok(document) => document,
        Err(error) => {
            return (None, None, format!("level.dat 读取失败：{error}"));
        }
    };
    let NbtTag::Compound(root) = &document.root else {
        return (None, None, "level.dat 根节点不是 compound".to_string());
    };
    let spawn_x = root.get("SpawnX").and_then(NbtTag::as_i32);
    let spawn_y = root.get("SpawnY").and_then(NbtTag::as_i32);
    let spawn_z = root.get("SpawnZ").and_then(NbtTag::as_i32);
    let dimension = root
        .get("SpawnDimension")
        .and_then(NbtTag::as_i32)
        .map(BwDimension::from_id);
    let spawn_dimension = dimension.unwrap_or(BwDimension::Overworld);
    let (min_y, max_y) = match spawn_dimension {
        BwDimension::Overworld => (-64, 319),
        BwDimension::Nether => (0, 127),
        BwDimension::End => (0, 255),
        BwDimension::Unknown(_) => (0, 255),
    };
    let in_build_height = spawn_y.is_some_and(|y| (min_y..=max_y).contains(&y));
    let in_world_bounds = spawn_x
        .zip(spawn_z)
        .is_some_and(|(x, z)| x.abs() < 30_000_000 && z.abs() < 30_000_000);
    let spawn = match (spawn_x, spawn_y, spawn_z) {
        (Some(x), Some(y), Some(z)) if in_build_height && in_world_bounds => {
            Some([f64::from(x) + 0.5, f64::from(y) + 1.6, f64::from(z) + 0.5])
        }
        _ => None,
    };
    (
        spawn,
        dimension,
        if spawn.is_some() {
            "level.dat SpawnX/Y/Z".to_string()
        } else if spawn_y.is_some() {
            format!(
                "level.dat SpawnY={} 超出 {} 建造高度（使用回退坐标）",
                spawn_y.unwrap_or_default(),
                match spawn_dimension {
                    BwDimension::Overworld => "主世界",
                    BwDimension::Nether => "下界",
                    BwDimension::End => "末地",
                    BwDimension::Unknown(_) => "未知维度",
                }
            )
        } else {
            "level.dat 缺少有效 SpawnX/Y/Z（使用回退坐标）".to_string()
        },
    )
}

impl View {
    /// Closes the linked editor window and removes its 2D overlay state.
    pub(crate) fn release_world3d_link(&mut self, cx: &mut Context<Self>) {
        self.close_world3d_editor_window(cx);
        self.world3d.clear();
        let dimension = self.dimension;
        self.canvas_view.update(cx, |canvas, cx| {
            canvas.set_world3d_camera(None, CameraOverlayMode::Hidden, dimension, cx);
        });
    }

    pub(crate) fn overlay_mode_label(&self) -> String {
        self.world3d.overlay_mode.label().to_string()
    }

    /// Opens the editor centered on the current 2D viewport center.
    pub(crate) fn open_editor_at_map_center(&mut self, cx: &mut Context<Self>) {
        let (block_x, block_z) = self.viewport.center_block(self.active_layout);
        self.teleport_world3d_editor(
            block_x,
            block_z,
            TeleportHeightMode::CurrentMapLayer,
            Some(f64::from(self.y_layer) + 1.6),
            cx,
        );
    }

    /// Forwards a camera-targeted teleport request when the editor is already open.
    pub(crate) fn show_world3d_editor_window(&mut self, cx: &mut Context<Self>) {
        if self.world3d.is_open() {
            self.focus_editor_window(cx);
            return;
        }
        self.open_editor_at_map_center(cx);
    }
}

fn apply_edit(
    world_path: &Path,
    request: &World3dBlockEditRequest,
) -> Result<(EditInvalidation, String), String> {
    if !request.regions.is_empty() {
        if matches!(&request.kind,World3dBlockEditKind::Stroke{..}) || request.regions.len()>32 {
            return Err("多框请求超出允许范围".into());
        }
        let (min_y,max_y)=BwChunkPos{x:0,z:0,dimension:request.dimension}.y_range(ChunkVersion::New);
        let valid=request.regions.iter().all(|region|region.dimension==request.dimension
            && region.min[1]>=min_y && region.max[1]<=max_y
            && (0..3).all(|i|request.min[i]<=region.min[i] && region.min[i]<=region.max[i] && region.max[i]<=request.max[i]));
        let volume=request.regions.iter().fold(0u64,|sum,region|sum.saturating_add(region.volume()));
        if !valid || volume>super::types::WORLD3D_MAX_EDIT_BLOCKS as u64 { return Err("多框请求超出坐标或体积限制".into()); }
    }
    let mut options = OpenOptions::default();
    options.read_only = false;
    let world = BwWorld::open(world_path, options).map_err(|error| {
        t!("MapViewer.world3d.link.write_channel_failed", error = error).to_string()
    })?;
    let operation = format!(
        "3D block edit dim={} min={:?} max={:?}",
        request.dimension.id(),
        request.min,
        request.max
    );
    let guard = WriteGuard::confirmed(world_path.to_path_buf(), operation);
    let mut version_cache = std::collections::HashMap::<BwChunkPos, i32>::new();
    let mut edits = Vec::<BlockEdit>::new();
    let mut affected = std::collections::BTreeSet::<BwChunkPos>::new();
    match &request.kind {
        World3dBlockEditKind::Fill { block_name } => {
            push_volume_edits(
                &world,
                request,
                block_name,
                VolumeShape::Cuboid,
                None,
                &mut version_cache,
                &mut edits,
                &mut affected,
            )?;
        }
        World3dBlockEditKind::Ellipsoid { block_name } => {
            push_volume_edits(
                &world,
                request,
                block_name,
                VolumeShape::Ellipsoid,
                None,
                &mut version_cache,
                &mut edits,
                &mut affected,
            )?;
        }
        World3dBlockEditKind::Replace { source, block_name } => {
            push_volume_edits(
                &world, request, block_name, VolumeShape::Cuboid, Some(source.as_str()),
                &mut version_cache, &mut edits, &mut affected,
            )?;
        }
        World3dBlockEditKind::Stroke { positions, block_name } => {
            let unique = positions.iter().copied().collect::<std::collections::BTreeSet<_>>();
            let chunks = unique.iter().map(|p| (p[0].div_euclid(16),p[2].div_euclid(16)))
                .collect::<std::collections::BTreeSet<_>>();
            if unique.len() > super::editor::MAX_STROKE_BLOCKS || chunks.len() > super::editor::MAX_STROKE_CHUNKS {
                return Err("画笔操作超出一笔原子写入的方块/区块数量限制".into());
            }
            for [x, y, z] in unique {
                let position = [x, y, z];
                if !(0..3).all(|i| position[i] >= request.min[i] && position[i] <= request.max[i]) {
                    return Err("画笔位置超出请求边界".into());
                }
                let pos = BlockPos { x, y, z };
                let chunk = pos.to_chunk_pos(request.dimension);
                let version = request.material.as_ref().and_then(|state|state.version).unwrap_or_else(||
                    *version_cache.entry(chunk).or_insert_with(||chunk_block_state_version(&world,chunk).unwrap_or(1)));
                affected.insert(chunk);
                edits.push(BlockEdit::new(request.dimension, pos, material_state(request, block_name, version)?));
            }
        }
        World3dBlockEditKind::Clear => {
            push_volume_edits(
                &world,
                request,
                "minecraft:air",
                VolumeShape::Cuboid,
                None,
                &mut version_cache,
                &mut edits,
                &mut affected,
            )?;
        }
    }
    if !request.regions.is_empty(){
        // A union may contain overlapping boxes. Each unique coordinate is
        // written once; the affected chunks and history remain one transaction.
        edits.sort_unstable_by_key(|edit|(edit.position.x,edit.position.y,edit.position.z));
        edits.dedup_by_key(|edit|(edit.position.x,edit.position.y,edit.position.z));
    }
    if edits.is_empty() {
        return Err(t!("MapViewer.world3d.link.no_target_blocks").to_string());
    }
    if request.request_id != 0 || request.material.is_some() {
        let simple = edits.first().is_some_and(|edit| super::types::ENTITY_FREE_REPLACEMENTS.contains(&edit.state.name.as_str()));
        // These brush targets never have block entities. Delete only the
        // exact replaced positions that currently contain a block entity;
        // untouched containers and metadata remain intact, and undo captures
        // the original entity NBT with the original chunk.
        let mut occupied = std::collections::HashSet::new();
        for chunk in &affected {
            for record in world.block_entities(*chunk).map_err(|error| error.to_string())? {
                if let Some(p) = record.entity.position { occupied.insert(p); }
            }
        }
        for edit in &mut edits {
            let p = edit.position;
            if occupied.contains(&[p.x,p.y,p.z]) {
                if !simple {
                    return Err(format!("目标位置 ({}, {}, {}) 含方块实体，不能直接替换；先清除或使用专用编辑器",p.x,p.y,p.z));
                }
                edit.block_entity = ::bedrock_world::editor::BlockEntityEdit::Remove;
            }
        }
    }
    let history_label = match &request.kind {
        World3dBlockEditKind::Fill { block_name } => t!(
            "MapViewer.world3d.link.history_label_fill",
            block = block_name,
            count = edits.len()
        )
        .to_string(),
        World3dBlockEditKind::Ellipsoid { block_name } => t!(
            "MapViewer.world3d.link.history_label_ellipsoid",
            block = block_name,
            count = edits.len()
        )
        .to_string(),
        World3dBlockEditKind::Replace { source, block_name } => t!(
            "MapViewer.world3d.link.history_label_replace",
            source = source,
            block = block_name,
            count = edits.len()
        )
        .to_string(),
        World3dBlockEditKind::Stroke { block_name, .. } => t!(
            "MapViewer.world3d.link.history_label_stroke",
            block = block_name, count = edits.len()
        ).to_string(),
        World3dBlockEditKind::Clear => t!(
            "MapViewer.world3d.link.history_label_clear",
            count = edits.len()
        )
        .to_string(),
    };
    let history_capture = capture_before_in_world(
        MapHistoryCaptureSpec {
            kind: MapHistoryEntryKind::BlockEdit,
            label: history_label.clone(),
            world_path: world_path.to_path_buf(),
            chunks: affected.clone(),
            raw_keys: std::collections::BTreeSet::new(),
            include_level_dat: false,
        },
        &world,
        |_| {},
    );
    // A zero id only changes where completion is reported (the 2D document).
    let capture = history_capture.map_err(|error| {
        t!("MapViewer.world3d.link.history_required", error = error).to_string()
    })?;
    let result = apply_block_edits(
        &world,
        &edits,
        &guard,
        BlockEditOptions {
            commit_batch_chunks: 16,
            compact_empty_subchunks: true,
        },
    );
    let message = t!(
        "MapViewer.world3d.link.edit_written_to_history",
        label = history_label
    )
    .to_string();
    match result {
        Ok(result) => {
            complete_after_in_world(capture, &world, message.clone(), |_| {}).map_err(|error| {
                t!("MapViewer.world3d.link.history_write_failed", error = error).to_string()
            })?;
            Ok((EditInvalidation::chunks(result.affected_chunks).with_block_extent(request.min, request.max).with_metadata(), message))
        }
        Err(error) => {
            let _ = complete_failed(capture, error.to_string());
            Err(t!("MapViewer.world3d.link.write_failed", error = error).to_string())
        }
    }
}

/// Preserve the exact selected state and its NBT types. Never attach unrelated
/// states to another ID or pretend a custom block without storage evidence is writable.
fn material_state(request: &World3dBlockEditRequest, name: &str, chunk_version: i32) -> Result<BlockState, String> {
    if let Some(state) = &request.material {
        if state.name != name || !super::super::block_catalog::valid_id(name) {
            return Err("画笔方块与选定状态不一致，未写入".into());
        }
        let mut state = state.clone();
        if state.version.is_none() {
            if chunk_version <= 1 { return Err("自定义方块需要有效的区块状态版本，未写入".into()); }
            state.version = Some(chunk_version);
        }
        return Ok(state);
    }
    Ok(BlockState { name: name.to_owned(), states: Default::default(), version: Some(chunk_version) })
}

fn push_volume_edits(
    world: &BwWorld,
    request: &World3dBlockEditRequest,
    block_name: &str,
    shape: VolumeShape,
    source: Option<&str>,
    version_cache: &mut std::collections::HashMap<BwChunkPos, i32>,
    edits: &mut Vec<BlockEdit>,
    affected: &mut std::collections::BTreeSet<BwChunkPos>,
) -> Result<(), String> {
    let single=[World3dSelection::from_corners(request.dimension,request.min,request.max)];
    let regions=if request.regions.is_empty(){&single[..]}else{request.regions.as_slice()};
    for region in regions {
    let min_chunk_x = region.min[0].div_euclid(16);
    let max_chunk_x = region.max[0].div_euclid(16);
    let min_chunk_z = region.min[2].div_euclid(16);
    let max_chunk_z = region.max[2].div_euclid(16);
    for chunk_x in min_chunk_x..=max_chunk_x {
        for chunk_z in min_chunk_z..=max_chunk_z {
            let chunk = BwChunkPos {
                x: chunk_x,
                z: chunk_z,
                dimension: request.dimension,
            };
            let version = request.material.as_ref().and_then(|state|state.version).unwrap_or_else(||
                *version_cache.entry(chunk).or_insert_with(||chunk_block_state_version(world,chunk).unwrap_or(1)));
            let x_start = region.min[0].max(chunk_x * 16);
            let x_end = region.max[0].min(chunk_x * 16 + 15);
            let z_start = region.min[2].max(chunk_z * 16);
            let z_end = region.max[2].min(chunk_z * 16 + 15);
            let material = material_state(request, block_name, version)?;
            let mut chunk_has_edits = false;
            let mut push = |position: BlockPos| {
                edits.push(BlockEdit::new(
                    request.dimension,
                    position,
                    material.clone(),
                ));
                chunk_has_edits = true;
            };
            let positions = (region.min[1]..=region.max[1]).flat_map(|y| {
                (z_start..=z_end).flat_map(move |z| (x_start..=x_end).map(move |x| BlockPos { x, y, z }))
            });
            if let Some(source) = source {
                // Use the authoritative batched reader, not the approximate
                // 3D probe. Its visitor borrows the palette and only matching
                // primary blocks become edits.
                world.for_each_block_state_at(request.dimension, positions, |entry| {
                    if entry.state.is_some_and(|state| state.name == source && !state.semantic_eq(&material)) {
                        push(entry.pos);
                    }
                    Ok(::bedrock_world::BlockStateQueryControl::Continue)
                }).map_err(|error| error.to_string())?;
            } else {
                for p in positions {
                    if shape.contains([p.x, p.y, p.z], region.min, region.max) {
                        push(p);
                    }
                }
            }
            if chunk_has_edits {
                affected.insert(chunk);
            }
        }
    }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum VolumeShape {
    Cuboid,
    Ellipsoid,
}

impl VolumeShape {
    fn contains(self, point: [i32; 3], min: [i32; 3], max: [i32; 3]) -> bool {
        if matches!(self, Self::Cuboid) {
            return true;
        }
        let mut normalized_distance = 0.0_f64;
        for axis in 0..3 {
            let center = (f64::from(min[axis]) + f64::from(max[axis])) * 0.5;
            let radius = ((f64::from(max[axis]) - f64::from(min[axis]) + 1.0) * 0.5).max(0.5);
            let offset = (f64::from(point[axis]) - center) / radius;
            normalized_distance += offset * offset;
        }
        normalized_distance <= 1.0
    }
}

#[cfg(test)]
mod copy_request_tests {
    use super::World3dMapLink;

    #[test]
    fn repeated_copy_requests_wait_for_the_previous_completion() {
        let mut link = World3dMapLink::default();
        assert!(link.try_start_copy());
        assert!(!link.try_start_copy());
        link.clear();
        assert!(!link.try_start_copy());
        link.finish_copy();
        assert!(link.try_start_copy());
    }
}

#[cfg(test)]
#[::std::prelude::v1::test]
fn replacement_plan_only_edits_the_requested_primary_material() {
    use ::bedrock_world::world::{CreateOptions, FlatWorldPlan};
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("replace-fixture");
    FlatWorldPlan::parse(1, 1, "stone*1, dirt*1").unwrap()
        .create_new(&path, CreateOptions::new("replace test", 1)).unwrap();
    let world = BwWorld::open(&path, OpenOptions { read_only: true, ..Default::default() }).unwrap();
    let request = World3dBlockEditRequest {
        regions:Vec::new(), material: None,
        request_id: 1,
        dimension: BwDimension::Overworld,
        min: [0,-64,0],
        max: [3,-62,3],
        kind: World3dBlockEditKind::Replace { source: "minecraft:stone".into(), block_name: "minecraft:glass".into() }
    };
    let mut edits = Vec::new();
    let mut affected = std::collections::BTreeSet::new();
    push_volume_edits(&world,&request,"minecraft:glass",VolumeShape::Cuboid,
        Some("minecraft:stone"),&mut Default::default(),&mut edits,&mut affected).unwrap();
    assert_eq!(edits.len(), 16);
    assert_eq!(affected.len(), 1);
    // The plan did not write a single block; unrelated dirt and air remain
    // outside the exact match and the document's transaction owns any write.
    assert_eq!(world.block_states(BwDimension::Overworld,[BlockPos { x: 0,y:-64,z:0 },BlockPos { x:0,y:-63,z:0 }]).unwrap()
        .into_iter().map(|r| r.state.unwrap().name).collect::<Vec<_>>(), ["minecraft:stone", "minecraft:dirt"]);
}

fn chunk_block_state_version(world: &BwWorld, chunk: BwChunkPos) -> Result<i32, String> {
    let version = if chunk.dimension == BwDimension::Overworld {
        ::bedrock_world::ChunkVersion::New
    } else {
        ::bedrock_world::ChunkVersion::Old
    };
    let (min_subchunk, max_subchunk) = chunk.subchunk_index_range(version);
    for subchunk_y in min_subchunk..=max_subchunk {
        let Ok(Some(subchunk)) = world.subchunk(chunk, subchunk_y, SubChunkDecodeMode::PackedIndices)
        else {
            continue;
        };
        if let ::bedrock_world::SubChunkFormat::Paletted { storages, .. } = subchunk.format {
            for storage in storages {
                for state in storage.states {
                    if let Some(version) = state.version {
                        return Ok(version);
                    }
                }
            }
        }
    }
    Ok(1)
}

#[cfg(all(test, windows))]
#[::std::prelude::v1::test]
#[ignore = "requires an isolated BMCBL test APPDATA directory"]
fn committed_3d_edit_undo_and_redo_restore_authoritative_block() {
    use ::bedrock_world::surface::CancelFlag;
    use ::bedrock_world::world::{CreateOptions, FlatWorldPlan};
    use super::super::map_history::{apply_redo, apply_undo};

    let sandbox = std::path::PathBuf::from(std::env::var_os("BMCBL_EDIT_TEST_PROFILE").expect("isolated test profile"));
    assert!(sandbox.join("edit-probe-only.marker").is_file());
    assert_eq!(std::env::var_os("APPDATA").as_deref(), Some(sandbox.as_os_str()));
    assert!(crate::utils::file_ops::bmcbl_dir().starts_with(&sandbox), "refuse user history");
    let temp = tempfile::tempdir_in(&sandbox).unwrap();
    let path = temp.path().join("history-world");
    FlatWorldPlan::parse(1, 1, "stone*1").unwrap().create_new(&path, CreateOptions::new("history oracle", 1)).unwrap();
    let dim = BwDimension::Overworld;
    let xyz = [8, -64, 8];
    let pos = BlockPos { x: xyz[0], y: xyz[1], z: xyz[2] };
    let chunk = BwChunkPos { x: 0, z: 0, dimension: dim };
    let read_state = || {
        let w = BwWorld::open(&path, OpenOptions { read_only: true, ..Default::default() }).unwrap();
        w.block_states(dim, [pos]).unwrap().pop().unwrap().state.unwrap().name
    };
    let raw_chunk = || {
        let w = BwWorld::open(&path, OpenOptions { read_only: true, ..Default::default() }).unwrap();
        w.chunk(chunk).unwrap().records.into_iter()
            .map(|record| (record.key.encode(), record.value.to_vec()))
            .collect::<std::collections::BTreeMap<_,_>>()
    };
    let original_raw = raw_chunk();
    assert_eq!(read_state(), "minecraft:stone");
    let (invalidation, _) = apply_edit(&path, &World3dBlockEditRequest {
        regions:Vec::new(), material: None,
        request_id: 1, dimension: dim, min: xyz, max: xyz,
        kind: World3dBlockEditKind::Fill { block_name: "minecraft:dirt".into() },
    }).unwrap();
    assert_eq!(invalidation.block_extent(), Some((xyz, xyz)));
    assert_eq!(invalidation.affected_chunks().iter().copied().collect::<Vec<_>>(), vec![chunk]);
    assert_eq!(read_state(), "minecraft:dirt");
    let undo = apply_undo(&path, &CancelFlag::new(), |_| {}).unwrap();
    assert!(undo.affected_chunks.contains(&chunk));
    assert_eq!(read_state(), "minecraft:stone");
    let redo = apply_redo(&path, &CancelFlag::new(), |_| {}).unwrap();
    assert!(redo.affected_chunks.contains(&chunk));
    assert_eq!(read_state(), "minecraft:dirt");

    let read_three = || {
        let w = BwWorld::open(&path, OpenOptions { read_only: true, ..Default::default() }).unwrap();
        w.block_states(dim, [BlockPos { x: 6, y: -64, z: 8 }, pos, BlockPos { x: 10, y: -64, z: 8 }])
            .unwrap().into_iter().map(|r| r.state.unwrap().name).collect::<Vec<_>>()
    };
    let (stroke, _) = apply_edit(&path, &World3dBlockEditRequest {
        regions:Vec::new(), material: None,
        request_id: 2, dimension: dim, min: [6,-64,8], max: [10,-64,8],
        kind: World3dBlockEditKind::Stroke {
            positions: vec![[6,-64,8],[10,-64,8],[6,-64,8]],
            block_name: "minecraft:glass".into(),
        },
    }).unwrap();
    assert_eq!(stroke.block_extent(), Some(([6,-64,8],[10,-64,8])));
    assert_eq!(read_three(), ["minecraft:glass","minecraft:dirt","minecraft:glass"]);
    let entries = super::super::map_history::list_history(&path).unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries[0].label.contains("minecraft:glass"), "latest stroke was not selected first");
    // Observe the actual persisted entry order, without changing timestamps
    // or injecting delays to hide the same-second regression.
    let history_dir = super::super::map_history::history_dir(&path);
    let orders = entries.iter().map(|entry| {
        let json: serde_json::Value = serde_json::from_slice(&std::fs::read(
            history_dir.join(&entry.id).join("entry.json")
        ).unwrap()).unwrap();
        (entry.timestamp_secs, json["orderMicros"].as_u64().unwrap())
    }).collect::<Vec<_>>();
    assert!(orders[0].1 > orders[1].1);
    eprintln!("history order: same_second={} ordered={:?}", orders[0].0 == orders[1].0, orders);
    apply_undo(&path, &CancelFlag::new(), |_| {}).unwrap();
    assert_eq!(read_three(), ["minecraft:stone","minecraft:dirt","minecraft:stone"]);
    apply_redo(&path, &CancelFlag::new(), |_| {}).unwrap();
    let (_, _) = apply_edit(&path, &World3dBlockEditRequest {
        regions:Vec::new(), material: None,
        request_id: 3, dimension: dim, min: [6,-64,8], max: [10,-64,8],
        kind: World3dBlockEditKind::Replace {
            source: "minecraft:glass".into(), block_name: "minecraft:oak_planks".into(),
        },
    }).unwrap();
    assert_eq!(read_three(), ["minecraft:oak_planks","minecraft:dirt","minecraft:oak_planks"]);
    apply_undo(&path, &CancelFlag::new(), |_| {}).unwrap();
    assert_eq!(read_three(), ["minecraft:glass","minecraft:dirt","minecraft:glass"]);
    apply_redo(&path, &CancelFlag::new(), |_| {}).unwrap();
    assert_eq!(read_three(), ["minecraft:oak_planks","minecraft:dirt","minecraft:oak_planks"]);

    let edited_raw = raw_chunk();
    // Undo multiple edits (all fast enough to share a wall-clock second),
    // then redo in strict reverse UNDO order.
    apply_undo(&path, &CancelFlag::new(), |_| {}).unwrap();
    assert_eq!(read_three(), ["minecraft:glass","minecraft:dirt","minecraft:glass"]);
    apply_undo(&path, &CancelFlag::new(), |_| {}).unwrap();
    assert_eq!(read_three(), ["minecraft:stone","minecraft:dirt","minecraft:stone"]);
    apply_undo(&path, &CancelFlag::new(), |_| {}).unwrap();
    assert_eq!(read_three(), ["minecraft:stone","minecraft:stone","minecraft:stone"]);
    assert_eq!(raw_chunk(), original_raw, "all original raw chunk records must match after 3 undos");
    apply_redo(&path, &CancelFlag::new(), |_| {}).unwrap();
    assert_eq!(read_three(), ["minecraft:stone","minecraft:dirt","minecraft:stone"]);
    apply_redo(&path, &CancelFlag::new(), |_| {}).unwrap();
    assert_eq!(read_three(), ["minecraft:glass","minecraft:dirt","minecraft:glass"]);
    apply_redo(&path, &CancelFlag::new(), |_| {}).unwrap();
    assert_eq!(read_three(), ["minecraft:oak_planks","minecraft:dirt","minecraft:oak_planks"]);

    assert_eq!(raw_chunk(), edited_raw, "all final raw chunk records must match after 3 redos");
    // A new stroke after Undo supersedes the old redo stack, not its records.
    apply_undo(&path, &CancelFlag::new(), |_| {}).unwrap();
    let fresh = [6,-64,8];
    apply_edit(&path, &World3dBlockEditRequest {
        regions:Vec::new(), material: None,
        request_id: 4, dimension: dim, min: fresh, max: fresh,
        kind: World3dBlockEditKind::Stroke {
            positions: vec![fresh], block_name: "minecraft:glowstone".into(),
        },
    }).unwrap();
    assert_eq!(read_three(), ["minecraft:glowstone","minecraft:dirt","minecraft:glass"]);
    assert!(apply_redo(&path, &CancelFlag::new(), |_| {}).is_err());
    apply_undo(&path, &CancelFlag::new(), |_| {}).unwrap();
    assert_eq!(read_three(), ["minecraft:glass","minecraft:dirt","minecraft:glass"]);
    apply_redo(&path, &CancelFlag::new(), |_| {}).unwrap();
    assert_eq!(read_three(), ["minecraft:glowstone","minecraft:dirt","minecraft:glass"]);
    assert!(apply_redo(&path, &CancelFlag::new(), |_| {}).is_err());

    // The authoritative guard must still reject a genuinely external write.
    {
        let w = BwWorld::open(&path, OpenOptions { read_only: false, ..Default::default() }).unwrap();
        let guard = WriteGuard::confirmed(path.clone(), "isolated history external-write oracle");
        let version = chunk_block_state_version(&w, chunk).unwrap();
        apply_block_edits(&w, &[BlockEdit::new(dim, BlockPos { x:6,y:-64,z:8 }, BlockState {
            name: "minecraft:sand".into(), states: Default::default(), version: Some(version),
        })], &guard, BlockEditOptions::default()).unwrap();
    }
    let external_raw = raw_chunk();
    let conflict = apply_undo(&path, &CancelFlag::new(), |_| {}).unwrap_err();
    assert!(conflict.contains("storage source changed"), "{conflict}");
    assert_eq!(read_three(), ["minecraft:sand","minecraft:dirt","minecraft:glass"]);
    assert_eq!(raw_chunk(), external_raw, "failed precondition must not alter any raw record");

    // Pending undo/redo publication must also block the 2D height tools.
    std::fs::write(history_dir.join("pending-status.json"), b"{}").unwrap();
    for kind in [
        World3dBlockEditKind::Clear,
        World3dBlockEditKind::Fill { block_name: "minecraft:stone".into() },
    ] {
        let attempt = apply_edit(&path, &World3dBlockEditRequest {
            regions: Vec::new(), material: None, request_id: 0, dimension: dim,
            min: xyz, max: xyz, kind,
        });
        assert!(attempt.is_err());
        assert_eq!(raw_chunk(), external_raw, "blocked height edit must not write any records");
    }
}

#[cfg(all(test, windows))]
#[::std::prelude::v1::test]
#[ignore = "requires an isolated BMCBL test APPDATA directory"]
fn selected_catalog_material_survives_fill_stroke_and_replace() {
    use ::bedrock_world::world::{CreateOptions,FlatWorldPlan};
    use super::super::block_catalog::BlockCatalog;
    let sandbox=std::path::PathBuf::from(std::env::var_os("BMCBL_EDIT_TEST_PROFILE").expect("isolated test profile"));
    assert!(sandbox.join("edit-probe-only.marker").is_file());
    assert_eq!(std::env::var_os("APPDATA").as_deref(),Some(sandbox.as_os_str()));
    assert!(crate::utils::file_ops::bmcbl_dir().starts_with(&sandbox));
    let temp=tempfile::tempdir_in(&sandbox).unwrap();
    let path=temp.path().join("typed-world");
    let mut options=CreateOptions::new("typed material oracle",1);
    options.last_opened_with_version=Some([1,26,40,5,0]);
    FlatWorldPlan::parse(1,1,"stone*1").unwrap().create_new(&path,options).unwrap();
    let pack=path.join("behavior_packs/test");
    std::fs::create_dir_all(pack.join("blocks")).unwrap();
    let uuid="12345678-1234-1234-1234-123456789abc";
    std::fs::write(pack.join("manifest.json"),serde_json::json!({"header":{"uuid":uuid,"version":[1,0,0]},"modules":[{"type":"data"}]}).to_string()).unwrap();
    std::fs::write(pack.join("blocks/lamp.json"),serde_json::json!({"minecraft:block":{"description":{"identifier":"oracle:lamp","states":{"oracle:lit":[true,false]}}}}).to_string()).unwrap();
    std::fs::write(path.join("world_behavior_packs.json"),serde_json::json!([{"pack_id":uuid,"version":[1,0,0]}]).to_string()).unwrap();
    let catalog=BlockCatalog::shared(&path,&[]);
    let stair=catalog.entries[catalog.exact("oak_stairs").unwrap()].variants().pop().unwrap();
    let lamp=catalog.entries[catalog.exact("oracle:lamp").unwrap()].variants().pop().unwrap();
    assert!(!stair.states.is_empty() && lamp.states["oracle:lit"]==::bedrock_world::NbtTag::Byte(1));
    let dim=BwDimension::Overworld;
    let a=[4,-64,4]; let b=[5,-64,4];let c=[6,-64,4];
    let read=||{
        let world=BwWorld::open(&path,OpenOptions {read_only:true,..Default::default()}).unwrap();
        world.block_states(dim,[a,b,c].map(|p|BlockPos{x:p[0],y:p[1],z:p[2]})).unwrap().into_iter().map(|r|r.state.unwrap()).collect::<Vec<_>>()
    };
    apply_edit(&path,&World3dBlockEditRequest{
        regions:Vec::new(), request_id:0,dimension:dim,min:a,max:b,kind:World3dBlockEditKind::Fill{block_name:stair.name.clone()},material:Some(stair.clone())
    }).unwrap();
    let states=read();
    assert_eq!(&states[0],&stair);assert_eq!(&states[1],&stair);assert_eq!(states[2].name,"minecraft:stone");
    apply_edit(&path,&World3dBlockEditRequest{
        regions:Vec::new(), request_id:2,dimension:dim,min:b,max:c,kind:World3dBlockEditKind::Stroke{positions:vec![b,c],block_name:lamp.name.clone()},material:Some(lamp.clone())
    }).unwrap();
    let states=read();
    assert_eq!(&states[0],&stair);assert!(states[1].semantic_eq(&lamp)&&states[2].semantic_eq(&lamp));
    assert!(states[1].version.is_some_and(|version|version>1));
    apply_edit(&path,&World3dBlockEditRequest{
        regions:Vec::new(), request_id:3,dimension:dim,min:a,max:c,kind:World3dBlockEditKind::Replace{source:lamp.name.clone(),block_name:stair.name.clone()},material:Some(stair.clone())
    }).unwrap();
    assert_eq!(read(),vec![stair.clone(),stair.clone(),stair.clone()]);
    let invalid=World3dBlockEditRequest{regions:Vec::new(), request_id:4,dimension:dim,min:a,max:c,kind:World3dBlockEditKind::Fill{block_name:"oracle:unknown".into()},material:Some(stair.clone())};
    assert!(apply_edit(&path,&invalid).is_err());
    assert_eq!(read(),vec![stair.clone(),stair.clone(),stair.clone()]);
    // Noncontiguous union with an overlapping box: preserve the unselected
    // middle block and make a single undo entry from one world transaction.
    let (invalidation,_)=apply_edit(&path,&World3dBlockEditRequest{
        request_id:5,dimension:dim,min:a,max:c,kind:World3dBlockEditKind::Fill{block_name:lamp.name.clone()},material:Some(lamp.clone()),
        regions:vec![World3dSelection::from_corners(dim,a,a),World3dSelection::from_corners(dim,c,c),World3dSelection::from_corners(dim,a,a)]
    }).unwrap();
    let states=read();
    assert!(states[0].semantic_eq(&lamp) && states[2].semantic_eq(&lamp));
    assert_eq!(states[1],stair);
    let _=invalidation;
    use super::super::map_history::apply_undo;
    use ::bedrock_world::surface::CancelFlag;
    apply_undo(&path,&CancelFlag::new(),|_|{}).unwrap();
    assert_eq!(read(),vec![stair.clone(),stair.clone(),stair]);
}
