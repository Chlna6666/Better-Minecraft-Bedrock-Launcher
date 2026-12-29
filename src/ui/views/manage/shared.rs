use super::*;

pub(super) const LEVEL_DAT_EDITOR_ROUTE_PATH: &str = "/manage/level-dat-editor";
pub(super) const MANAGE_ASSET_ROW_HEIGHT_PX: f32 = 58.0;
pub(super) const MANAGE_ASSET_ROW_GAP_PX: f32 = 0.;
pub(super) const MANAGE_ASSET_ROW_PITCH_PX: f32 =
    MANAGE_ASSET_ROW_HEIGHT_PX + MANAGE_ASSET_ROW_GAP_PX;
pub(super) const MANAGE_VERSION_ROW_HEIGHT_PX: f32 = super::library::ROW_HEIGHT;
pub(super) const MANAGE_VERSION_ROW_GAP_PX: f32 = 0.0;
pub(super) const MANAGE_VERSION_ROW_PITCH_PX: f32 =
    MANAGE_VERSION_ROW_HEIGHT_PX + MANAGE_VERSION_ROW_GAP_PX;

pub(super) fn asset_row(c: &ThemeColors, id: String) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .w_full()
        .h(px(MANAGE_ASSET_ROW_HEIGHT_PX))
        .flex_none()
        .border_b_1()
        .border_color(c.border)
        .px(px(8.))
        .hover(|s| s.bg(c.surface))
}

pub(super) fn asset_content_width(viewport: Pixels) -> f32 {
    use crate::ui::components::page_shell::{PAGE_INSET_X, PAGE_MAX_WIDTH};
    let width = (viewport - PAGE_INSET_X * 2.).min(PAGE_MAX_WIDTH)
        - crate::ui::components::tabs::section_content_inset(viewport) * 2.
        - px(6.);
    (width / px(1.)).max(1.)
}

/// Use the window only as a safe upper bound; UniformList materializes the
/// range that actually fits in the content viewport below the live toolbar.
pub(super) fn loading_viewport(
    id: &'static str,
    viewport: Pixels,
    pitch: f32,
    cx: &mut Context<ManagePageView>,
    row: impl Fn(usize) -> Div + 'static,
) -> AnyElement {
    let count = ((viewport / px(pitch)).ceil() as usize).max(1);
    uniform_list(
        id,
        count,
        cx.processor(move |_, range: std::ops::Range<usize>, _, _| {
            range.map(|index| row(index).into_any_element()).collect()
        }),
    )
    .with_sizing_behavior(ListSizingBehavior::Auto)
    .with_item_height(px(pitch))
    .size_full()
    .flex_1()
    .min_h(px(0.))
    .min_w(px(0.))
    .into_any_element()
}

pub(super) fn render_manage_loading_rows(
    colors: &ThemeColors,
    viewport: Pixels,
    version: bool,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    use crate::ui::components::skeleton::{skeleton_text, static_block, text_lines};
    let colors = *colors;
    let (id, pitch, icon, inset) = if version {
        ("library-loading", MANAGE_VERSION_ROW_PITCH_PX, 40., 7.)
    } else {
        ("assets-loading", MANAGE_ASSET_ROW_PITCH_PX, 32., 8.)
    };
    loading_viewport(id, viewport, pitch, cx, move |index| {
        h_stack()
            .w_full()
            .h(px(pitch))
            .items_center()
            .gap(px(12.))
            .px(px(inset))
            .border_b_1()
            .border_color(colors.border)
            .child(static_block(px(icon), px(icon), px(8.), colors.text_secondary, 0.10).flex_none())
            .child(div().flex_1().min_w(px(0.)).child(skeleton_text(
                format!("{id}-{index}").into(),
                text_lines(&colors, &[(104. - (index % 3) as f32 * 14., 10.), (68., 8.)], px(7.)),
            )))
            .child(static_block(px(36.), px(28.), px(9.), colors.text_secondary, 0.07).flex_none())
    })
}


