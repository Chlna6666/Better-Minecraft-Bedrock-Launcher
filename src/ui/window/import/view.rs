use super::compatibility;
use crate::core::minecraft::assets::{
    CheckImportRequest, ImportAssetsRequest, check_import_conflict,
    discard_import_inspection_result, start_import_assets_task, start_import_inspection_task,
    take_import_inspection_result,
};
use crate::core::minecraft::import::compatibility::{Requirements, Version};
use crate::core::minecraft::import::{
    ImportCheckResult, PackagePreview, PreviewIconData, PreviewImageFormat, WorldPackReference,
};
use crate::core::minecraft::paths::{BuildType, Edition};
use crate::core::minecraft::remote_versions::RemoteMinecraftVersion;
use crate::core::version::launch_versions::{LaunchVersionEntry, folder_matches};
use crate::launch::ImportLaunchContext;
use crate::ui::components::dropdown::{self, Dropdown, DropdownOption};
use crate::ui::components::minecraft_text::MinecraftFormattedText;
use crate::ui::components::scroll::{ScrollableElement, Scrollbar};
use crate::ui::components::toast;
use crate::ui::hooks::launcher;
use crate::ui::hooks::launcher::{LaunchVersionDescriptor, LauncherSnapshot};
use crate::ui::hooks::local_versions::{
    VersionRefresh, build_type, edition, enable_isolation, ensure_loaded, primary_label, snapshot,
    target_root_path,
};
use crate::ui::state::i18n::I18n;
#[cfg(target_os = "windows")]
use crate::ui::state::launch_prereq::LaunchPrereqState;
use crate::ui::state::launcher::LauncherState;
use crate::ui::state::local_versions::LocalVersionsState;
use crate::ui::state::theme::ThemeState;
use crate::ui::theme::ThemeColors;
use crate::ui::window::import::ImportWindowTarget;
use futures_util::future::join_all;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui::{InteractiveElement, ParentElement, Styled};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

mod download;

const IMPORT_WINDOW_COMPACT_WIDTH_PX: f32 = 420.0;
const IMPORT_WINDOW_TWO_COLUMN_WIDTH_PX: f32 = 900.0;
const IMPORT_BREAKPOINT_HYSTERESIS_PX: f32 = 8.0;

/// Schmitt-trigger responsive switch: a client size may oscillate by a pixel
/// around a breakpoint while dragging. Geometry remains current; only the
/// discrete responsive mode has a small hysteresis band.
fn responsive_at_least(width: f32, boundary: f32, previous: bool) -> bool {
    if !width.is_finite() {
        return previous;
    }
    if previous {
        width >= boundary - IMPORT_BREAKPOINT_HYSTERESIS_PX
    } else {
        width >= boundary + IMPORT_BREAKPOINT_HYSTERESIS_PX
    }
}

