use gpui::{App, AppContext as _, BorrowAppContext as _, Entity, Global, Window};
use std::path::PathBuf;

use crate::launch::ImportLaunchContext;
use crate::ui::components::modal::DismissHandle;
use crate::ui::window::import::ImportWindowView;
use crate::ui::window::import::{AssetImportPicker, ImportWindowTarget, view::ImportPresentation};

#[derive(Default)]
pub struct AssetChangeState {
    pub paths: Option<std::sync::Arc<[PathBuf]>>,
}

impl Global for AssetChangeState {}

#[derive(Clone)]
pub struct ImportOverlayEntry {
    pub view: Entity<ImportWindowView>,
    pub dismiss: DismissHandle,
    pub owner_window_id: u64,
}

#[derive(Default)]
pub struct ImportOverlayState {
    pub active: Option<ImportOverlayEntry>,
    pub(crate) plugin: Option<crate::ui::window::import::plugin::Sheet>,
    pub(crate) version: Option<crate::ui::window::import::PackageSheet>,
}

impl Global for ImportOverlayState {}

impl ImportOverlayState {
    pub(crate) fn entity_in(&self, owner: u64) -> Option<gpui::EntityId> {
        self.plugin.as_ref().filter(|entry| entry.owner == owner).map(|entry| entry.review.entity_id())
            .or_else(|| self.version.as_ref().filter(|entry| entry.owner_window_id == owner)
            .map(|entry| entry.view.entity_id()))
            .or_else(|| self.active.as_ref().filter(|entry| entry.owner_window_id == owner)
                .map(|entry| entry.view.entity_id()))
    }
}

pub(crate) fn publish_asset_changes(paths: Option<std::sync::Arc<[PathBuf]>>, cx: &mut App) {
    cx.update_global(|state: &mut AssetChangeState, _cx| {
        state.paths = paths;
    });
}

pub fn show_import_overlay(
    import_context: ImportLaunchContext,
    target: ImportWindowTarget,
    window: &mut Window,
    cx: &mut App,
) {
    show_import_overlay_batch(vec![import_context.file_path], target, window, cx);
}

pub fn show_import_overlay_batch(
    file_paths: Vec<PathBuf>,
    target: ImportWindowTarget,
    window: &mut Window,
    cx: &mut App,
) {
    if !file_paths.is_empty() {
        mount_import_sheet(file_paths, target, None, window, cx);
    }
}

pub(crate) fn show_import_picker_sheet(
    picker: AssetImportPicker,
    target: ImportWindowTarget,
    window: &mut Window,
    cx: &mut App,
) {
    mount_import_sheet(Vec::new(), target, Some(picker), window, cx);
}

fn mount_import_sheet(
    file_paths: Vec<PathBuf>,
    target: ImportWindowTarget,
    picker: Option<AssetImportPicker>,
    window: &mut Window,
    cx: &mut App,
) {
    let owner_window_id = window.window_handle().window_id().as_u64();
    if cx.global::<ImportOverlayState>().plugin.is_some() { return; }
    // A dropdown from the page underneath must not survive into a newly opened Import modal,
    // but dropdowns belonging to other windows are independent.
    cx.update_global(
        |overlay: &mut crate::ui::components::dropdown::DropdownOverlayState, _cx| {
            overlay.clear_for_window(owner_window_id);
        },
    );

    // Some native backends can deliver one OS multi-selection as several logical drops.
    // Merge those paths into the already mounted import view instead of replacing the active
    // overlay and losing the files parsed by the previous event.
    let active_view = cx.try_global::<ImportOverlayState>().and_then(|state| {
        state.active.as_ref().and_then(|entry| {
            (entry.owner_window_id == owner_window_id).then(|| entry.view.clone())
        })
    });
    if let Some(active_view) = active_view {
        let _ = active_view.update(cx, |view, cx| view.append_paths(file_paths, cx));
        return;
    }

    let view = cx.new(|cx| {
        let mut view = ImportWindowView::new_batch(file_paths, target, ImportPresentation::Overlay, window, cx);
        view.use_picker(picker);
        view
    });
    let entry = ImportOverlayEntry {
        view,
        dismiss: DismissHandle::new(),
        owner_window_id,
    };
    cx.update_global(|state: &mut ImportOverlayState, _cx| {
        state.version = None;
        state.active = Some(entry);
    });
}

pub fn dismiss_import_overlay(cx: &mut App) {
    let dismiss = cx
        .try_global::<ImportOverlayState>()
        .and_then(|state| {
            state.plugin.as_ref().map(|entry| entry.dismiss.clone())
                .or_else(|| state.version.as_ref().map(|entry| entry.dismiss.clone()))
                .or_else(|| state.active.as_ref().map(|entry| entry.dismiss.clone()))
        });
    if let Some(dismiss) = dismiss {
        dismiss.dismiss(cx);
    }
}

pub fn clear_import_overlay(cx: &mut App) {
    let owner_window_id = cx
        .try_global::<ImportOverlayState>()
        .and_then(|state| {
            state.plugin.as_ref().map(|entry| entry.owner)
                .or_else(|| state.version.as_ref().map(|entry| entry.owner_window_id))
                .or_else(|| state.active.as_ref().map(|entry| entry.owner_window_id))
        });
    if let Some(owner_window_id) = owner_window_id {
        cx.update_global(
            |overlay: &mut crate::ui::components::dropdown::DropdownOverlayState, _cx| {
                overlay.clear_for_window(owner_window_id);
            },
        );
    }
    cx.update_global(|state: &mut ImportOverlayState, _cx| {
        state.active = None;
        state.version = None;
        state.plugin = None;
    });
}