fn grouped_skeleton(
    colors: &ThemeColors,
    viewport_height: Pixels,
    tab: ManageTab,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    use crate::ui::components::skeleton::{skeleton_text, static_block, text_lines};
    let (id, pitch, icon, inset, gap, switch) = match tab {
        ManageTab::Mod => ("manage-mod-loading", super::mod_tab::ROW_HEIGHT, 40., 19., 15., true),
        ManageTab::ResourcePack => ("manage-pack-loading", super::pack_list::ROW_HEIGHT, 32., 14., 12., false),
        _ => unreachable!("only grouped list tabs can use grouped skeleton"),
    };
    let c = *colors;
    let list = loading_viewport(id, viewport_height, pitch, cx, move |index| {
        h_stack().w_full().h(px(pitch)).flex_none().items_center().px(px(inset)).gap(px(gap))
            .when(index > 0, |row| row.border_t_1().border_color(c.border))
            .child(static_block(px(icon), px(icon), px(7.), c.text_secondary, 0.10).flex_none())
            .child(div().flex_1().min_w(px(0.)).child(skeleton_text(
                format!("{id}-{index}").into(), text_lines(&c, &[(118., 10.), (74., 8.)], px(7.)),
            )))
            .when(switch, |row| {
                row.child(static_block(px(42.), px(25.), px(12.), c.text_secondary, 0.10).flex_none())
                    .child(static_block(px(19.), px(16.), px(5.), c.text_secondary, 0.08).flex_none())
            })
            .child(static_block(px(32.), px(32.), px(8.), c.text_secondary, 0.08).flex_none())
    });
    div().size_full().min_h(px(0.)).min_w(px(0.)).rounded(px(17.))
        .border_1().border_color(c.border).bg(c.paper).overflow_hidden()
        .child(list).into_any_element()
}

pub(super) fn render_tab_loading(
    colors: &ThemeColors,
    tab: ManageTab,
    viewport: Size<Pixels>,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    match tab {
        ManageTab::Map => maps_tab::render_map_loading(colors, viewport, cx),
        ManageTab::Screenshot => screenshots_tab::render_screenshot_loading(colors, viewport, cx),
        ManageTab::Mod | ManageTab::ResourcePack => grouped_skeleton(colors, viewport.height, tab, cx),
        ManageTab::SkinPack | ManageTab::Cape => skin_pack_data::render_appearance_loading(colors, viewport, tab, cx),
        _ => render_manage_loading_rows(colors, viewport.height, tab == ManageTab::Overview, cx),
    }
}

pub(super) fn render_manage_loading_grid(
    colors: &ThemeColors,
    viewport: Pixels,
    columns: usize,
    width: f32,
    pitch: f32,
    gap: f32,
    thumbnail: f32,
    cx: &mut Context<ManagePageView>,
) -> AnyElement {
    use crate::ui::components::skeleton::{skeleton_text, text_lines};
    let colors = *colors;
    loading_viewport("asset-grid-loading", viewport, pitch, cx, move |row| {
        h_stack().w_full().h(px(pitch)).gap(px(gap)).children((0..columns).map(|col| {
            v_stack()
                .w(px(width)).h(px(pitch - gap)).flex_none().rounded(px(16.))
                .border_1().border_color(colors.border).overflow_hidden()
                .child(div().w_full().h(px(thumbnail)).flex_none().bg(colors.surface))
                .child(div().px(px(18.)).pt(px(18.)).child(skeleton_text(
                    format!("asset-grid-loading-{row}-{col}").into(),
                    text_lines(&colors, &[(98., 10.), (65., 8.)], px(7.)),
                )))
        }))
    })
}

pub(super) fn create_text_input(
    window: &mut Window,
    cx: &mut Context<ManagePageView>,
    placeholder: &str,
    initial: &str,
) -> Option<Entity<InputState>> {
    Some(cx.new(|cx| {
        let mut input = InputState::new(window, cx);
        input.set_placeholder(SharedString::from(placeholder.to_string()), cx);
        if !initial.trim().is_empty() {
            input.set_value(SharedString::from(initial.to_string()), window, cx);
        }
        input
    }))
}