fn responsive_at_most(width: f32, boundary: f32, previous: bool) -> bool {
    if !width.is_finite() {
        return previous;
    }
    if previous {
        width <= boundary + IMPORT_BREAKPOINT_HYSTERESIS_PX
    } else {
        width <= boundary - IMPORT_BREAKPOINT_HYSTERESIS_PX
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StatusKind {
    Error,
    Success,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImportPresentation {
    Window,
    Overlay,
}

#[derive(Clone)]
struct ImportFilePreview {
    path: PathBuf,
    preview: Option<PackagePreview>,
    error: Option<SharedString>,
}

impl ImportFilePreview {
    fn ready(&self) -> bool {
        self.error.is_none() && self.preview.as_ref().is_some_and(|preview| preview.valid)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ImportTargetSignature {
    folder: SharedString,
    instance_path: Arc<str>,
    data_root: Option<SharedString>,
    player_id: Option<String>,
    build_type: BuildType,
    edition: Edition,
    isolated: bool,
    catalog_generation: u64,
    snapshot_revision: u64,
}

struct ImportPreflight {
    target: ImportTargetSignature,
    files: Vec<PathBuf>,
    launch: Option<LaunchVersionDescriptor>,
}

impl ImportPreflight {
    fn matches_current(&self, target: Option<&ImportTargetSignature>, files: &[PathBuf]) -> bool {
        target == Some(&self.target) && files == self.files.as_slice()
    }
}

struct ImportConflictReview {
    preflight: ImportPreflight,
    conflicts: Vec<ImportCheckResult>,
    overwrite: bool,
    shared_fallback: bool,
}

impl ImportConflictReview {
    fn confirmation_blocked(&self) -> bool {
        blocks_shared_fallback(self.preflight.files.len(), self.overwrite, self.shared_fallback)
    }
}

fn blocks_shared_fallback(file_count: usize, overwrite: bool, shared_fallback: bool) -> bool {
    // These flags apply to every file, not just entries mentioned in the
    // review. The original preflight did not authorize replacement in Shared.
    shared_fallback && (file_count != 1 || overwrite)
}

fn extend_unique_import_paths(
    paths: &mut Vec<PathBuf>,
    incoming: impl IntoIterator<Item = PathBuf>,
) -> bool {
    let mut changed = false;
    for path in incoming {
        if !paths.iter().any(|existing| existing == &path) {
            paths.push(path);
            changed = true;
        }
    }
    changed
}

pub struct ImportWindowView {
    window_id: Option<u64>,
    presentation: ImportPresentation,
    import_context: ImportLaunchContext,
    file_paths: Vec<PathBuf>,
    sheet_picker: Option<super::AssetImportPicker>,
    batch_previews: Vec<ImportFilePreview>,
    preview_index: Option<usize>,
    target: ImportWindowTarget,
    selected_folder: Option<SharedString>,
    selection_is_manual: bool,
    requirements: Requirements,
    content_scroll: ScrollHandle,
    instance_scroll: ScrollHandle,
    download_lookup: Option<Task<()>>,
    download_target: Option<Result<(RemoteMinecraftVersion, Version), SharedString>>,
    status: Option<(StatusKind, SharedString)>,
    conflict_review: Option<ImportConflictReview>,
    is_inspecting: bool,
    inspect_task_id: Option<String>,
    is_importing: bool,
    close_after_launch_completion: bool,
    launch_completion_close_scheduled: bool,
    launcher_snapshot: LauncherSnapshot,
    titlebar_gesture: crate::ui::window::chrome::TitlebarGesture,
    window_focus: FocusHandle,
    two_column_layout: bool,
    header_compact_controls: bool,
    show_file_locations: bool,
    _subscriptions: Vec<Subscription>,
}

impl ImportWindowView {
    pub fn new(
        import_context: ImportLaunchContext,
        target: ImportWindowTarget,
        presentation: ImportPresentation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let file_paths = vec![import_context.file_path.clone()];
        Self::build(import_context, file_paths, target, presentation, window, cx)
    }

    pub fn new_batch(
        file_paths: Vec<PathBuf>,
        target: ImportWindowTarget,
        presentation: ImportPresentation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut unique_paths = Vec::with_capacity(file_paths.len());
        extend_unique_import_paths(&mut unique_paths, file_paths);
        let file_paths = unique_paths;
        let primary = file_paths
            .first()
            .cloned()
            .unwrap_or_else(|| PathBuf::from("unknown-import"));
        Self::build(
            ImportLaunchContext { file_path: primary },
            file_paths,
            target,
            presentation,
            window,
            cx,
        )
    }

    fn build(
        import_context: ImportLaunchContext,
        file_paths: Vec<PathBuf>,
        target: ImportWindowTarget,
        presentation: ImportPresentation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        ensure_loaded(VersionRefresh::IfNeeded, cx);
        let local_versions = cx.global::<LocalVersionsState>();
        let mut local_versions_signature = (
            local_versions.catalog_generation,
            local_versions.snapshot_revision,
            local_versions.loaded,
            local_versions.loading,
            local_versions.loading_force_refresh,
            local_versions.refresh_pending,
            local_versions.error.clone(),
        );
        let launcher_snapshot = launcher::snapshot(cx);
        let mut subscriptions = vec![
            cx.observe_global::<LocalVersionsState>(move |this, cx| {
                let state = cx.global::<LocalVersionsState>();
                let next_signature = (
                    state.catalog_generation,
                    state.snapshot_revision,
                    state.loaded,
                    state.loading,
                    state.loading_force_refresh,
                    state.refresh_pending,
                    state.error.clone(),
                );
                if local_versions_signature != next_signature {
                    local_versions_signature = next_signature;
                    this.sync_selected_folder(cx);
                    cx.notify();
                }
            }),
            cx.observe_global::<ThemeState>(|_, cx| {
                cx.notify();
            }),
            cx.observe_global::<LauncherState>(|this, cx| {
                let next = launcher::snapshot(cx);
                let changed = launcher::snapshot_changed(&this.launcher_snapshot, &next);
                let modal_was_visible = this.launcher_snapshot.show_modal;
                if changed {
                    this.launcher_snapshot = next;
                }
                if changed
                    && ((this.presentation == ImportPresentation::Window
                        && (modal_was_visible || this.launcher_snapshot.show_modal))
                        || this.close_after_launch_completion)
                {
                    cx.notify();
                }
            }),
        ];
        if presentation == ImportPresentation::Window {
            let owner_window_id = window.window_handle().window_id().as_u64();
            let mut dropdown_revision = cx
                .global::<dropdown::DropdownOverlayState>()
                .revision_for_window(owner_window_id);
            subscriptions.push(cx.observe_global::<dropdown::DropdownOverlayState>(
                move |_, cx| {
                    let revision = cx
                        .global::<dropdown::DropdownOverlayState>()
                        .revision_for_window(owner_window_id);
                    if dropdown_revision != revision {
                        dropdown_revision = revision;
                        cx.notify();
                    }
                },
            ));
            let toast_window_id = gpui::WindowId::from(owner_window_id);
            let mut toast_revision =
                toast::window_content_revision(toast_window_id, cx.global::<toast::ToastState>());
            subscriptions.push(cx.observe_global::<toast::ToastState>(move |_, cx| {
                let next_revision = toast::window_content_revision(
                    toast_window_id,
                    cx.global::<toast::ToastState>(),
                );
                if toast_revision != next_revision {
                    toast_revision = next_revision;
                    cx.notify();
                }
            }));
            subscriptions.push(cx.observe_global_in::<I18n>(window, |_this, window, cx| {
                window.set_title(t!("Import.title").as_ref());
                cx.notify();
            }));
        } else {
            subscriptions.push(cx.observe_global::<I18n>(|_, cx| {
                cx.notify();
            }));
        }
        #[cfg(target_os = "windows")]
        if presentation == ImportPresentation::Window {
            subscriptions.push(cx.observe_global::<LaunchPrereqState>(|_, cx| cx.notify()));
        }

        let initial_window_width = window.bounds().size.width / px(1.0);
        let initial_content_width = if presentation == ImportPresentation::Overlay {
            initial_window_width.min(super::IMPORT_SHEET_WIDTH_PX)
        } else {
            initial_window_width
        };
        let initial_header_width = initial_content_width;
        let window_focus = cx.focus_handle();
        if presentation == ImportPresentation::Window {
            let initial_focus = window_focus.clone();
            window.defer(cx, move |window, cx| {
                if window.focused(cx).is_none() {
                    window.focus(&initial_focus, cx);
                }
            });
        }
        let mut this = Self {
            window_id: None,
            presentation,
            import_context,
            file_paths,
            sheet_picker: None,
            batch_previews: Vec::new(),
            preview_index: None,
            selected_folder: target.version_folder.clone(),
            selection_is_manual: false,
            requirements: Requirements::default(),
            content_scroll: ScrollHandle::new(),
            instance_scroll: ScrollHandle::new(),
            download_lookup: None,
            download_target: None,
            target,
            status: None,
            conflict_review: None,
            is_inspecting: false,
            inspect_task_id: None,
            is_importing: false,
            close_after_launch_completion: false,
            launch_completion_close_scheduled: false,
            launcher_snapshot,
            titlebar_gesture: crate::ui::window::chrome::TitlebarGesture::default(),
            two_column_layout: initial_content_width >= IMPORT_WINDOW_TWO_COLUMN_WIDTH_PX,
            window_focus,
            header_compact_controls: initial_header_width <= IMPORT_WINDOW_COMPACT_WIDTH_PX,
            show_file_locations: false,
            _subscriptions: subscriptions,
        };
        this.sync_selected_folder(cx);
        if !this.file_paths.is_empty() {
            this.inspect_file(cx);
        }
        this
    }

    fn sync_selected_folder(&mut self, cx: &mut Context<Self>) {
        if self.import_selection_frozen() {
            return;
        }
        let snapshot = snapshot(cx);

        if self.target.lock_version {
            if let Some(target) = self.target.version_folder.as_ref()
                && let Some(version) = snapshot
                    .versions
                    .iter()
                    .find(|version| folder_matches(version.folder.as_ref(), target.as_ref()))
            {
                self.selected_folder = Some(SharedString::from(version.folder.clone()));
            }
            return;
        }

        if self.needs_download(&snapshot) {
            self.resolve_download(cx);
        }
        let ordered = compatibility::ordered_instances(self.requirements, &snapshot.versions);
        let download_available = self.suggested_download(&snapshot).is_some();
        if self.selection_is_manual {
            if let Some(selected) = selected_launch_version(self, &snapshot)
                && let Some(target) = ordered
                    .iter()
                    .find(|instance| compatibility::same_target(selected, instance))
            {
                self.selected_folder = Some(SharedString::from(target.folder.clone()));
                return;
            }
            if self.selected_folder.is_none() && download_available {
                return;
            }
        }
        self.selection_is_manual = false;
        self.selected_folder = ordered
            .first()
            .filter(|version| {
                self.requirements
                    .matches_preferred(compatibility::game_version(version))
                    || (!download_available && self.download_lookup.is_none())
            })
            .map(|version| SharedString::from(version.folder.clone()));
    }

    fn inspect_file(&mut self, cx: &mut Context<Self>) {
        if let Some(previous_task_id) = self.inspect_task_id.take() {
            crate::tasks::task_manager::cancel_task(&previous_task_id);
        }

        self.is_inspecting = true;
        self.preview_index = None;
        self.batch_previews.clear();
        self.requirements = Requirements::default();
        self.download_lookup = None;
        self.download_target = None;
        self.status = None;

        let file_paths = self.file_paths.clone();
        let locale = cx.global::<I18n>().locale().code().to_string();
        let file_count = file_paths.len();
        let task_id = match start_import_inspection_task(file_paths, Some(locale.clone())) {
            Ok(task_id) => task_id,
            Err(error) => {
                self.is_inspecting = false;
                let message = SharedString::from(error);
                toast::error(cx, message.clone());
                self.status = Some((StatusKind::Error, message));
                cx.notify();
                return;
            }
        };

        debug!(
            "Import window registered inspection task: files={}, locale={}, task_id={}",
            file_count, locale, task_id
        );
        self.inspect_task_id = Some(task_id.clone());

        let observed_task_id = task_id.clone();
        let terminal = gpui_tokio::Tokio::spawn_result(cx, async move {
            crate::tasks::task_manager::wait_for_task(&observed_task_id)
                .await
                .map_err(anyhow::Error::msg)
        });

        cx.spawn(async move |handle, cx| {
            let terminal = terminal.await;
            handle.update(cx, |this, cx| {
                if this.inspect_task_id.as_deref() != Some(task_id.as_str()) {
                    discard_import_inspection_result(&task_id);
                    return;
                }

                this.inspect_task_id = None;
                this.is_inspecting = false;

                let snapshot = match terminal {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        let message =
                            t!("Import.parse_task_failed", error = error.to_string());
                        toast::error(cx, message.clone());
                        this.status = Some((StatusKind::Error, message));
                        cx.notify();
                        return;
                    }
                };

                if snapshot.status.as_ref() != "completed" {
                    discard_import_inspection_result(&task_id);
                    let message = snapshot
                        .message
                        .as_ref()
                        .map(|message| SharedString::from(message.to_string()))
                        .unwrap_or_else(|| t!("Import.preview_unavailable"));
                    if snapshot.status.as_ref() != "cancelled" {
                        toast::error(cx, message.clone());
                    }
                    this.status = Some((StatusKind::Error, message));
                    cx.notify();
                    return;
                }

                let Some(results) = take_import_inspection_result(&task_id) else {
                    let message = t!("Import.preview_unavailable");
                    toast::error(cx, message.clone());
                    this.status = Some((StatusKind::Error, message));
                    cx.notify();
                    return;
                };

                let total = results.len();
                let mut failed = 0usize;
                let mut preview_index = None;
                let mut entries = Vec::with_capacity(total);

                for inspection in results {
                    let path = inspection.path;
                    let path_text = path.display().to_string();
                    match inspection.result {
                        Ok(preview) => {
                            if preview.valid {
                                this.requirements.include(&preview);
                            }
                            debug!(
                                "Import window inspect success: path={}, name={}, kind={}, valid={}",
                                path_text, preview.name, preview.kind, preview.valid
                            );
                            if preview_index.is_none() {
                                preview_index = Some(entries.len());
                            }
                            entries.push(ImportFilePreview {
                                path,
                                preview: Some(preview),
                                error: None,
                            });
                        }
                        Err(error) => {
                            failed = failed.saturating_add(1);
                            warn!(
                                "Import window inspect failed: path={}, locale={}, error={}",
                                path_text, locale, error
                            );
                            entries.push(ImportFilePreview {
                                path,
                                preview: None,
                                error: Some(SharedString::from(error)),
                            });
                        }
                    }
                }

                this.preview_index = preview_index;
                this.batch_previews = entries;
                this.sync_selected_folder(cx);
                if failed > 0 {
                    let message = if total == 1 {
                        this.batch_previews
                            .first()
                            .and_then(|entry| entry.error.clone())
                            .unwrap_or_else(|| t!("Import.preview_unavailable"))
                    } else {
                        t!(
                            "Import.batch_inspect_failed",
                            failed = &failed.to_string(),
                            total = &total.to_string()
                        )
                    };
                    toast::error(cx, message.clone());
                    this.status = Some((StatusKind::Error, message));
                }
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(crate) fn use_picker(&mut self, picker: Option<super::AssetImportPicker>) {
        self.sheet_picker = picker;
    }

    fn pick_sheet_assets(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self.sheet_picker else { return };
        if self.import_selection_frozen() {
            return;
        }
        let handle = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let paths = crate::utils::file_picker::pick_file_paths(
                window, picker.filter_name, picker.extensions,
            ).into_iter().map(PathBuf::from).collect();
            let _ = handle.update(cx, |view, cx| view.append_paths(paths, cx));
        });
    }

    pub(crate) fn append_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.is_importing || self.did_import() || paths.is_empty() {
            return;
        }

        if !extend_unique_import_paths(&mut self.file_paths, paths) {
            return;
        }

        if let Some(primary) = self.file_paths.first().cloned() {
            self.import_context.file_path = primary;
        }
        debug!(
            "Import window merged additional drop paths: files={}",
            self.file_paths.len()
        );
        // A new drop invalidates the earlier batch's confirmation. Never
        // apply its approval to a file that was not part of the review.
        self.conflict_review = None;
        self.inspect_file(cx);
        cx.notify();
    }

    fn remove_batch_file(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        if self.is_importing || self.did_import() || self.conflict_review.is_some()
            || self.file_paths.len() < 2
        {
            return;
        }
        let Some(index) = self.file_paths.iter().position(|entry| entry == path) else {
            return;
        };
        self.file_paths.remove(index);
        self.import_context.file_path = self.file_paths[0].clone();
        self.inspect_file(cx);
        cx.notify();
    }

    fn preview(&self) -> Option<&PackagePreview> {
        self.batch_previews
            .get(self.preview_index?)?
            .preview
            .as_ref()
    }

    fn did_import(&self) -> bool {
        matches!(&self.status, Some((StatusKind::Success, _)))
    }

    fn has_invalid_or_failed_preview(&self) -> bool {
        self.file_paths.is_empty()
            || self.is_inspecting
            || self.batch_previews.len() != self.file_paths.len()
            || self.batch_previews.iter().any(|entry| !entry.ready())
    }

    fn import_selection_frozen(&self) -> bool {
        self.is_importing || self.conflict_review.is_some() || self.did_import()
    }

    fn import_target_signature(
        &self,
        version: &LaunchVersionEntry,
        cx: &App,
    ) -> ImportTargetSignature {
        let local = cx.global::<LocalVersionsState>();
        let folder = SharedString::from(version.folder.clone());
        let player_id = self.target_user_id(&folder);
        ImportTargetSignature {
            folder,
            instance_path: version.path.clone(),
            data_root: target_root_path(version),
            player_id,
            build_type: build_type(version),
            edition: edition(version),
            isolated: enable_isolation(version),
            catalog_generation: local.catalog_generation,
            snapshot_revision: local.snapshot_revision,
        }
    }

    fn preflight_is_current(&self, preflight: &ImportPreflight, cx: &App) -> bool {
        let versions = snapshot(cx);
        let target = selected_launch_version(self, &versions)
            .map(|version| self.import_target_signature(version, cx));
        preflight.matches_current(target.as_ref(), &self.file_paths)
    }

    fn reject_stale_preflight(&mut self, cx: &mut Context<Self>) {
        self.is_importing = false;
        self.conflict_review = None;
        self.status = Some((StatusKind::Error, t!("Import.preflight_changed")));
        self.sync_selected_folder(cx);
        cx.notify();
    }

    fn dismiss_import_review(&mut self, cx: &mut Context<Self>) {
        if self.conflict_review.take().is_some() {
            self.sync_selected_folder(cx);
            cx.notify();
        }
    }

    fn confirm_import_review(&mut self, cx: &mut Context<Self>) {
        if self.is_importing
            || self
                .conflict_review
                .as_ref()
                .is_none_or(ImportConflictReview::confirmation_blocked)
        {
            return;
        }
        if let Some(review) = self.conflict_review.take() {
            self.start_validated_import(
                review.preflight,
                review.overwrite,
                review.shared_fallback,
                cx,
            );
        }
    }

    fn import_now(&mut self, launch: bool, cx: &mut Context<Self>) {
        if self.import_selection_frozen() {
            return;
        }
        if self.has_invalid_or_failed_preview() {
            self.status = Some((StatusKind::Error, t!("Import.batch_invalid_or_unreadable")));
            cx.notify();
            return;
        }

        let versions = snapshot(cx);
        if self.selected_folder.is_none() {
            if self.suggested_download(&versions).is_some() {
                self.start_download(launch, cx);
                return;
            }
            if self.download_lookup.is_some() {
                return;
            }
            self.status = Some((StatusKind::Error, t!("Import.errors.no_selected_version")));
            cx.notify();
            return;
        }
        let Some(version) = selected_launch_version(self, &versions) else {
            self.status = Some((StatusKind::Error, t!("Import.errors.no_target_version")));
            cx.notify();
            return;
        };

        let preflight = ImportPreflight {
            target: self.import_target_signature(version, cx),
            files: self.file_paths.clone(),
            launch: launch.then(|| LaunchVersionDescriptor::from(version)),
        };
        self.is_importing = true;
        self.status = None;
        cx.notify();

        cx.spawn(async move |handle, cx| {
            let target = &preflight.target;
            let checks = preflight.files.iter().map(|file_path| {
                let request = CheckImportRequest {
                    build_type: target.build_type,
                    edition: target.edition,
                    version_name: target.folder.to_string(),
                    enable_isolation: target.isolated,
                    user_id: target.player_id.clone(),
                    file_path: file_path.display().to_string(),
                    allow_shared_fallback: false,
                };
                async move { check_import_conflict(request).await }
            });
            let results = join_all(checks).await;
            handle.update(cx, |this, cx| {
                if !this.preflight_is_current(&preflight, cx) {
                    this.reject_stale_preflight(cx);
                    return;
                }

                let mut conflicts = Vec::new();
                for result in results {
                    match result {
                        Ok(conflict) if !conflict.related_conflicts.is_empty() => {
                            conflicts.extend(conflict.related_conflicts);
                        }
                        Ok(conflict) if conflict.has_conflict => conflicts.push(conflict),
                        Ok(_) => {}
                        Err(error) => {
                            this.is_importing = false;
                            this.status = Some((StatusKind::Error, SharedString::from(error)));
                            cx.notify();
                            return;
                        }
                    }
                }

                if conflicts.is_empty() {
                    this.start_validated_import(preflight, false, false, cx);
                    return;
                }
                let shared_fallback = conflicts.iter().any(|conflict| {
                    conflict.conflict_type.as_deref() == Some("shared_fallback")
                });
                let overwrite = conflicts.iter().any(|conflict| {
                    conflict.conflict_type.as_deref() != Some("shared_fallback")
                });
                this.is_importing = false;
                this.conflict_review = Some(ImportConflictReview {
                    preflight,
                    conflicts,
                    overwrite,
                    shared_fallback,
                });
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    fn start_validated_import(
        &mut self,
        preflight: ImportPreflight,
        overwrite: bool,
        allow_shared_fallback: bool,
        cx: &mut Context<Self>,
    ) {
        // Confirmations carry the reviewed data, never a freshly selected target.
        // Validate and register the job in one UI update with no await between.
        if !self.preflight_is_current(&preflight, cx) {
            self.reject_stale_preflight(cx);
            return;
        }

        let ImportPreflight { target, files, launch } = preflight;
        let file_count = files.len();
        let title = if file_count > 1 {
            t!("Import.content_task_title", count = file_count)
        } else {
            t!("Import.content_task_title_plain")
        };
        self.is_importing = true;
        self.status = None;
        let task_id = match start_import_assets_task(
            ImportAssetsRequest {
                build_type: target.build_type,
                edition: target.edition,
                version_name: target.folder.to_string(),
                enable_isolation: target.isolated,
                user_id: target.player_id,
                file_paths: files.iter().map(|path| path.display().to_string()).collect(),
                overwrite,
                allow_shared_fallback,
            },
            title.to_string(),
        ) {
            Ok(task_id) => task_id,
            Err(error) => {
                self.finish_import_task(Err(error), launch, cx);
                return;
            }
        };
        debug!(
            "Import window registered BMCBL task: files={}, task_id={}, launch_after_import={}",
            file_count, task_id, launch.is_some(),
        );
        cx.notify();
        cx.spawn(async move |handle, cx| {
            let terminal = crate::tasks::task_manager::wait_for_task(&task_id).await;
            handle.update(cx, |this, cx| this.finish_import_task(terminal, launch, cx))?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    fn finish_import_task(
        &mut self,
        terminal: Result<std::sync::Arc<crate::tasks::task_manager::TaskSnapshot>, String>,
        launch_version: Option<LaunchVersionDescriptor>,
        cx: &mut Context<Self>,
    ) {
        self.is_importing = false;
        match terminal {
            Ok(snapshot) if snapshot.status.as_ref() == "completed" => {
                let launch_started = launch_version
                    .and_then(|version| launcher::start(version, cx))
                    .is_some();
                let message = if launch_started {
                    t!("Import.importSuccessLaunching")
                } else {
                    t!("Import.auto_close", message = &t!("Import.importSuccess"))
                };
                toast::success(cx, message.clone());
                self.status = Some((StatusKind::Success, message));
                if launch_started {
                    self.close_after_launch_completion = true;
                    self.launch_completion_close_scheduled = false;
                } else {
                    self.schedule_auto_close(cx);
                }
            }
            Ok(snapshot) => {
                let error = snapshot
                    .message
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| snapshot.status.to_string());
                warn!(
                    "Import window finish failed: task_id={}, status={}, error={}",
                    snapshot.id, snapshot.status, error
                );
                self.close_after_launch_completion = false;
                self.launch_completion_close_scheduled = false;
                toast::error(cx, SharedString::from(error.clone()));
                self.status = Some((StatusKind::Error, SharedString::from(error)));
            }
            Err(error) => {
                warn!("Import window task feedback failed: error={}", error);
                self.close_after_launch_completion = false;
                self.launch_completion_close_scheduled = false;
                toast::error(cx, SharedString::from(error.clone()));
                self.status = Some((StatusKind::Error, SharedString::from(error)));
            }
        }
        cx.notify();
    }

    fn schedule_auto_close(&self, cx: &mut Context<Self>) {
        self.schedule_window_close_after(Duration::from_secs(5), cx);
    }

    fn schedule_window_close_after(&self, delay: Duration, cx: &mut Context<Self>) {
        if self.presentation == ImportPresentation::Overlay {
            self.schedule_overlay_close_after(delay, cx);
            return;
        }
        let Some(target_window_id) = self.window_id else {
            warn!("Import window close skipped: missing window id");
            return;
        };
        debug!(
            "Import window schedule close: window_id={}, delay_ms={}",
            target_window_id,
            delay.as_millis()
        );
        cx.spawn(async move |handle, cx| {
            cx.background_executor().timer(delay).await;
            let should_close = handle
                .read_with(cx, |this, _cx| {
                    this.status
                        .as_ref()
                        .is_some_and(|(kind, _)| *kind == StatusKind::Success)
                })
                .unwrap_or(false);
            if !should_close {
                debug!(
                    "Import window auto close cancelled: window_id={}",
                    target_window_id
                );
                return Ok::<(), anyhow::Error>(());
            }

            cx.update(|cx| {
                if let Some(window_handle) = cx
                    .windows()
                    .into_iter()
                    .find(|window| window.window_id().as_u64() == target_window_id)
                {
                    debug!("Import window closing: window_id={}", target_window_id);
                    let _ = window_handle.update(cx, |_root, window, _cx| {
                        window.remove_window();
                    });
                } else {
                    warn!(
                        "Import window close target missing: window_id={}",
                        target_window_id
                    );
                }
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    fn schedule_overlay_close_after(&self, delay: Duration, cx: &mut Context<Self>) {
        cx.spawn(async move |handle, cx| {
            cx.background_executor().timer(delay).await;
            let should_close = handle
                .read_with(cx, |this, _cx| {
                    this.status
                        .as_ref()
                        .is_some_and(|(kind, _)| *kind == StatusKind::Success)
                })
                .unwrap_or(false);
            if should_close {
                cx.update(crate::ui::state::import::dismiss_import_overlay)?;
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.presentation == ImportPresentation::Overlay {
            crate::ui::state::import::dismiss_import_overlay(cx);
        } else {
            window.remove_window();
        }
    }

    pub(super) fn conflict_dialog_visible(&self) -> bool {
        self.conflict_review.is_some()
    }

    pub fn attach_window_id(&mut self, window_id: u64, cx: &mut Context<Self>) {
        self.window_id = Some(window_id);
        cx.notify();
    }

    fn theme_colors(&self, now: Instant, cx: &App) -> ThemeColors {
        let theme = cx.global::<ThemeState>();
        theme.colors(now)
    }

    fn kind_label(kind: &str, cx: &App) -> SharedString {
        if kind.starts_with("Import.") {
            cx.global::<I18n>()
                .lookup(kind)
                .unwrap_or_else(|| SharedString::from(kind.to_string()))
        } else {
            SharedString::from(kind.to_string())
        }
    }

    fn set_selected_folder(&mut self, folder: Option<SharedString>, cx: &mut Context<Self>) {
        if self.target.lock_version || self.import_selection_frozen() {
            return;
        }
        self.selected_folder = folder;
        self.selection_is_manual = true;
        cx.notify();
    }

    fn target_user_id(&self, selected_folder: &SharedString) -> Option<String> {
        self.target
            .version_folder
            .as_ref()
            .is_some_and(|target| folder_matches(target.as_ref(), selected_folder.as_ref()))
            .then(|| self.target.user_id.as_ref().map(ToString::to_string))
            .flatten()
    }

    fn start_titlebar_drag(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = cx;
        self.titlebar_gesture
            .handle_mouse_down(event, window, Instant::now());
    }

    fn update_titlebar_drag(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = cx;
        self.titlebar_gesture.handle_mouse_move(event, window);
    }

    fn finish_titlebar_drag(&mut self, _cx: &mut Context<Self>) {
        self.titlebar_gesture.handle_mouse_up();
    }
}

impl Drop for ImportWindowView {
    fn drop(&mut self) {
        let Some(task_id) = self.inspect_task_id.take() else {
            return;
        };

        if crate::tasks::task_manager::snapshot_arc(&task_id)
            .is_some_and(|snapshot| snapshot.is_terminal())
        {
            discard_import_inspection_result(&task_id);
        } else {
            crate::tasks::task_manager::cancel_task(&task_id);
        }
    }
}

impl Render for ImportWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame_now = window.animation_time();
        if self.presentation == ImportPresentation::Window {
            launcher::sync_state(frame_now, cx);
        }
        let window_width_px = if self.presentation == ImportPresentation::Overlay {
            (window.viewport_size().width / px(1.0)).min(super::IMPORT_SHEET_WIDTH_PX)
        } else {
            window.bounds().size.width / px(1.0)
        };
        self.two_column_layout = responsive_at_least(
            window_width_px,
            IMPORT_WINDOW_TWO_COLUMN_WIDTH_PX,
            self.two_column_layout,
        );
        let header_width = window_width_px;
        self.header_compact_controls = responsive_at_most(
            header_width,
            IMPORT_WINDOW_COMPACT_WIDTH_PX,
            self.header_compact_controls,
        );
        let use_two_column_layout = self.two_column_layout;
        let colors = self.theme_colors(frame_now, cx);
        let is_overlay = self.presentation == ImportPresentation::Overlay;
        let compact_sheet = is_overlay && window.viewport_size().width <= px(760.);
        let content_padding = px(if is_overlay {
            if compact_sheet { 16. } else { 24. }
        } else { 24. });
        let instance_width = px((window_width_px * 0.37).clamp(304.0, 420.0));
        let card_width = if use_two_column_layout {
            instance_width
        } else {
            px(window_width_px) - content_padding * 2.
        };
        let dropdown_width = card_width.max(px(200.));
        let versions = snapshot(cx);
        let launcher_snapshot = if self.presentation == ImportPresentation::Window
            || self.close_after_launch_completion
        {
            self.launcher_snapshot.clone()
        } else {
            Default::default()
        };
        if self.close_after_launch_completion
            && !self.launch_completion_close_scheduled
            && launcher_snapshot
                .last_snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.status.as_ref() == "completed")
        {
            self.launch_completion_close_scheduled = true;
            self.close_after_launch_completion = false;
            self.schedule_window_close_after(Duration::from_millis(1200), cx);
        }
        let has_files = !self.file_paths.is_empty();
        let title = if self.file_paths.len() > 1 {
            t!("Import.sheet_title")
        } else {
            t!("Import.content_task_title_plain")
        };
        let processing_label = t!("Import.processing");
        let done_label = t!("Import.done");
        let download_target =
            self.selected_folder.is_none() && self.suggested_download(&versions).is_some();
        let start_import_label = if download_target {
            t!("Import.download_action")
        } else {
            t!("Import.startImport")
        };
        let start_import_and_launch_label = if download_target {
            t!("Import.download_launch_action")
        } else {
            t!("Import.startImportAndLaunch")
        };

        let preview = if let Some(picker) = self.sheet_picker.filter(|_| !self.did_import()) {
            let disabled = self.import_selection_frozen();
            let action = colors.system_actions();
            let surface = if has_files {
                crate::ui::components::button::command(&colors, "import-sheet-pick-files", false)
                    .w_full()
                    .h(px(42.))
            } else {
                super::file_drop_surface(&colors, "import-sheet-pick-files", px(184.))
            };
            let pick = surface
                .tab_stop(!disabled)
                .opacity(if disabled { 0.5 } else { 1. })
                .when(has_files, |button| {
                    button.rounded(px(10.)).child(
                        h_stack()
                            .items_center()
                            .gap(px(8.))
                            .child(icon(lucide_gpui::icon!(plus), 16., action.accent_text))
                            .child(t!("Import.sheet_add_files")),
                    )
                })
                .when(!has_files, |button| {
                    button.child(
                        v_stack()
                            .items_center()
                            .gap(px(8.))
                            .child(icon(lucide_gpui::icon!(upload), 24., action.accent_text))
                            .child(
                                div()
                                    .text_color(colors.text_primary)
                                    .text_size(px(crate::ui::theme::tokens::font::BODY))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(t!("Import.version_drop_prompt")),
                            )
                            .child(
                                div()
                                    .text_color(colors.text_secondary)
                                    .text_size(px(crate::ui::theme::tokens::font::FOOTNOTE))
                                    .whitespace_normal()
                                    .text_center()
                                    .child(
                                        picker
                                            .extensions
                                            .iter()
                                            .map(|ext| format!(".{ext}"))
                                            .collect::<Vec<_>>()
                                            .join(" · "),
                                    ),
                            ),
                    )
                })
                .when(!disabled, |button| {
                    button
                        .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                            let accepted = paths
                                .paths()
                                .iter()
                                .filter(|path| {
                                    super::has_supported_extension(path, picker.extensions)
                                })
                                .cloned()
                                .collect::<Vec<_>>();
                            if accepted.is_empty() {
                                toast::error(cx, t!("Import.unsupported_file"));
                            } else {
                                this.append_paths(accepted, cx);
                            }
                        }))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.pick_sheet_assets(window, cx)),
                        )
                });
            v_stack()
                .gap(px(12.))
                .when(has_files, |view| {
                    view.child(render_preview_card(self, &colors, cx))
                })
                .child(pick)
                .into_any_element()
        } else {
            render_preview_card(self, &colors, cx)
        };
        let target = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .when(has_files || self.target.lock_version, |target| {
                target.child(render_versions_card(
                    self,
                    &colors,
                    cx,
                    &versions,
                    dropdown_width,
                ))
            })
            .children(render_status_box(self, &colors))
            .when(has_files, |target| {
                target.child(render_file_locations(self, &versions, &colors, cx))
            });
        let content = if use_two_column_layout {
            div()
                .flex()
                .gap(px(12.))
                .child(
                    scroll_pane(preview, &self.content_scroll, "import-preview", &colors, is_overlay).flex_1(),
                )
                .child(
                    scroll_pane(target, &self.instance_scroll, "import-instance", &colors, is_overlay)
                        .flex_none()
                        .w(instance_width),
                )
        } else {
            scroll_pane(
                v_stack().gap(px(if window.viewport_size().height < px(500.) { 10. } else { 16. })).child(preview).child(target),
                &self.content_scroll,
                "import-preview",
                &colors,
                is_overlay,
            )
        };
        let mut root = div()
            .relative()
            .size_full()
            .when(!is_overlay, |root| {
                root.track_focus(&self.window_focus)
                    .tab_group()
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let key = &event.keystroke;
                        if this.conflict_review.is_some() || this.launcher_snapshot.show_modal {
                            return;
                        }
                        #[cfg(target_os = "windows")]
                        {
                            let prereq = cx.global::<LaunchPrereqState>();
                            if prereq.needs_attention() {
                                return;
                            }
                        }
                        if key.key == "escape" {
                            if !dropdown::dismiss_active(window, cx) {
                                this.request_close(window, cx);
                            }
                            cx.stop_propagation();
                        } else if key.key == "tab"
                            && !key.modifiers.alt
                            && !key.modifiers.control
                            && !key.modifiers.platform
                        {
                            cx.stop_propagation();
                            if key.modifiers.shift {
                                window.focus_prev(cx);
                            } else {
                                window.focus_next(cx);
                            }
                        }
                    }))
            })
            .bg(if is_overlay { colors.paper } else { colors.bg })
            .child(
                div()
                    .relative()
                    .size_full()
                    .flex()
                    .flex_col()
                    .min_h(px(0.))
                    .child(render_window_header(self, &colors, title, window, cx))
                    .child(content.flex_1().min_h(px(0.)).mx(content_padding))
                    .child(render_footer(
                        self,
                        &colors,
                        if self.is_importing {
                            processing_label.clone()
                        } else if self.did_import() {
                            done_label.clone()
                        } else {
                            start_import_label
                        },
                        start_import_and_launch_label,
                        (!download_target && selected_launch_version(self, &versions).is_none())
                            || self.has_invalid_or_failed_preview(),
                        compact_sheet,
                        window_width_px < if download_target { 560. } else { 440. },
                        cx,
                    )),
            );

        let conflict_open = self.conflict_review.is_some();
        let conflict_layer = self.conflict_review.as_ref().map_or_else(
            || div().into_any_element(),
            |review| render_conflict_dialog(self, review, &colors, cx),
        );
        let import_view = cx.entity().downgrade();
        root = root.child(crate::ui::components::modal::retained_dialog_keyboard(
            conflict_layer,
            "import-conflict-keyboard",
            conflict_open,
            move |cx| {
                let _ = import_view.update(cx, |view, cx| {
                    view.dismiss_import_review(cx);
                });
            },
            window,
            cx,
        ));

        if self.presentation == ImportPresentation::Window && launcher_snapshot.show_modal {
            root = root.child(crate::ui::overlays::launcher::render_launcher_overlay(
                &launcher_snapshot,
                window,
                cx,
            ));
        }

        #[cfg(target_os = "windows")]
        {
            if self.presentation == ImportPresentation::Window {
                root = root.child(crate::ui::overlays::launch_prereq::render(window, cx));
            }
        }

        let dropdown_state = cx.global::<dropdown::DropdownOverlayState>();
        if self.presentation == ImportPresentation::Window
            && dropdown::has_interactive_overlay(window, dropdown_state)
        {
            root = root.child(dropdown::render_overlay(window, dropdown_state));
        }

        // The embedded Import sheet uses the main window notification host.
        let toast_state = cx.global::<toast::ToastState>();
        let window_id = window.window_handle().window_id();
        if self.presentation == ImportPresentation::Window
            && toast::has_visible_toasts(window_id, frame_now, toast_state)
        {
            root = root.child(toast::render_overlay(
                window,
                cx,
                &colors,
                frame_now,
                toast_state,
                toast_state.overlay_options(),
            ));
        }
        if self.presentation == ImportPresentation::Window
            && toast::has_visible_breadcrumb(window_id, frame_now, toast_state)
        {
            root = root.child(toast::render_breadcrumb_overlay(
                window,
                cx,
                &colors,
                frame_now,
                toast_state,
            ));
        }


        root
    }
}

fn scroll_pane(
    content: impl IntoElement,
    scroll: &ScrollHandle,
    id: &'static str,
    colors: &ThemeColors,
    sheet: bool,
) -> Div {
    let top_inset = px(if sheet { 6. } else { 16. });
    div()
        .relative()
        .min_w(px(0.))
        .min_h(px(0.))
        .child(
            div()
                .id((id, 0_u32))
                .size_full()
                .overflow_y_scrollbar()
                .track_scroll(scroll)
                .pt(top_inset)
                .pb(px(16.))
                .flex()
                .flex_col()
                .child(div().w_full().flex_none().child(content)),
        )
        .child(
            div()
                .absolute()
                .top(top_inset)
                .right(px(-12.))
                .bottom(px(16.))
                .child(Scrollbar::new((id, 1_u32), scroll, colors).compact()),
        )
}

fn render_window_header(
    view: &ImportWindowView,
    colors: &ThemeColors,
    title: SharedString,
    window: &mut Window,
    cx: &mut Context<ImportWindowView>,
) -> AnyElement {
    let is_overlay = view.presentation == ImportPresentation::Overlay;
    if is_overlay {
        return crate::ui::components::dialog::title_bar(
            colors,
            title,
            crate::ui::state::import::dismiss_import_overlay,
        )
        .h(px(if window.viewport_size().width <= px(760.) {
            60.
        } else {
            76.
        }))
        .into_any_element();
    }
    let compact_controls = view.header_compact_controls;
    let controls_width = if compact_controls { px(56.) } else { px(68.) };

    let drag_surface = div()
        .w_full()
        .h(px(52.))
        .flex_none()
        .pl(px(24.))
        .pr(px(12.))
        .flex()
        .items_center()
        .justify_between()
        .bg(colors.bg)
        .border_b_1()
        .border_color(colors.border)
        .when(!is_overlay && !cfg!(windows), |this| {
            this.on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event, window, cx| {
                    this.start_titlebar_drag(event, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event, window, cx| {
                this.update_titlebar_drag(event, window, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| this.finish_titlebar_drag(cx)),
            )
        })
        .when(!is_overlay && cfg!(windows), |this| {
            this.window_control_area(WindowControlArea::Drag)
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(icon(
                    lucide_gpui::icon!(package_open),
                    20.,
                    colors.text_secondary,
                ))
                .child(
                    div()
                        .min_w(px(0.))
                        .text_ellipsis()
                        .text_size(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_primary)
                        .child(title),
                ),
        )
        .child(render_window_controls(
            colors,
            window,
            compact_controls,
            controls_width,
        ));

    drag_surface.into_any_element()
}

fn section_shell(colors: &ThemeColors) -> Div {
    v_stack().w_full().gap(px(12.)).text_color(colors.text_primary)
}

fn titlebar_button(
    colors: &ThemeColors,
    icon_path: &'static str,
    danger: bool,
    compact: bool,
) -> Div {
    let hover = if danger { colors.danger.opacity(0.12) } else { colors.surface_hover };
    let tone = colors.text_secondary;

    div()
        .flex_none()
        .flex_shrink_0()
        .w(if compact { px(24.) } else { px(32.) })
        .h(px(32.))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(icon(icon_path, if compact { 12.0 } else { 14.0 }, tone))
}

fn render_window_controls(
    colors: &ThemeColors,
    window: &mut Window,
    compact: bool,
    width: Pixels,
) -> Div {
    let _ = window;
    div()
        .flex_none()
        .flex_shrink_0()
        .w(width)
        .flex()
        .items_center()
        .gap(px(4.))
        .child(
            titlebar_button(colors, lucide_gpui::icon!(minus), false, compact)
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    cx.stop_propagation();
                    window.minimize_window();
                }),
        )
        .child(
            titlebar_button(colors, lucide_gpui::icon!(x), true, compact)
                .id("import-window-close")
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, window, _| {
                    window.remove_window();
                }),
        )
}

fn icon(path: &'static str, size_px: f32, color: Hsla) -> Svg {
    svg()
        .path(path)
        .w(px(size_px))
        .h(px(size_px))
        .text_color(color)
}

fn preview_icon(
    icon_data: Option<&PreviewIconData>,
    size_px: f32,
    colors: &ThemeColors,
) -> AnyElement {
    let mut frame = div()
        .size(px(size_px))
        .flex_none()
        .rounded(px((size_px / 4.0).round()))
        .overflow_hidden();
    if let Some(source) = preview_icon_source(icon_data) {
        frame = frame.child(img(source).w_full().h_full());
    } else {
        frame = frame.bg(colors.surface).child(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(icon(
                    lucide_gpui::icon!(package),
                    (size_px / 2.4).max(14.0),
                    colors.text_muted,
                )),
        );
    }
    frame.into_any_element()
}

fn preview_icon_source(icon: Option<&PreviewIconData>) -> Option<EncodedImageBytes> {
    let icon = icon?;
    Some(EncodedImageBytes::new(
        image_format_for_preview_icon(icon.format.clone()),
        CompressedImageBytes::Owned(icon.bytes.clone()),
    ))
}

fn image_format_for_preview_icon(format: PreviewImageFormat) -> ImageFormat {
    match format {
        PreviewImageFormat::Png => ImageFormat::Png,
        PreviewImageFormat::Jpeg => ImageFormat::Jpeg,
        PreviewImageFormat::Webp => ImageFormat::Webp,
        PreviewImageFormat::Gif => ImageFormat::Gif,
        PreviewImageFormat::Bmp => ImageFormat::Bmp,
    }
}

fn render_preview_card(
    this: &ImportWindowView,
    colors: &ThemeColors,
    cx: &mut Context<ImportWindowView>,
) -> AnyElement {
    let _i18n = cx.global::<I18n>();
    if this.is_inspecting {
        return section_shell(colors)
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                // The renderer owns this repeat timeline; inspection does not
                // enqueue a new UI layout frame for every rotation sample.
                svg()
                    .path(lucide_gpui::icon!(loader_circle))
                    .size(px(18.))
                    .text_color(colors.accent)
                    .with_visual_animation(
                        "import-inspect-spinner",
                        Animation::new(Duration::from_millis(900))
                            .repeat()
                            .with_property(AnimationProperty::rotation(
                                radians(0.0),
                                radians(std::f32::consts::TAU),
                            )),
                    )
                    .expect("spinner rotation is a renderer visual property"),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(colors.text_secondary)
                    .child(t!("Import.inspecting")),
            )
            .into_any_element();
    }

    if this.file_paths.len() > 1 {
        return render_batch_preview_cards(this, colors, cx);
    }

    if let Some(preview) = this.preview() {
        if is_world_preview(preview) {
            let map_type_label = t!("Import.mapType");
            let file_size_label = t!("Import.fileSize");

            let mut card = section_shell(colors)
                .flex()
                .flex_col()
                .gap(px(16.))
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(16.))
                        .child(preview_icon(preview.icon.as_ref(), 80.0, colors))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.text_secondary)
                                        .child(t!("Import.mapInfo")),
                                )
                                .child(
                                    MinecraftFormattedText::new(
                                        SharedString::from(preview.name.clone()),
                                        colors,
                                    )
                                    .text_size(px(17.))
                                    .line_height(relative(1.25))
                                    .color(colors.text_primary),
                                )
                                .when(!preview.description.is_empty(), |this| {
                                    this.child(
                                        MinecraftFormattedText::new(
                                            SharedString::from(preview.description.clone()),
                                            colors,
                                        )
                                        .text_size(px(12.))
                                        .line_height(relative(1.45))
                                        .color(colors.text_secondary),
                                    )
                                }),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap(px(12.))
                        .child(div().flex_1().min_w(px(112.)).child(info_summary_row(
                            colors,
                            map_type_label,
                            ImportWindowView::kind_label(&preview.kind, cx),
                            lucide_gpui::icon!(map_pinned),
                        )))
                        .child(div().flex_1().min_w(px(112.)).child(info_summary_row(
                            colors,
                            file_size_label,
                            SharedString::from(format_size(preview.size)),
                            lucide_gpui::icon!(hard_drive_download),
                        ))),
                );

            if let Some(sub_packs) = &preview.sub_packs {
                card = card.child(render_embedded_pack_list(
                    sub_packs,
                    this,
                    colors,
                    cx,
                    t!("Import.embeddedPacksCount", count = sub_packs.len()),
                ));
            }

            if let Some(references) = &preview.world_pack_references {
                card = card.child(render_world_pack_reference_list(
                    references,
                    preview.sub_packs.as_deref(),
                    colors,
                    cx,
                ));
            }

            if !preview.valid {
                let reason = preview
                    .invalid_reason
                    .clone()
                    .unwrap_or_else(|| t!("Import.errors.missingUuid").to_string());
                card = card.child(
                    div()
                        .rounded(px(crate::ui::theme::tokens::radius::SM))
                        .px(px(10.))
                        .py(px(8.))
                        .bg(Hsla {
                            a: 0.10,
                            ..colors.danger
                        })
                        .border_1()
                        .border_color(Hsla {
                            a: 0.18,
                            ..colors.danger
                        })
                        .text_size(px(11.))
                        .text_color(colors.danger)
                        .child(t!("Import.errors.invalidPack", reason = &reason)),
                );
            }

            return card.into_any_element();
        }

        if is_world_template_preview(preview) {
            let template_type_label = t!("Import.templateType");
            let template_version_label = t!("Import.templateVersion");
            let file_size_label = t!("Import.fileSize");

            let mut card = section_shell(colors)
                .flex()
                .flex_col()
                .gap(px(16.))
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(16.))
                        .child(preview_icon(preview.icon.as_ref(), 80.0, colors))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.text_secondary)
                                        .child(t!("Import.templateInfo")),
                                )
                                .child(
                                    MinecraftFormattedText::new(
                                        SharedString::from(preview.name.clone()),
                                        colors,
                                    )
                                    .text_size(px(17.))
                                    .line_height(relative(1.25))
                                    .color(colors.text_primary),
                                )
                                .child(
                                    MinecraftFormattedText::new(
                                        if preview.description.is_empty() {
                                            t!("Import.noDescription")
                                        } else {
                                            SharedString::from(preview.description.clone())
                                        },
                                        colors,
                                    )
                                    .text_size(px(12.))
                                    .line_height(relative(1.45))
                                    .color(colors.text_secondary),
                                ),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap(px(12.))
                        .child(div().flex_1().min_w(px(112.)).child(info_summary_row(
                            colors,
                            template_type_label,
                            ImportWindowView::kind_label(&preview.kind, cx),
                            lucide_gpui::icon!(layout_template),
                        )))
                        .when_some(preview.version.as_ref(), |row, version| {
                            row.child(div().flex_1().min_w(px(112.)).child(info_summary_row(
                                colors,
                                template_version_label,
                                SharedString::from(version.clone()),
                                lucide_gpui::icon!(tag),
                            )))
                        })
                        .child(div().flex_1().min_w(px(112.)).child(info_summary_row(
                            colors,
                            file_size_label,
                            SharedString::from(format_size(preview.size)),
                            lucide_gpui::icon!(hard_drive_download),
                        ))),
                );

            if let Some(sub_packs) = &preview.sub_packs {
                card = card.child(render_embedded_pack_list(
                    sub_packs,
                    this,
                    colors,
                    cx,
                    t!("Import.templatePacksCount", count = sub_packs.len()),
                ));
            }

            if let Some(references) = &preview.world_pack_references {
                card = card.child(render_world_pack_reference_list(
                    references,
                    preview.sub_packs.as_deref(),
                    colors,
                    cx,
                ));
            }

            if !preview.valid {
                let reason = preview
                    .invalid_reason
                    .clone()
                    .unwrap_or_else(|| t!("Import.errors.missingUuid").to_string());
                card = card.child(
                    div()
                        .rounded(px(crate::ui::theme::tokens::radius::SM))
                        .px(px(10.))
                        .py(px(8.))
                        .bg(Hsla {
                            a: 0.10,
                            ..colors.danger
                        })
                        .border_1()
                        .border_color(Hsla {
                            a: 0.18,
                            ..colors.danger
                        })
                        .text_size(px(11.))
                        .text_color(colors.danger)
                        .child(t!("Import.errors.invalidPack", reason = &reason)),
                );
            }

            return card.into_any_element();
        }

        use crate::ui::theme::tokens::{font, space};
        let mut card = section_shell(colors).gap(px(space::LG)).child(
            h_stack()
                .w_full()
                .gap(px(space::LG))
                .items_center()
                .child(preview_icon(preview.icon.as_ref(), 64., colors))
                .child(
                    v_stack()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(space::XS))
                        .child(
                            div().font_weight(FontWeight::SEMIBOLD).child(
                                MinecraftFormattedText::new(
                                    SharedString::from(preview.name.clone()),
                                    colors,
                                )
                                .text_size(px(font::TITLE))
                                .line_height(relative(1.2))
                                .color(colors.text_primary),
                            ),
                        )
                        .when(!preview.description.is_empty(), |body| {
                            body.child(
                                MinecraftFormattedText::new(
                                    SharedString::from(preview.description.clone()),
                                    colors,
                                )
                                .text_size(px(font::SUBHEAD))
                                .line_height(relative(1.4))
                                .color(colors.text_secondary),
                            )
                        })
                        .child(
                            h_stack()
                                .items_center()
                                .flex_wrap()
                                .gap(px(space::SM))
                                .child(meta_pill(
                                    colors,
                                    ImportWindowView::kind_label(&preview.kind, cx),
                                    true,
                                ))
                                .child(
                                    div()
                                        .text_size(px(font::FOOTNOTE))
                                        .text_color(colors.text_secondary)
                                        .child(match preview.version.as_ref() {
                                            Some(version) => format!(
                                                "v{version} · {}",
                                                format_size(preview.size)
                                            ),
                                            None => format_size(preview.size),
                                        }),
                                ),
                        ),
                ),
        );

        if !preview.valid {
            let reason = preview
                .invalid_reason
                .clone()
                .unwrap_or_else(|| t!("Import.errors.missingUuid").to_string());
            card = card.child(
                div()
                    .rounded(px(crate::ui::theme::tokens::radius::SM))
                    .px(px(10.))
                    .py(px(8.))
                    .bg(Hsla {
                        a: 0.10,
                        ..colors.danger
                    })
                    .border_1()
                    .border_color(Hsla {
                        a: 0.18,
                        ..colors.danger
                    })
                    .text_size(px(11.))
                    .text_color(colors.danger)
                    .child(t!("Import.errors.invalidPack", reason = &reason)),
            );
        }

        if let Some(sub_packs) = &preview.sub_packs {
            let sub_pack_count = sub_packs.len().to_string();
            let mut list = div().flex().flex_col().gap(px(8.)).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(icon(
                        lucide_gpui::icon!(layers_2),
                        14.0,
                        colors.text_secondary,
                    ))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text_secondary)
                            .child(t!("Import.subPacksCount", count = &sub_pack_count)),
                    ),
            );

            for (index, sub_pack) in sub_packs.iter().enumerate() {
                list = list.child(
                    div()
                        .id(("import-sub-pack", index))
                        .rounded(px(crate::ui::theme::tokens::radius::SM))
                        .px(px(10.))
                        .py(px(8.))
                        .bg(Hsla {
                            a: 0.36,
                            ..colors.paper
                        })
                        .border_1()
                        .border_color(Hsla {
                            a: 0.06,
                            ..colors.border
                        })
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(preview_icon(sub_pack.icon.as_ref(), 24.0, colors))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .child(
                                    MinecraftFormattedText::new(
                                        SharedString::from(sub_pack.name.clone()),
                                        colors,
                                    )
                                    .text_size(px(12.))
                                    .line_height(relative(1.2))
                                    .color(colors.text_primary),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(colors.text_secondary)
                                        .child(ImportWindowView::kind_label(&sub_pack.kind, cx)),
                                ),
                        )
                        .when(!sub_pack.valid, |this| {
                            this.child(
                                div()
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(colors.danger)
                                    .child(t!("Import.invalidPackShort")),
                            )
                        }),
                );
            }
            card = card.child(list);
        }

        return card.into_any_element();
    }

    section_shell(colors)
        .min_h(px(96.))
        .flex()
        .items_center()
        .child(
            div()
                .flex()
                .gap(px(10.))
                .items_center()
                .child(icon(lucide_gpui::icon!(file_up), 24.0, colors.text_muted))
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(relative(1.45))
                        .text_color(colors.text_secondary)
                        .text_center()
                        .child(import_file_summary(this)),
                ),
        )
        .into_any_element()
}

