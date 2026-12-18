use crate::core::version::game_info::GameInfo;
use crate::core::version::launch_versions::LaunchVersionEntry;
use crate::old_ui::state::local_versions::LocalVersionsState;
use crate::old_ui::views::manage::state::{ManagePageState, ManagedModLoader, ManagedVersionEntry};
use gpui::{App, AppContext, BorrowAppContext, Context, SharedString, Subscription};
use gpui_hooks::hooks::{UseRefHook, UseStateHook};
use std::path::Path;
use std::sync::Arc;

// Both interfaces must use the same refresh queue and instance runtime cache.
pub(crate) use crate::ui::hooks::local_versions::*;

fn managed_versions_from_snapshot(state: &LocalVersionsSnapshot) -> Vec<ManagedVersionEntry> {
    state
        .versions
        .iter()
        .map(|version| ManagedVersionEntry {
            folder: SharedString::from(version.folder.clone()),
            name: SharedString::from(version.name.clone()),
            version: SharedString::from(version.version.clone()),
            manifest_version: SharedString::from(version.manifest_version.clone()),
            path: SharedString::from(version.path.clone()),
            kind: SharedString::from(version.kind.clone()),
            icon_path: version
                .custom_icon_path
                .as_ref()
                .map(|icon_path| SharedString::from(icon_path.clone())),
            mod_loaders: Arc::from(
                version
                    .mod_loaders
                    .iter()
                    .map(|loader| ManagedModLoader {
                        id: SharedString::from(loader.id.clone()),
                        name: SharedString::from(loader.name.clone()),
                        version: SharedString::from(loader.version.clone()),
                    })
                    .collect::<Vec<_>>(),
            ),
            game_info: version.game_info.clone(),
        })
        .collect()
}

fn local_versions_snapshot_changed(
    previous: &LocalVersionsSnapshot,
    current: &LocalVersionsSnapshot,
) -> bool {
    // versions 只随 revision 递增而变化，比较 revision 即可避免逐元素深比较。
    previous.revision != current.revision
        || previous.loaded != current.loaded
        || previous.loading != current.loading
        || previous.error != current.error
}

pub fn use_versions<Hooks, View>(hooks: &Hooks, cx: &mut Context<View>) -> LocalVersionsSnapshot
where
    Hooks: UseStateHook + UseRefHook,
    View: 'static,
{
    let snapshot_state = hooks.use_state(|| snapshot(cx));
    let subscription = hooks.use_ref(|| None::<Subscription>);

    if subscription.borrow().is_none() {
        let snapshot_state = snapshot_state.clone();
        let observer = cx.observe_global::<LocalVersionsState>(move |_, cx| {
            let current = snapshot(cx);
            if snapshot_state.with(|value| local_versions_snapshot_changed(value, &current)) {
                snapshot_state.set(current);
                cx.notify();
            }
        });
        *subscription.borrow_mut() = Some(observer);
    }

    let current = snapshot(cx);
    if snapshot_state.with(|value| local_versions_snapshot_changed(value, &current)) {
        snapshot_state.set(current.clone());
    }

    if !current.loaded && !current.loading && current.versions.is_empty() {
        ensure_loaded(VersionRefresh::IfNeeded, cx);
    }

    current
}

pub(crate) fn sync_game_info(
    path: &Path,
    info: Arc<GameInfo>,
    revision: u64,
    versions: Arc<[LaunchVersionEntry]>,
    cx: &mut App,
) {
    if cx.try_global::<ManagePageState>().is_none() {
        return;
    }
    cx.update_global(|state: &mut ManagePageState, _| {
        if let Some(index) = state
            .versions
            .iter()
            .position(|version| Path::new(version.path.as_ref()) == path)
        {
            Arc::make_mut(&mut state.versions)[index].game_info = info;
        }
        state.versions_revision = revision;
        state.versions_source = versions;
    });
}

pub(crate) fn sync_manage_page_state(cx: &mut App) {
    if cx.try_global::<ManagePageState>().is_none() {
        return;
    }
    let snapshot = snapshot(cx);
    let already_synced = cx.read_global(|state: &ManagePageState, _cx| {
        state.versions_revision == snapshot.revision
            && state.loaded == snapshot.loaded
            && state.loading == snapshot.loading
            && state.error == snapshot.error
    });
    if already_synced {
        return;
    }

    cx.update_global(|state: &mut ManagePageState, _cx| {
        state.versions_revision = snapshot.revision;
        state.loaded = snapshot.loaded;
        state.loading = snapshot.loading;
        state.error = snapshot.error.clone();
        // Reuse the already-converted list for cache-prime/loading revisions.
        if !Arc::ptr_eq(&state.versions_source, &snapshot.versions) {
            state.versions = Arc::from(managed_versions_from_snapshot(&snapshot));
            state.versions_source = snapshot.versions.clone();
        }

        if let Some(selected) = state.selected_folder.clone() {
            let exists = state
                .versions
                .iter()
                .any(|version| version.folder == selected);
            if !exists && !state.loading {
                state.selected_folder =
                    state.versions.first().map(|version| version.folder.clone());
            }
        } else {
            state.selected_folder = state.versions.first().map(|version| version.folder.clone());
        }
    });
}