pub(super) fn watch_import_task(task_id: String, cx: &mut App) {
    let task_id: Arc<str> = Arc::from(task_id);
    let mut updates = task_manager::subscribe_task_updates();

    if let Some(snapshot) = task_manager::snapshot_arc(task_id.as_ref()) {
        if matches!(
            snapshot.status.as_ref(),
            "completed" | "cancelled" | "error"
        ) {
            return;
        }
    }

    cx.spawn({
        let task_id = task_id.clone();
        async move |cx| {
            loop {
                let snapshot = match updates.recv().await {
                    Ok(snapshot) => snapshot,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "manage import task watcher lagged; resyncing");
                        let Some(snapshot) = task_manager::snapshot_arc(task_id.as_ref()) else {
                            continue;
                        };
                        snapshot
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        warn!("manage import task watcher closed");
                        break;
                    }
                };
                if snapshot.id.as_ref() != task_id.as_ref() {
                    continue;
                }
                if !matches!(
                    snapshot.status.as_ref(),
                    "completed" | "cancelled" | "error"
                ) {
                    continue;
                }

                let snapshot_clone = snapshot.clone();
                let _ = cx.update(|cx| {
                    let _i18n = cx.global::<I18n>();
                    match snapshot_clone.status.as_ref() {
                        "completed" => {
                            toast::success(cx, t!("ManagePage.import_completed"));
                        }
                        "cancelled" => {
                            toast::push(cx, t!("ManagePage.import_cancelled"));
                        }
                        "error" => {
                            let message = snapshot_clone
                                .message
                                .as_ref()
                                .map(|message| SharedString::from(message.to_string()))
                                .unwrap_or_else(|| t!("ManagePage.import_failed"));
                            toast::error(cx, message);
                        }
                        _ => {}
                    }
                });
                break;
            }

            Ok::<(), anyhow::Error>(())
        }
    })
    .detach();
}

#[derive(Clone)]
pub(super) enum VersionMutationUiCompletion {
    Deleted,
    Renamed { new_name: String },
}

pub(super) fn watch_version_mutation_task(
    task_id: String,
    completion: VersionMutationUiCompletion,
    instance: SharedString,
    success_message: SharedString,
    view_handle: WeakEntity<ManagePageView>,
    cx: &mut App,
) {
    let task_id: Arc<str> = Arc::from(task_id);
    let mut updates = task_manager::subscribe_task_updates();

    cx.spawn({
        let task_id = task_id.clone();
        async move |cx| {
            let snapshot = loop {
                if let Some(snapshot) = task_manager::snapshot_arc(task_id.as_ref())
                    && snapshot.is_terminal()
                {
                    break snapshot;
                }

                match updates.recv().await {
                    Ok(snapshot)
                        if snapshot.id.as_ref() == task_id.as_ref() && snapshot.is_terminal() =>
                    {
                        break snapshot;
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(
                            skipped,
                            task_id = %task_id,
                            "version mutation watcher lagged; resyncing"
                        );
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        warn!(task_id = %task_id, "version mutation watcher closed");
                        return Ok::<(), anyhow::Error>(());
                    }
                }
            };

            let _ = cx.update(|cx| {
                let _i18n = cx.global::<I18n>();
                match snapshot.status.as_ref() {
                    "completed" => {
                        match &completion {
                            VersionMutationUiCompletion::Deleted => {}
                            VersionMutationUiCompletion::Renamed { new_name } => {
                                cx.update_global(|state: &mut ManagePageState, _cx| {
                                    if state.selected().is_some_and(|v| v.path == instance) {
                                        let renamed = std::path::Path::new(instance.as_ref())
                                            .with_file_name(new_name.as_str());
                                        state.picked_path = Some(renamed.to_string_lossy().into_owned().into());
                                        state.selected_folder = Some(new_name.clone().into());
                                    }
                                });
                            }
                        }
                        let owned = |key: &snapshots::Key| {
                            key.root()
                                .starts_with(std::path::Path::new(instance.as_ref()))
                        };
                        snapshots::invalidate_matching(owned);
                        let _ = view_handle.update(cx, |this, cx| {
                            this.reload_matching(owned, cx);
                            cx.notify();
                        });
                        toast::success(cx, success_message);
                    }
                    "cancelled" => {
                        toast::push(cx, t!("Tasks.status.cancelled"));
                    }
                    "error" => {
                        let message = snapshot
                            .message
                            .as_ref()
                            .map(|message| SharedString::from(message.to_string()))
                            .unwrap_or_else(|| t!("Manage.version_action_failed"));
                        toast::error(cx, message);
                    }
                    _ => {}
                }
            });
            Ok::<(), anyhow::Error>(())
        }
    })
    .detach();
}