fn import_file_summary(view: &ImportWindowView) -> SharedString {
    if view.file_paths.len() <= 1 {
        return view.file_paths.first().map_or_else(
            || t!("Import.preview_unavailable"),
            |path| {
                path.file_name().map_or_else(
                    || t!("Import.preview_unavailable"),
                    |name| SharedString::from(name.to_string_lossy().into_owned()),
                )
            },
        );
    }

    t!(
        "Import.batch_files",
        count = &view.file_paths.len().to_string()
    )
}

fn render_batch_preview_cards(
    view: &ImportWindowView,
    colors: &ThemeColors,
    cx: &mut Context<ImportWindowView>,
) -> AnyElement {
    let list_max_height = px(if view.presentation == ImportPresentation::Overlay {
        320.0
    } else {
        460.0
    });

    let header = div()
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::BOLD)
                .text_color(colors.text_primary)
                .child(t!(
                    "Import.batch_preview_title",
                    count = &view.file_paths.len().to_string()
                )),
        )
        .child(meta_pill(
            colors,
            t!(
                "Import.batch_preview_ready",
                count = &view
                    .batch_previews
                    .iter()
                    .filter(|entry| entry.ready())
                    .count()
                    .to_string()
            ),
            !view.has_invalid_or_failed_preview(),
        ));

    let mut rows = div()
        .id("import-batch-preview-scroll")
        .w_full()
        .max_h(list_max_height)
        .min_h(px(0.))
        .overflow_y_scrollbar()
        .pr(px(4.))
        .flex()
        .flex_col()
        .gap(px(10.));

    for (index, entry) in view.batch_previews.iter().enumerate() {
        let file_name = entry
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| entry.path.display().to_string());
        let row = div()
            .id(("import-batch-preview", index))
            .w_full()
            .flex_none()
            .rounded(px(crate::ui::theme::tokens::radius::SM))
            .px(px(12.))
            .py(px(10.))
            .bg(Hsla {
                a: 0.36,
                ..colors.paper
            })
            .border_1()
            .border_color(Hsla {
                a: 0.08,
                ..colors.border
            })
            .flex()
            .items_center()
            .gap(px(12.));

        let row = if let Some(preview) = entry.preview.as_ref() {
            row.child(preview_icon(preview.icon.as_ref(), 42.0, colors))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            MinecraftFormattedText::new(
                                SharedString::from(preview.name.clone()),
                                colors,
                            )
                            .text_size(px(13.))
                            .line_height(relative(1.2))
                            .color(colors.text_primary),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_size(px(10.))
                                .text_color(colors.text_muted)
                                .child(SharedString::from(file_name)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(6.))
                                .child(meta_pill(
                                    colors,
                                    ImportWindowView::kind_label(&preview.kind, cx),
                                    preview.valid,
                                ))
                                .when_some(preview.version.as_ref(), |this, version| {
                                    this.child(meta_pill(
                                        colors,
                                        SharedString::from(format!("v{version}")),
                                        false,
                                    ))
                                })
                                .child(meta_pill(
                                    colors,
                                    SharedString::from(format_size(preview.size)),
                                    false,
                                )),
                        ),
                )
                .when(!preview.valid, |this| {
                    this.child(
                        div()
                            .text_size(px(10.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(colors.danger)
                            .child(t!("Import.invalidPackShort")),
                    )
                })
        } else {
            row.child(preview_icon(None, 42.0, colors)).child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text_primary)
                            .child(SharedString::from(file_name)),
                    )
                    .child(
                        div().text_size(px(10.)).text_color(colors.danger).child(
                            entry
                                .error
                                .clone()
                                .unwrap_or_else(|| t!("Import.preview_unavailable")),
                        ),
                    ),
            )
        };
        let path = entry.path.clone();
        rows = rows.child(row.when(
            !view.is_importing && !view.did_import() && view.conflict_review.is_none(),
            |row| {
                row.child(
                    crate::ui::components::button::ghost_button(
                        colors,
                        ("import-batch-remove-file", index),
                        t!("Import.remove_file"),
                    )
                    .h(px(32.))
                    .flex_none()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.remove_batch_file(&path, cx);
                    })),
                )
            },
        ));
    }

    section_shell(colors)
        .min_h(px(0.))
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(header)
        .child(rows)
        .into_any_element()
}

fn render_versions_card(
    this: &ImportWindowView,
    colors: &ThemeColors,
    cx: &mut Context<ImportWindowView>,
    versions: &crate::ui::hooks::local_versions::LocalVersionsSnapshot,
    dropdown_width: Pixels,
) -> AnyElement {
    let show_compatibility = !this.is_inspecting && this.preview().is_some();
    let target_locked = this.target.lock_version;
    let fallback_version = target_locked
        .then(|| {
            this.target
                .game_version
                .as_deref()
                .and_then(|version| Version::installed(version, ""))
        })
        .flatten();
    let ordered = if target_locked {
        selected_launch_version(this, versions)
            .into_iter()
            .collect()
    } else {
        compatibility::ordered_instances(this.requirements, &versions.versions)
    };
    let suggested_download = this.suggested_download(versions);
    let show_download = this.needs_download(versions);
    let mut card = section_shell(colors).flex().flex_col().gap(px(10.)).child(
        div()
            .text_size(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(colors.text_primary)
            .child(t!("Import.targetVersion")),
    );

    if ordered.is_empty() && suggested_download.is_none() {
        return card
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(colors.text_secondary)
                    .child(t!("Import.noVersions")),
            )
            .when(show_compatibility, |card| {
                card.child(compatibility::render(
                    this.requirements,
                    None,
                    fallback_version,
                    colors,
                ))
            })
            .when(show_download, |card| {
                card.child(download::render(this, versions, colors))
            })
            .into_any_element();
    }

    let selected_instance_index = this.selected_folder.as_ref().and_then(|folder| {
        ordered
            .iter()
            .position(|version| folder_matches(&version.folder, folder))
    });
    let selected_version = selected_instance_index.map(|index| ordered[index]);
    let download_option = suggested_download.map(|(remote, version)| DropdownOption {
        label: SharedString::from(version.to_string()),
        detail: Some(SharedString::from(format!(
            "{} · {}",
            t!("Import.download_missing"),
            platform_label(remote.is_gdk, remote.version_type != 0),
        ))),
    });
    let selected_option = selected_version
        .map(|version| instance_option(version, target_locked))
        .or_else(|| download_option.clone());
    let dropdown_label = selected_option
        .as_ref()
        .map(|option| option.label.clone())
        .or_else(|| this.target.instance_name.clone())
        .unwrap_or_else(|| {
            if this.download_lookup.is_some() {
                t!("Import.download_resolving")
            } else {
                t!("Import.noVersions")
            }
        });
    let selected_index = selected_instance_index
        .map(|index| index + usize::from(download_option.is_some()))
        .or_else(|| download_option.as_ref().map(|_| 0));
    let mut folder_values = ordered
        .iter()
        .map(|version| Some(SharedString::from(version.folder.clone())))
        .collect::<Vec<_>>();
    if download_option.is_some() {
        folder_values.insert(0, None);
    }
    let dropdown_options = download_option
        .into_iter()
        .chain(
            ordered
                .iter()
                .map(|version| instance_option(version, target_locked)),
        )
        .collect::<Vec<_>>();
    let view_handle = cx.entity().downgrade();
    let trigger_meta = selected_option
        .and_then(|option| option.detail)
        .or_else(|| this.target.game_version.clone())
        .map(|meta| {
            if let Some(player) = &this.target.player_label {
                SharedString::from(format!("{meta} · {player}"))
            } else {
                meta
            }
        })
        .map(|meta| {
            if target_locked {
                t!("Import.locked_instance", meta = &meta)
            } else {
                meta
            }
        });

    let can_choose = !target_locked
        && !this.import_selection_frozen()
        && (folder_values.len() > 1 || selected_index.is_none());
    let trigger = if can_choose {
        Dropdown::with_trigger(
            SharedString::from("import-target-version-dropdown"),
            colors,
            dropdown_width,
            px(58.),
            dropdown_label,
            dropdown_options,
            selected_index.unwrap_or(usize::MAX),
            true,
            move |colors, _, _, _, motion, label| {
                let chevron = motion.chevron(icon(
                    lucide_gpui::icon!(chevron_down),
                    15.,
                    colors.text_secondary,
                ));
                destination_content(
                    colors,
                    label.clone(),
                    trigger_meta.clone(),
                    Some(chevron.into_any_element()),
                )
                .into_any_element()
            },
            move |index, _window, cx| {
                if let Some(folder) = folder_values.get(index).cloned() {
                    if let Err(error) = view_handle.update(cx, |this, cx| {
                        this.set_selected_folder(folder, cx);
                    }) {
                        tracing::debug!("import version dropdown selection skipped: {error:?}");
                    }
                }
            },
        )
        .into_any_element()
    } else {
        destination_content(colors, dropdown_label, trigger_meta, None)
            .min_h(px(58.))
            .rounded(px(crate::ui::theme::tokens::radius::MD))
            .border_1()
            .border_color(colors.border)
            .into_any_element()
    };

    card = card
        .child(trigger)
        .when(show_compatibility, |card| {
            card.child(compatibility::render(
                this.requirements,
                selected_version,
                fallback_version.or_else(|| suggested_download.map(|(_, version)| *version)),
                colors,
            ))
        })
        .when(show_download, |card| {
            card.child(download::render(this, versions, colors))
        });
    card.into_any_element()
}