pub(super) enum ResourceChange {
    DeleteAssets {
        kind: Option<snapshots::Kind>,
        key: Option<snapshots::Key>,
        folders: Vec<String>,
        paths: Option<tokio::sync::oneshot::Receiver<Vec<std::path::PathBuf>>>,
    },
    DeleteScreenshot(SharedString),
    Server {
        key: Option<snapshots::Key>,
        path: tokio::sync::oneshot::Receiver<std::path::PathBuf>,
    },
    Mod {
        key: snapshots::Key,
        path: SharedString,
    },
}

pub(super) fn watch_resource_mutation(
    task_id: String,
    success_message: SharedString,
    change: ResourceChange,
    cx: &mut Context<ManagePageView>,
) {
    cx.spawn(async move |handle, cx| {
        let terminal = task_manager::wait_for_task(&task_id).await;
        let completed = terminal
            .as_ref()
            .is_ok_and(|snapshot| snapshot.status.as_ref() == "completed");
        let change = match change {
            ResourceChange::DeleteAssets {
                kind,
                key,
                folders,
                paths,
            } => {
                let resolved = paths.and_then(|mut paths| paths.try_recv().ok());
                PublishedChange::Assets {
                    key,
                    kind,
                    folders,
                    resolved,
                }
            }
            ResourceChange::DeleteScreenshot(path) => PublishedChange::Screenshot(path),
            ResourceChange::Server { key, mut path } => PublishedChange::Server {
                key,
                path: path.try_recv().ok(),
            },
            ResourceChange::Mod { key, path } => {
                if completed {
                    crate::core::minecraft::assets::notify_paths_changed(vec![
                        std::path::PathBuf::from(path.as_ref()),
                    ]);
                }
                PublishedChange::Reload(key)
            }
        };
        if !(completed && matches!(change, PublishedChange::Reload(_))) {
            change.update_cache(completed);
            let _ = handle.update(cx, |this, cx| {
                this.reload_matching(|key| change.matches(key), cx)
            });
        }
        cx.update(|cx| match terminal {
            Ok(_) if completed => toast::success(cx, success_message),
            Ok(snapshot) if snapshot.status.as_ref() == "cancelled" => {
                toast::push(cx, t!("Tasks.status.cancelled"))
            }
            Ok(snapshot) => toast::error(
                cx,
                snapshot.message.as_ref().map_or_else(
                    || t!("Manage.asset_action_failed"),
                    |message| SharedString::from(message.as_ref()),
                ),
            ),
            Err(error) => toast::error(cx, SharedString::from(error)),
        })?;
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

enum PublishedChange {
    Assets {
        key: Option<snapshots::Key>,
        kind: Option<snapshots::Kind>,
        folders: Vec<String>,
        resolved: Option<Vec<std::path::PathBuf>>,
    },
    Screenshot(SharedString),
    Server {
        key: Option<snapshots::Key>,
        path: Option<std::path::PathBuf>,
    },
    Reload(snapshots::Key),
}

impl PublishedChange {
    fn matches(&self, key: &snapshots::Key) -> bool {
        use snapshots::Kind;
        match self {
            Self::Assets {
                kind,
                key: expected,
                resolved,
                ..
            } => {
                kind.is_some_and(|kind| {
                    key.kind() == kind
                        || (kind == snapshots::Kind::World
                            && key.kind() == snapshots::Kind::WorldSizes)
                }) && if let Some(paths) = resolved {
                    paths.iter().any(|path| key.contains_path(path))
                } else {
                    expected
                        .as_ref()
                        .is_some_and(|expected| key.root() == expected.root())
                }
            }
            Self::Screenshot(path) => {
                key.kind() == Kind::Screenshot
                    && key.contains_path(std::path::Path::new(path.as_ref()))
            }
            Self::Server {
                key: expected,
                path,
            } => {
                key.kind() == Kind::Server
                    && path.as_ref().map_or_else(
                        || expected.as_ref() == Some(key),
                        |path| key.contains_path(path),
                    )
            }
            Self::Reload(expected) => key == expected,
        }
    }

    fn update_cache(&self, completed: bool) {
        use snapshots::Snapshot;
        snapshots::update_matching(
            |key| self.matches(key),
            |key, value| {
                if !completed {
                    return None;
                }
                match (self, value) {
                    (
                        Self::Assets {
                            resolved, folders, ..
                        },
                        Snapshot::Assets(entries),
                    ) => {
                        if resolved.is_none() && key.kind() != snapshots::Kind::Mod {
                            return None;
                        }
                        let remove = |entry: &ManageAssetEntry| {
                            if let Some(paths) = resolved {
                                let path = std::path::Path::new(entry.file_path.as_ref());
                                paths.iter().any(|removed| removed == path)
                            } else {
                                folders
                                    .iter()
                                    .any(|folder| folder == entry.folder_name.as_ref())
                            }
                        };
                        if !entries.iter().any(remove) {
                            return Some(value.clone());
                        }
                        Some(Snapshot::Assets(
                            entries
                                .iter()
                                .filter(|entry| !remove(entry))
                                .cloned()
                                .collect(),
                        ))
                    }
                    (Self::Screenshot(path), Snapshot::Screenshots(entries)) => {
                        Some(Snapshot::Screenshots(
                            entries
                                .iter()
                                .filter(|entry| &entry.image_path != path)
                                .cloned()
                                .collect(),
                        ))
                    }
                    _ => None,
                }
            },
        );
    }
}

pub(super) fn watch_levilamina_install_task(
    task_id: String,
    instance: std::path::PathBuf,
    cx: &mut App,
) {
    let wait_task = gpui_tokio::Tokio::spawn_result(cx, async move {
        task_manager::wait_for_task(&task_id)
            .await
            .map_err(anyhow::Error::msg)
    });
    cx.spawn(async move |_cx| {
        if wait_task
            .await
            .is_ok_and(|snapshot| snapshot.status.as_ref() == "completed")
        {
            crate::core::version::catalog_events::notify_local_versions_changed([instance]);
        }
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

pub(super) fn launch_map_version(
    version: &ManagedVersionEntry,
    asset: &ManageAssetEntry,
    cx: &mut Context<ManagePageView>,
) {
    if let Some(folder) = asset.gdk_user.as_ref()
        && !crate::core::minecraft::player_directory::is_shared(folder)
        && let Some(xuid) = crate::ui::components::gdk_player::active_xuid(cx)
        && cx.global::<ManagePageState>().account_folder(xuid).as_ref() != Some(folder)
    {
        crate::ui::components::toast::error(cx, t!("CloudSaves.wrong_player"));
        return;
    }
    let encoded_folder: String = byte_serialize(asset.folder_name.as_ref().as_bytes()).collect();
    version.launch(
        Some(format!("minecraft://?load={encoded_folder}").into()),
        cx,
    );
}
pub(super) fn selected_asset_folder_names(state: &ManagePageState) -> Vec<String> {
    let selected_keys = state
        .selected_asset_keys
        .iter()
        .cloned()
        .collect::<HashSet<_>>();
    state
        .assets
        .iter()
        .filter(|asset| selected_keys.contains(&asset.key))
        .map(|asset| asset.folder_name.to_string())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct VersionListSignature {
    versions_revision: u64,
    versions_len: usize,
    query: SharedString,
    sort: super::state::LibrarySort,
}

impl VersionListSignature {
    pub(super) fn from_state(state: &ManagePageState) -> Self {
        Self {
            versions_revision: state.versions_revision,
            versions_len: state.versions.len(),
            query: SharedString::from(state.search_query.trim().to_string()),
            sort: state.library_sort,
        }
    }
}

#[derive(Default)]
pub(super) struct VersionListRenderCache {
    signature: Option<VersionListSignature>,
    filtered_indices: Rc<[usize]>,
}

pub(super) enum VersionListRefresh {
    Unchanged,
    ContentChanged,
    QueryChanged,
}

impl VersionListRenderCache {
    pub(super) fn refresh(&mut self, state: &ManagePageState) -> VersionListRefresh {
        let signature = VersionListSignature::from_state(state);
        if self.signature.as_ref() == Some(&signature) {
            return VersionListRefresh::Unchanged;
        }

        let query_changed = self
            .signature
            .as_ref()
            .is_some_and(|previous| previous.query != signature.query || previous.sort != signature.sort);
        self.filtered_indices = build_filtered_version_indices(state, &signature).into();
        self.signature = Some(signature);
        if query_changed {
            VersionListRefresh::QueryChanged
        } else {
            VersionListRefresh::ContentChanged
        }
    }

    pub(super) fn filtered_indices(&self) -> Rc<[usize]> {
        self.filtered_indices.clone()
    }
}

pub(super) fn build_filtered_version_indices(
    state: &ManagePageState,
    signature: &VersionListSignature,
) -> Vec<usize> {
    let query = signature.query.as_ref();
    let needle = query.to_ascii_lowercase();
    let mut indices = state
        .versions
        .iter()
        .enumerate()
        .filter(|(_, version)| {
            version
                .folder
                .as_ref()
                .to_ascii_lowercase()
                .contains(&needle)
                || version.name.as_ref().to_ascii_lowercase().contains(&needle)
                || version
                    .version
                    .as_ref()
                    .to_ascii_lowercase()
                    .contains(&needle)
                || version
                    .manifest_version
                    .as_ref()
                    .to_ascii_lowercase()
                    .contains(&needle)
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    use super::state::LibrarySort;
    match signature.sort {
        LibrarySort::Recent => indices.sort_by_cached_key(|&i| std::cmp::Reverse(state.versions[i].game_info.last_play_time)),
        LibrarySort::Name => indices.sort_by_cached_key(|&i| state.versions[i].display_name().to_lowercase()),
        LibrarySort::PlayTime => indices.sort_by_cached_key(|&i| std::cmp::Reverse(state.versions[i].game_info.total_play_time)),
    }
    indices
}
pub(super) fn resolve_asset_by_key(
    state: &ManagePageState,
    key: &SharedString,
) -> Option<ManageAssetEntry> {
    state.assets.iter().find(|asset| asset.key == *key).cloned()
}

pub(super) fn resolve_screenshot_by_key(
    state: &ManagePageState,
    key: &SharedString,
) -> Option<ManageScreenshotEntry> {
    state
        .screenshots
        .iter()
        .find(|entry| entry.key == *key)
        .cloned()
}

pub(super) fn resolve_server_by_key(
    state: &ManagePageState,
    key: &SharedString,
) -> Option<ManageServerEntry> {
    state
        .servers
        .iter()
        .find(|entry| entry.key == *key)
        .cloned()
}

pub(super) fn is_asset_tab(tab: ManageTab) -> bool {
    matches!(
        tab,
        ManageTab::Mod
            | ManageTab::ResourcePack
            | ManageTab::SkinPack
            | ManageTab::Cape
            | ManageTab::Map
    )
}

pub(super) fn is_gdk_user_scoped_tab(tab: ManageTab) -> bool {
    matches!(
        tab,
        ManageTab::Map | ManageTab::Screenshot | ManageTab::Server | ManageTab::ResourcePack | ManageTab::SkinPack | ManageTab::Cape
    )
}

pub(super) fn mini_icon_button(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    icon_path: &'static str,
) -> Stateful<Div> {
    icon_action(colors, id, icon_path)
}

pub(super) fn toolbar_glyph_button(
    id: impl Into<ElementId>,
    icon_path: &'static str,
    colors: &ThemeColors,
) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(24.))
        .h(px(24.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .opacity(0.96)
        .child(
            svg()
                .path(icon_path)
                .w(px(18.))
                .h(px(18.))
                .text_color(colors.text_secondary),
        )
}

pub(super) fn compact_icon_button(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    icon_path: &'static str,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(32.))
        .flex_none()
        .rounded(px(7.))
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(transparent_black())
        .hover(|style| style.bg(colors.surface_hover))
        .focus_visible(|style| style.border_color(colors.accent_text))
        .cursor_pointer()
        .active(|style| style.opacity(0.8))
        .child(
            svg()
                .path(icon_path)
                .size(px(16.))
                .text_color(colors.text_primary),
        )
}

pub(super) fn labelled_compact_icon_button(
    colors: &ThemeColors,
    id: impl Into<ElementId>,
    icon_path: &'static str,
    label: SharedString,
) -> Stateful<Div> {
    crate::ui::components::tooltip::Tooltip::new(label)
        .attach(compact_icon_button(colors, id, icon_path).tab_index(0))
}

pub(super) fn icon_badge(colors: &ThemeColors, icon_path: &'static str) -> Div {
    div()
        .w(px(40.))
        .h(px(40.))
        .rounded(px(crate::ui::theme::tokens::radius::SM))
        .bg(Hsla {
            a: 0.12,
            ..colors.accent
        })
        .border_1()
        .border_color(Hsla {
            a: 0.14,
            ..colors.border
        })
        .flex()
        .items_center()
        .justify_center()
        .child(
            svg()
                .path(icon_path)
                .w(px(18.))
                .h(px(18.))
                .text_color(colors.accent),
        )
}

pub(super) fn formatted_single_line(
    text: impl Into<SharedString>,
    colors: &ThemeColors,
    size: Pixels,
    color: Hsla,
) -> AnyElement {
    div()
        .overflow_hidden()
        .child(
            MinecraftFormattedText::new(text.into(), colors)
                .text_size(size)
                .line_height(relative(1.2))
                .color(color)
                .wrap(false),
        )
        .into_any_element()
}

pub(super) fn error_panel(colors: &ThemeColors, error: SharedString) -> AnyElement {
    div()
        .w_full()
        .h_full()
        .rounded(px(crate::ui::theme::tokens::radius::MD))
        .bg(Hsla {
            a: 0.10,
            ..colors.danger
        })
        .p(px(16.))
        .text_size(px(13.))
        .line_height(relative(1.5))
        .text_color(colors.danger)
        .child(error)
        .into_any_element()
}

pub(super) fn clamp_scroll_at_edges(
    scroll_handle: &ScrollHandle,
    event: &ScrollWheelEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let offset = scroll_handle.offset();
    let max_offset = scroll_handle.max_offset();
    let delta_y = scroll_event_delta_y(event);
    let at_bottom = offset.y <= -max_offset.height;
    let at_top = offset.y >= px(0.);

    if (at_bottom && delta_y < Pixels::ZERO) || (at_top && delta_y > Pixels::ZERO) {
        scroll_handle.set_offset(point(offset.x, offset.y.clamp(-max_offset.height, px(0.))));
        window.prevent_default();
        cx.stop_propagation();
    }
}

pub(super) fn scroll_event_delta_y(event: &ScrollWheelEvent) -> Pixels {
    match event.delta {
        ScrollDelta::Pixels(delta) => delta.y,
        ScrollDelta::Lines(delta) => px(delta.y * 20.0),
    }
}

pub(super) fn mod_type_label(raw: &str, i18n: &crate::ui::state::i18n::I18n) -> SharedString {
    match raw.trim() {
        "mod-native" => i18n
            .lookup("AssetManager.mod_type_mod_native")
            .unwrap_or_else(|| SharedString::from("BLoader Native")),
        "mod-preload" => i18n
            .lookup("AssetManager.mod_type_mod_preload")
            .unwrap_or_else(|| SharedString::from("BLoader Preload")),
        "hot-native" => i18n
            .lookup("AssetManager.mod_type_hot_native")
            .unwrap_or_else(|| SharedString::from("BLoader Window-Ready")),
        "hot-inject" => i18n
            .lookup("AssetManager.mod_type_hot_inject")
            .unwrap_or_else(|| SharedString::from("BLoader Delayed Load")),
        "preload-native" => SharedString::from("PreLoader (preload-native)"),
        "native" => SharedString::from("LeviLamina (native)"),
        "lse-quickjs" => SharedString::from("LeviLamina (lse-quickjs)"),
        value if !value.is_empty() => SharedString::from(value.to_string()),
        _ => SharedString::from("Unknown"),
    }
}