fn is_world_preview(preview: &PackagePreview) -> bool {
    preview.kind == "Import.minecraftWorlds"
}

fn is_world_template_preview(preview: &PackagePreview) -> bool {
    preview.kind == "Import.worldTemplates"
}

fn render_embedded_pack_list(
    sub_packs: &[PackagePreview],
    _view: &ImportWindowView,
    colors: &ThemeColors,
    cx: &App,
    title: SharedString,
) -> AnyElement {
    let _i18n = cx.global::<I18n>();
    let mut list = div().w_full().flex().flex_col().gap(px(8.)).child(
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(icon(
                lucide_gpui::icon!(package_plus),
                14.0,
                colors.text_secondary,
            ))
            .child(
                div()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text_secondary)
                    .child(title.clone()),
            ),
    );

    for (index, sub_pack) in sub_packs.iter().enumerate() {
        list = list.child(
            div()
                .id(("import-embedded-pack", index))
                .rounded(px(crate::ui::theme::tokens::radius::SM))
                .px(px(10.))
                .py(px(8.))
                .bg(Hsla {
                    a: 0.36,
                    ..colors.paper
                })
                .border_1()
                .border_color(Hsla {
                    a: 0.06,
                    ..colors.border
                })
                .flex()
                .items_center()
                .gap(px(10.))
                .child(preview_icon(sub_pack.icon.as_ref(), 24.0, colors))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            MinecraftFormattedText::new(
                                SharedString::from(sub_pack.name.clone()),
                                colors,
                            )
                            .text_size(px(12.))
                            .line_height(relative(1.2))
                            .color(colors.text_primary),
                        )
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(colors.text_secondary)
                                .child(ImportWindowView::kind_label(&sub_pack.kind, cx)),
                        ),
                )
                .when(!sub_pack.valid, |this| {
                    this.child(
                        div()
                            .text_size(px(10.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(colors.danger)
                            .child(t!("Import.invalidPackShort")),
                    )
                }),
        );
    }

    list.into_any_element()
}

fn render_world_pack_reference_list(
    references: &[WorldPackReference],
    sub_packs: Option<&[PackagePreview]>,
    colors: &ThemeColors,
    cx: &App,
) -> AnyElement {
    let _i18n = cx.global::<I18n>();
    let count = references.len().to_string();
    let matched_count = references
        .iter()
        .filter(|reference| matched_pack_name_for_reference(reference, sub_packs).is_some())
        .count();
    let unmatched_count = references.len().saturating_sub(matched_count);
    let mut list = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(icon(
                    lucide_gpui::icon!(list_ordered),
                    14.0,
                    colors.text_secondary,
                ))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_secondary)
                        .child(t!("Import.worldPackRefsCount", count = &count)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .child(meta_pill(
                    colors,
                    t!("Import.worldPackRefsMatchedCount", count = matched_count),
                    true,
                ))
                .child(meta_pill(
                    colors,
                    t!(
                        "Import.worldPackRefsUnmatchedCount",
                        count = unmatched_count
                    ),
                    unmatched_count == 0,
                )),
        );

    for (index, reference) in references.iter().enumerate() {
        let order_label = t!("Import.packOrder", order = reference.order);
        let matched_pack = matched_pack_name_for_reference(reference, sub_packs);
        let matched = matched_pack.is_some();
        list = list.child(
            div()
                .id(("world-pack-reference", index))
                .rounded(px(crate::ui::theme::tokens::radius::SM))
                .px(px(12.))
                .py(px(10.))
                .bg(Hsla {
                    a: 0.34,
                    ..colors.surface
                })
                .border_1()
                .border_color(Hsla {
                    a: 0.06,
                    ..colors.border
                })
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(colors.text_primary)
                                .child(ImportWindowView::kind_label(&reference.pack_type, cx)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(meta_pill(colors, order_label, true))
                                .child(meta_pill(
                                    colors,
                                    if matched {
                                        t!("Import.referenceMatched")
                                    } else {
                                        t!("Import.referenceUnmatched")
                                    },
                                    matched,
                                )),
                        ),
                )
                .child(info_summary_row(
                    colors,
                    t!("Import.dependencyUuid"),
                    SharedString::from(reference.uuid.clone()),
                    lucide_gpui::icon!(tag),
                ))
                .when_some(matched_pack, |this, pack_name| {
                    this.child(info_summary_row(
                        colors,
                        t!("Import.matchedPack"),
                        pack_name,
                        lucide_gpui::icon!(package_open),
                    ))
                })
                .when(!matched, |this| {
                    this.child(
                        div()
                            .rounded(px(crate::ui::theme::tokens::radius::SM))
                            .px(px(10.))
                            .py(px(8.))
                            .bg(Hsla {
                                a: 0.10,
                                ..colors.danger
                            })
                            .border_1()
                            .border_color(Hsla {
                                a: 0.18,
                                ..colors.danger
                            })
                            .text_size(px(11.))
                            .text_color(colors.danger)
                            .child(t!("Import.referenceMissingHint")),
                    )
                })
                .when_some(reference.version.as_ref(), |this, version| {
                    this.child(info_summary_row(
                        colors,
                        t!("Import.packVersion"),
                        SharedString::from(version.clone()),
                        lucide_gpui::icon!(tag),
                    ))
                })
                .when_some(reference.subpack.as_ref(), |this, subpack| {
                    this.child(info_summary_row(
                        colors,
                        t!("Import.subpackName"),
                        SharedString::from(subpack.clone()),
                        lucide_gpui::icon!(boxes),
                    ))
                }),
        );
    }

    list.into_any_element()
}

fn matched_pack_name_for_reference(
    reference: &WorldPackReference,
    sub_packs: Option<&[PackagePreview]>,
) -> Option<SharedString> {
    let sub_packs = sub_packs?;
    sub_packs.iter().find_map(|preview| {
        let header = preview.manifest.as_ref()?.header.as_ref()?;
        let uuid = header.uuid.as_ref()?;
        if uuid.eq_ignore_ascii_case(&reference.uuid) {
            Some(SharedString::from(preview.name.clone()))
        } else {
            None
        }
    })
}

fn destination_content(
    colors: &ThemeColors,
    label: SharedString,
    meta: Option<SharedString>,
    disclosure: Option<AnyElement>,
) -> Div {
    h_stack()
        .w_full()
        .items_center()
        .px(px(12.))
        .py(px(8.))
        .gap(px(10.))
        .child(
            div()
                .size(px(32.))
                .flex_none()
                .rounded(px(8.))
                .bg(Hsla {
                    a: 0.1,
                    ..colors.accent
                })
                .flex()
                .items_center()
                .justify_center()
                .child(icon(
                    lucide_gpui::icon!(folder_open),
                    16.,
                    colors.accent_text,
                )),
        )
        .child(
            v_stack()
                .flex_1()
                .min_w(px(0.))
                .gap(px(2.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_primary)
                        .child(label),
                )
                .children(meta.map(|meta| {
                    div()
                        .when(disclosure.is_some(), |line| line.truncate())
                        .when(disclosure.is_none(), |line| line.whitespace_normal())
                        .text_size(px(12.))
                        .text_color(colors.text_secondary)
                        .child(meta)
                })),
        )
        .children(disclosure)
}

fn render_file_locations(
    view: &ImportWindowView,
    versions: &crate::ui::hooks::local_versions::LocalVersionsSnapshot,
    colors: &ThemeColors,
    cx: &mut Context<ImportWindowView>,
) -> AnyElement {
    use crate::ui::components::button;
    let expanded = view.show_file_locations;
    let toggle = button::selectable(colors, "import-location-disclosure")
        .min_h(px(36.))
        .w_full()
        .rounded(px(8.))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(icon(
            if expanded {
                lucide_gpui::icon!(chevron_down)
            } else {
                lucide_gpui::icon!(chevron_right)
            },
            14.,
            colors.text_secondary,
        ))
        .child(div().text_size(px(13.)).child(t!("Import.file_locations")))
        .on_click(cx.listener(|view, _, _, cx| {
            view.show_file_locations = !view.show_file_locations;
            if view.show_file_locations && view.file_paths.len() == 1 {
                // Reveal both paths on short windows. A batch can have hundreds
                // of rows; keep its first row near the disclosure instead.
                let scroll = if view.two_column_layout {
                    &view.instance_scroll
                } else {
                    &view.content_scroll
                };
                scroll.scroll_to_bottom();
            }
            cx.notify();
        }));

    v_stack()
        .w_full()
        .border_t_1()
        .border_color(colors.border)
        .pt(px(4.))
        .child(toggle)
        .when(expanded, |group| {
            let target = selected_launch_version(view, versions).and_then(target_root_path);
            group.child(
                v_stack()
                    .w_full()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(colors.border)
                    .children(view.file_paths.iter().enumerate().map(|(index, path)| {
                        let label = if view.file_paths.len() > 1 {
                            t!("Import.source_file_number", index = (index + 1).to_string())
                        } else {
                            t!("Import.source_file")
                        };
                        path_detail_row(
                            colors,
                            ("import-source-path", index),
                            label,
                            SharedString::from(path.to_string_lossy().into_owned()),
                            index != 0,
                        )
                    }))
                    .when_some(target, |group, target| {
                        group.child(path_detail_row(
                            colors,
                            ("import-destination-path", 0),
                            t!("Import.target_data_directory"),
                            target,
                            true,
                        ))
                    }),
            )
        })
        .into_any_element()
}

fn path_detail_row(
    colors: &ThemeColors,
    id: (&'static str, usize),
    label: SharedString,
    path: SharedString,
    separated: bool,
) -> AnyElement {
    use crate::ui::components::{button, tooltip::Tooltip};
    let row = h_stack()
        .w_full()
        .items_center()
        .gap(px(8.))
        .px(px(11.))
        .py(px(8.))
        .when(separated, |row| {
            row.border_t_1().border_color(colors.border)
        });
    let copy = path.clone();
    // Natural line breaks between path components, without changing copied bytes.
    let display = SharedString::from(
        path.replace('\\', "\\\u{200b}").replace('/', "/\u{200b}"),
    );
    row.child(
        v_stack()
            .flex_1()
            .min_w(px(0.))
            .gap(px(2.))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(colors.text_primary)
                    .child(label),
            )
            .child(Tooltip::new(display.clone()).attach(
                div()
                    .id(id)
                    .min_w(px(0.))
                    .whitespace_normal()
                    .line_height(relative(1.4))
                    .text_size(px(12.))
                    .text_color(colors.text_secondary)
                    .child(display),
            )),
    )
    .child(
        button::ghost_button(
            colors,
            (
                if id.0 == "import-source-path" {
                    "import-copy-source-path"
                } else {
                    "import-copy-destination-path"
                },
                id.1,
            ),
            t!("Library.location_copy_path"),
        )
        .h(px(32.))
        .flex_none()
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copy.to_string()));
            if cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref()
                == Some(copy.as_ref())
            {
                toast::push(cx, t!("Import.path_copied"));
            }
        }),
    )
    .into_any_element()
}

fn info_summary_row(
    colors: &ThemeColors,
    label: SharedString,
    value: SharedString,
    icon_path: &'static str,
) -> AnyElement {
    div()
        .flex()
        .gap(px(10.))
        .items_start()
        .child(icon(icon_path, 14.0, colors.text_muted))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(colors.text_muted)
                        .child(label),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_size(px(13.))
                        .line_height(relative(1.35))
                        .text_color(colors.text_primary)
                        .child(value),
                ),
        )
        .into_any_element()
}

fn selected_version_index(
    view: &ImportWindowView,
    versions: &crate::ui::hooks::local_versions::LocalVersionsSnapshot,
) -> Option<usize> {
    view.selected_folder.as_ref().and_then(|selected_folder| {
        versions
            .versions
            .iter()
            .position(|version| folder_matches(version.folder.as_ref(), selected_folder.as_ref()))
    })
}

fn selected_launch_version<'a>(
    view: &ImportWindowView,
    versions: &'a crate::ui::hooks::local_versions::LocalVersionsSnapshot,
) -> Option<&'a crate::core::version::launch_versions::LaunchVersionEntry> {
    if view.target.lock_version {
        let selected_folder = view.selected_folder.as_ref()?;
        return versions
            .versions
            .iter()
            .find(|version| folder_matches(version.folder.as_ref(), selected_folder.as_ref()));
    }

    versions
        .versions
        .get(selected_version_index(view, versions)?)
        .or_else(|| versions.versions.first())
}

fn instance_option(
    version: &crate::core::version::launch_versions::LaunchVersionEntry,
    target_locked: bool,
) -> DropdownOption {
    let game_version = compatibility::game_version(version);
    let public = !target_locked && compatibility::public_root(version).is_some();
    let platform = platform_label(
        build_type(version) == crate::core::minecraft::paths::BuildType::Gdk,
        compatibility::is_preview(version),
    );
    let label = if public {
        t!("Import.public_directory")
    } else {
        primary_label(version)
    };
    // A locked target keeps the instance name even when its data is shared.
    // Explain the scope in that case, but never repeat the public-folder label.
    let mut detail = match game_version {
        Some(version) => format!("{platform} · {version}"),
        None => platform,
    };
    if enable_isolation(version) {
        detail.push_str(&format!(" · {}", t!("LocalVersions.isolated")));
    } else if target_locked && compatibility::public_root(version).is_some() {
        detail.push_str(&format!(" · {}", t!("Import.public_directory")));
    }
    DropdownOption {
        label,
        detail: Some(SharedString::from(detail)),
    }
}

fn platform_label(gdk: bool, preview: bool) -> String {
    let platform = if gdk {
        t!("common.gdk")
    } else {
        t!("common.uwp")
    };
    let channel = if preview {
        t!("common.preview")
    } else {
        t!("common.release")
    };
    format!("{platform} · {channel}")
}

fn render_status_box(this: &ImportWindowView, colors: &ThemeColors) -> Option<AnyElement> {
    let (kind, message) = this.status.as_ref()?;
    let tone = match kind {
        StatusKind::Error => colors.danger,
        StatusKind::Success => colors.stat_green_text,
    };
    let icon_path = match kind {
        StatusKind::Error => lucide_gpui::icon!(circle_alert),
        StatusKind::Success => lucide_gpui::icon!(circle_check_big),
    };
    Some(
        div()
            .rounded(px(crate::ui::theme::tokens::radius::SM))
            .px(px(12.))
            .py(px(10.))
            .bg(Hsla { a: 0.10, ..tone })
            .border_1()
            .border_color(Hsla { a: 0.16, ..tone })
            .flex()
            .gap(px(10.))
            .items_center()
            .child(icon(icon_path, 18.0, tone))
            .child(
                div()
                    .flex_1()
                    .text_size(px(13.))
                    .line_height(relative(1.4))
                    .text_color(tone)
                    .child(message.clone()),
            )
            .into_any_element(),
    )
}

fn render_footer(
    this: &ImportWindowView,
    colors: &ThemeColors,
    import_label: SharedString,
    import_and_launch_label: SharedString,
    disabled_by_context: bool,
    compact_sheet: bool,
    stack_actions: bool,
    cx: &mut Context<ImportWindowView>,
) -> AnyElement {
    // Before a file is chosen the drop surface is the sole action, not a
    // disabled pair of import buttons. The sheet header already has Close.
    if this.sheet_picker.is_some() && this.file_paths.is_empty() {
        return div().into_any_element();
    }
    let succeeded = this.did_import();
    let disabled = this.is_importing
        || this.conflict_review.is_some()
        || (!succeeded && disabled_by_context);
    let show_launch = !succeeded && !this.is_importing;
    use crate::ui::components::{button, dialog};
    let actions = colors.system_actions();
    let import = button::primary_button(&actions, "import-sheet-submit", import_label)
        .h(px(34.))
        .min_w(px(76.))
        .tab_stop(!disabled)
        .opacity(if disabled { 0.5 } else { 1. })
        .when(!disabled, |button| {
            button.on_click(cx.listener(move |this, _, window, cx| {
                if this.conflict_review.is_some() {
                    return;
                }
                if succeeded {
                    this.request_close(window, cx);
                } else {
                    this.import_now(false, cx);
                }
            }))
        });
    let secondary = show_launch.then(|| {
        button::ghost_control(colors, "import-sheet-launch")
            .min_h(px(34.))
            .gap(px(6.))
            .tab_stop(!disabled)
            .opacity(if disabled { 0.5 } else { 1. })
            .child(icon(lucide_gpui::icon!(play), 13., colors.text_secondary))
            .child(
                div()
                    .min_w(px(0.))
                    .whitespace_normal()
                    .child(import_and_launch_label),
            )
            .when(!disabled, |button| {
                button.on_click(cx.listener(|this, _, _, cx| this.import_now(true, cx)))
            })
    });
    let confirm_row = h_stack()
        .justify_end()
        .items_center()
        .flex_wrap()
        .gap(px(9.))
        .when(!succeeded, |row| {
            row.child(
                dialog::confirm_cancel_button(
                    colors,
                    "import-sheet-cancel",
                    if this.is_importing {
                        t!("common.close")
                    } else {
                        t!("common.cancel")
                    },
                )
                .on_click(cx.listener(|this, _, window, cx| this.request_close(window, cx))),
            )
        })
        .child(import);
    let leading = h_stack().min_w(px(0.)).items_center().children(secondary);
    let row = if stack_actions && show_launch {
        v_stack()
            .w_full()
            .gap(px(6.))
            .child(leading)
            .child(confirm_row)
            .into_any_element()
    } else {
        h_stack()
            .w_full()
            .items_center()
            .gap(px(9.))
            .child(leading.flex_1())
            .child(confirm_row.flex_none())
            .into_any_element()
    };
    div()
        .w_full()
        .flex_none()
        .border_t_1()
        .border_color(colors.border)
        .px(px(24.))
        .py(px(12.))
        .min_h(px(60.))
        .child(row)
        .when(compact_sheet, |footer| {
            footer.px(px(16.)).py(px(10.)).min_h(px(56.))
        })
        .into_any_element()
}

fn render_conflict_dialog(
    view: &ImportWindowView,
    review: &ImportConflictReview,
    colors: &ThemeColors,
    cx: &mut Context<ImportWindowView>,
) -> AnyElement {
    use crate::ui::components::{button, dialog};
    let blocked = review.confirmation_blocked();
    let overwrite = review.overwrite;
    let shared = review.shared_fallback;
    let conflict_count = review.conflicts.len();
    let (title, primary_label) = if blocked {
        (t!("Import.conflict.shared_blocked_title"), None)
    } else if overwrite {
        (
            t!("Import.conflict.title"),
            Some(if review.preflight.files.len() > 1 {
                t!("Import.conflict.confirmBatch")
            } else {
                t!("Import.conflict.overwriteImport")
            }),
        )
    } else {
        (
            t!("Import.conflict.shared_title"),
            Some(t!("Import.conflict.importToShared")),
        )
    };

    let mut panel = v_stack()
        .w_full()
        .px(px(24.))
        .py(px(18.))
        .gap(px(12.))
        .text_size(px(13.))
        .line_height(relative(1.45))
        .text_color(colors.text_secondary)
        .when(blocked, |panel| {
            panel.child(div().child(t!("Import.conflict.shared_blocked")))
        })
        .when(!blocked && overwrite, |panel| {
            panel.child(div().child(t!("Import.conflict.overwriteWarning")))
        })
        .when(!blocked && shared, |panel| {
            panel.child(div().child(t!("Import.conflict.shared_warning")))
        });

    if blocked || conflict_count > 1 {
        panel = panel
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.text_primary)
                    .child(if blocked {
                        t!("Import.conflict.batchCount", count = conflict_count)
                    } else {
                        t!("Import.conflict.batchSummary", count = conflict_count)
                    }),
            )
            .children(
                review.conflicts.iter().map(|entry| {
                        let fallback = entry.conflict_type.as_deref() == Some("shared_fallback");
                        let mut action = if fallback {
                            t!("Import.conflict.importToShared")
                        } else {
                            t!("Import.conflict.overwriteImport")
                        };
                        if !fallback
                            && let Some(from) = entry
                                .existing_pack_info
                                .as_ref()
                                .and_then(|pack| pack.version.as_deref())
                            && let Some(to) = entry
                                .incoming_pack_info
                                .as_ref()
                                .and_then(|pack| pack.version.as_deref())
                        {
                            action = SharedString::from(format!("{action} · {from} → {to}"));
                        }
                        v_stack()
                            .pt(px(9.))
                            .gap(px(3.))
                            .border_t_1()
                            .border_color(colors.border)
                            .child(
                                MinecraftFormattedText::new(entry.target_name.clone(), colors)
                                    .text_size(px(13.))
                                    .color(colors.text_primary),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(if fallback {
                                        colors.text_secondary
                                    } else {
                                        colors.danger
                                    })
                                    .child(action),
                            )
                    }),
            );
    } else if !blocked && let Some(conflict) = review.conflicts.first() {
        // A package in a compound file, or an arbitrary member of a batch,
        // must not be compared to the preview of the first imported file.
        let existing = conflict.existing_pack_info.as_ref();
        let incoming = conflict.incoming_pack_info.as_ref().or_else(|| {
            if view.file_paths.len() == 1 {
                view.preview().filter(|pack| {
                    pack.sub_packs.as_ref().is_none_or(|parts| parts.is_empty())
                })
            } else {
                None
            }
        });
        if let (true, Some(current), Some(next)) = (overwrite, existing, incoming) {
            panel = panel
                .child(conflict_pack_row(colors, t!("Import.conflict.current"), current, cx))
                .child(conflict_pack_row(colors, t!("Import.conflict.new"), next, cx));
        } else {
            panel = panel.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(
                        MinecraftFormattedText::new(conflict.target_name.clone(), colors)
                            .text_size(px(14.))
                            .color(colors.text_primary),
                    ),
            );
        }
    }

    let dismiss = dialog::confirm_cancel_button(
        colors,
        "import-conflict-cancel",
        if blocked { t!("common.close") } else { t!("common.cancel") },
    )
    .on_click(cx.listener(|this, _, _, cx| {
        cx.stop_propagation();
        this.dismiss_import_review(cx);
    }));
    let footer = if let Some(label) = primary_label {
        let confirm = if overwrite {
            dialog::confirm_danger_button(colors, "import-conflict-confirm", label)
        } else {
            button::primary_button(&colors.system_actions(), "import-conflict-confirm", label)
                .h(px(34.))
                .min_w(px(76.))
        }
        .on_click(cx.listener(|this, _, _, cx| {
            cx.stop_propagation();
            this.confirm_import_review(cx);
        }));
        dialog::actions(colors, dismiss, confirm)
    } else {
        dialog::actions(colors, div(), dismiss)
    };

    let shell = dialog::container(colors, px(490.))
        .min_h(px(0.))
        .child(
            h_stack()
                .flex_none()
                .items_center()
                .gap(px(10.))
                .px(px(24.))
                .pt(px(22.))
                .child(icon(
                    lucide_gpui::icon!(triangle_alert),
                    20.,
                    if overwrite && !blocked {
                        colors.danger
                    } else {
                        colors.stat_orange_text
                    },
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(18.))
                        .text_color(colors.text_primary)
                        .child(title),
                ),
        )
        .child(
            div()
                .id("import-conflict-scroll")
                .min_h(px(0.))
                .flex_shrink()
                .overflow_y_scrollbar()
                .child(panel),
        )
        .child(footer);

    crate::ui::components::modal::layer(shell, colors.backdrop)
}

fn conflict_pack_row(
    colors: &ThemeColors,
    label: SharedString,
    preview: &PackagePreview,
    cx: &App,
) -> Div {
    let kind = ImportWindowView::kind_label(&preview.kind, cx);
    let details = match &preview.version {
        Some(version) => format!("{kind} · v{version} · {}", format_size(preview.size)),
        None => format!("{kind} · {}", format_size(preview.size)),
    };
    h_stack()
        .items_center()
        .border_t_1()
        .border_color(colors.border)
        .pt(px(12.))
        .gap(px(12.))
        .child(preview_icon(preview.icon.as_ref(), 40., colors))
        .child(
            v_stack()
                .min_w(px(0.))
                .flex_1()
                .gap(px(3.))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(
                            MinecraftFormattedText::new(preview.name.clone(), colors)
                                .text_size(px(14.))
                                .color(colors.text_primary),
                        ),
                )
                .child(div().text_size(px(12.)).child(details)),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(colors.text_secondary)
                .child(label),
        )
}

fn meta_pill(colors: &ThemeColors, label: SharedString, accent: bool) -> AnyElement {
    let background = if accent {
        Hsla {
            a: 0.12,
            ..colors.accent
        }
    } else {
        Hsla {
            a: 0.52,
            ..colors.surface
        }
    };
    let foreground = if accent {
        colors.accent_text
    } else {
        colors.text_secondary
    };
    div()
        .px(px(7.))
        .py(px(4.))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .bg(background)
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(foreground)
        .child(label)
        .into_any_element()
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    if bytes == 0 {
        return "0 B".to_string();
    }
    let mut value = bytes as f64;
    let mut unit_index = 0;
    while value >= 1024.0 && unit_index < UNITS.len() - 1 {
        value /= 1024.0;
        unit_index += 1;
    }
    format!("{value:.2} {}", UNITS[unit_index])
}

#[cfg(test)]
mod import_conflict_confirmation_tests {
    use super::{BuildType, Edition, ImportPreflight, ImportTargetSignature, blocks_shared_fallback};
    use std::path::PathBuf;

    fn preflight() -> ImportPreflight {
        ImportPreflight {
            target: ImportTargetSignature {
                folder: "1.26.40".into(),
                instance_path: "instances/1.26.40".into(),
                data_root: Some("data/1.26.40".into()),
                player_id: Some("player-a".into()),
                build_type: BuildType::Gdk,
                edition: Edition::Release,
                isolated: true,
                catalog_generation: 3,
                snapshot_revision: 7,
            },
            files: vec!["one.mcworld".into()],
            launch: None,
        }
    }

    #[test]
    fn import_approval_rejects_missing_changed_or_republished_target() {
        let review = preflight();
        assert!(review.matches_current(Some(&review.target), &review.files));
        assert!(!review.matches_current(None, &review.files));

        let variants = [
            ImportTargetSignature { folder: "1.26.50".into(), ..review.target.clone() },
            ImportTargetSignature { instance_path: "instances/replaced".into(), ..review.target.clone() },
            ImportTargetSignature { data_root: Some("data/moved".into()), ..review.target.clone() },
            ImportTargetSignature { player_id: Some("player-b".into()), ..review.target.clone() },
            ImportTargetSignature { catalog_generation: 4, ..review.target.clone() },
            ImportTargetSignature { snapshot_revision: 8, ..review.target.clone() },
            ImportTargetSignature { isolated: false, ..review.target.clone() },
            ImportTargetSignature { edition: Edition::Preview, ..review.target.clone() },
            ImportTargetSignature { build_type: BuildType::Uwp, ..review.target.clone() },
        ];
        for changed in variants {
            assert!(!review.matches_current(Some(&changed), &review.files));
        }
    }

    #[test]
    fn import_approval_does_not_extend_to_different_source_files() {
        let review = preflight();
        let mut files = review.files.clone();
        files.push(PathBuf::from("two.mcworld"));
        assert!(!review.matches_current(Some(&review.target), &files));
        assert!(!review.matches_current(Some(&review.target), &files[1..]));
        assert!(!review.matches_current(Some(&review.target), &[]));
    }

    #[test]
    fn unchecked_shared_fallback_can_never_enable_replacement_or_a_batch() {
        assert!(!blocks_shared_fallback(1, false, true));
        assert!(blocks_shared_fallback(0, false, true));
        assert!(blocks_shared_fallback(2, false, true));
        assert!(blocks_shared_fallback(1, true, true));
        assert!(blocks_shared_fallback(2, true, true));
        assert!(!blocks_shared_fallback(2, true, false));
    }
}

#[cfg(test)]
mod batch_path_tests {
    use super::extend_unique_import_paths;
    use std::path::PathBuf;

    #[test]
    fn import_batch_keeps_every_unique_path_across_split_drops() {
        let mut paths = Vec::new();
        assert!(extend_unique_import_paths(
            &mut paths,
            [
                PathBuf::from("a.mcpack"),
                PathBuf::from("b.mcpack"),
                PathBuf::from("a.mcpack"),
            ],
        ));
        assert!(extend_unique_import_paths(
            &mut paths,
            [PathBuf::from("c.mcpack"), PathBuf::from("b.mcpack")],
        ));

        assert_eq!(
            paths,
            vec![
                PathBuf::from("a.mcpack"),
                PathBuf::from("b.mcpack"),
                PathBuf::from("c.mcpack"),
            ]
        );
    }
}

#[cfg(test)]
mod responsive_breakpoint_tests {
    use super::{
        IMPORT_WINDOW_COMPACT_WIDTH_PX, IMPORT_WINDOW_TWO_COLUMN_WIDTH_PX, responsive_at_least,
        responsive_at_most,
    };

    #[test]
    fn two_column_does_not_flip_on_one_pixel_resize_jitter() {
        let mut columns = true;
        for width in [901.0, 900.0, 899.0, 898.0, 902.0] {
            columns = responsive_at_least(width, IMPORT_WINDOW_TWO_COLUMN_WIDTH_PX, columns);
            assert!(columns);
        }
        columns = responsive_at_least(891.0, IMPORT_WINDOW_TWO_COLUMN_WIDTH_PX, columns);
        assert!(!columns);
        columns = responsive_at_least(906.0, IMPORT_WINDOW_TWO_COLUMN_WIDTH_PX, columns);
        assert!(!columns);
        assert!(responsive_at_least(
            908.0,
            IMPORT_WINDOW_TWO_COLUMN_WIDTH_PX,
            columns
        ));
    }

    #[test]
    fn compact_header_remains_stable_across_breakpoint_noise() {
        let mut compact = false;
        for width in [421.0, 420.0, 419.0, 418.0] {
            compact = responsive_at_most(width, IMPORT_WINDOW_COMPACT_WIDTH_PX, compact);
            assert!(!compact);
        }
        compact = responsive_at_most(412.0, IMPORT_WINDOW_COMPACT_WIDTH_PX, compact);
        assert!(compact);
        assert!(responsive_at_most(
            427.0,
            IMPORT_WINDOW_COMPACT_WIDTH_PX,
            compact
        ));
        assert!(!responsive_at_most(
            429.0,
            IMPORT_WINDOW_COMPACT_WIDTH_PX,
            compact
        ));
        assert!(responsive_at_most(
            f32::NAN,
            IMPORT_WINDOW_COMPACT_WIDTH_PX,
            true
        ));
    }
}
