//! Instance-scoped world snapshots. Connections are managed in Settings.
mod credentials;
mod presentation;
mod storage_settings;

pub(crate) use storage_settings::StorageSettings;

use crate::core::minecraft::{
    cloud_saves::{
        self, Connection, Destination, Failure, Scope, Snapshot,
        profiles::{Catalog, Profile},
        simulated::{self as simulated_saves, SimulatedWorld},
    },
    paths::GameDataRoot,
    player_directory::Evidence,
    xbox_saves::{self, XboxWorld},
};
use crate::ui::components::{dropdown::DropdownOverlayState, input::InputState};
use crate::ui::window::import::ImportWindowTarget;
use gpui::*;
use std::path::PathBuf;
use storage_settings::StorageSessions;

#[derive(Clone)]
pub(crate) struct LocalWorld {
    pub title: SharedString,
    pub path: PathBuf,
    pub date: Option<SharedString>,
}

#[derive(Clone)]
pub(crate) struct LocalPlayer {
    folder: SharedString,
    evidence: Evidence,
    label: SharedString,
}

impl LocalPlayer {
    pub(crate) fn new(
        folder: SharedString,
        evidence: Evidence,
        label: SharedString,
    ) -> Option<Self> {
        cloud_saves::valid_player(&folder).then_some(Self {
            folder,
            evidence,
            label,
        })
    }
}

fn include_saved_players(players: &mut Vec<LocalPlayer>, cx: &App) {
    use crate::core::minecraft::player_directory::{RecordedXuid, folder_id};
    let Some(state) = cx.try_global::<crate::ui::state::bedrock_auth::BedrockAuthState>() else {
        return;
    };
    let mut add = |id, name: &str| {
        let folder = folder_id(id).to_string();
        if id != 0 && !name.is_empty() && !players.iter().any(|p| p.folder.as_ref() == folder) {
            players.push(LocalPlayer {
                evidence: Evidence::new(&folder, RecordedXuid::Value(id)),
                folder: folder.into(),
                label: name.to_owned().into(),
            });
        }
    };
    for account in state
        .snapshot
        .accounts
        .iter()
        .chain(state.snapshot.profile.iter())
    {
        if let Ok(id) = account.xuid.parse::<u64>() {
            add(id, &account.gamertag);
        }
    }
    if let Some((id, name)) = crate::core::bedrock_auth::system_player_identity() {
        add(id, &name);
    }
}

struct PendingBackup {
    world: LocalWorld,
    label: Entity<InputState>,
}

fn open_settings(host: AnyWindowHandle, cx: &mut App) {
    let _ = cx.update_window(host, |_, window, cx| {
        if crate::ui::interface::old_active(cx) {
            crate::old_ui::views::settings::open_cloud_storage(cx);
        } else {
            crate::ui::views::settings::open_cloud_storage(cx);
        }
        if window.is_minimized() {
            window.restore_window();
        }
        window.activate_window();
    });
}

#[derive(Default)]
struct Sessions(Vec<(AnyWindowHandle, WeakEntity<Manager>)>);
impl Global for Sessions {}

pub(crate) fn initialize(cx: &mut App) {
    StorageSessions::ensure(cx);
}

pub(crate) fn open(
    version: crate::ui::views::manage::state::ManagedVersionEntry,
    root: Option<GameDataRoot>,
    player: Option<SharedString>,
    mut players: Vec<LocalPlayer>,
    mut worlds: Vec<LocalWorld>,
    host: AnyWindowHandle,
    cx: &mut App,
) {
    let gdk = version.is_gdk();
    if gdk {
        include_saved_players(&mut players, cx);
    }
    let selected = player
        .as_ref()
        .and_then(|id| players.iter().find(|p| &p.folder == id))
        .or_else(|| {
            let active = crate::ui::components::gdk_player::active_xuid(cx)?;
            players.iter().find(|p| p.evidence.matches(active))
        });
    if gdk && selected.is_none() {
        worlds.clear();
    }
    let player = selected.map(|p| p.folder.clone());
    let scope = Scope::new(&version.folder, &version.path, player.as_deref());
    let target = ImportWindowTarget::locked(
        version.folder.clone(),
        version.folder,
        version.version,
        player,
        selected.map(|p| p.label.clone()),
    );
    let previous = cx.try_global::<Sessions>().and_then(|sessions| {
        sessions.0.iter().find_map(|(handle, weak)| {
            let view = weak.upgrade()?;
            (view.read(cx).instance_path == version.path).then_some((*handle, view))
        })
    });
    if let Some((handle, view)) = previous
        && cx
            .update_window(handle, |_, window, cx| {
                if window.is_minimized() {
                    window.restore_window();
                }
                view.update(cx, |manager, cx| {
                    if !manager.busy {
                        manager.pending = None;
                        if manager.scope != scope || manager.root != root {
                            manager.clear_snapshots();
                        }
                        manager.scope = scope.clone();
                        manager.players = players.clone();
                        manager.root = root.clone();
                        manager.worlds = worlds.clone();
                        manager.target = target.clone();
                        manager.host = host;
                        cx.notify();
                    }
                });
                window.activate_window();
            })
            .is_ok()
    {
        return;
    }
    StorageSessions::ensure(cx);
    let title = t!("CloudSaves.title");
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::centered(size(px(840.), px(552.)), cx)),
        window_min_size: Some(size(px(700.), px(432.))),
        titlebar: Some(TitlebarOptions {
            title: Some(title.clone()),
            appears_transparent: false,
            ..Default::default()
        }),
        ..Default::default()
    };
    if cx
        .open_window(opts, move |window, cx| {
            window.set_title(&title);
            let owner = window.window_handle().window_id().as_u64();
            let view = cx.new(|cx| {
                let mut menu = cx
                    .global::<DropdownOverlayState>()
                    .revision_for_window(owner);
                let storage = cx.global::<StorageSessions>();
                let mut last_player = crate::ui::components::gdk_player::active_xuid(cx);
                Manager {
                    scope,
                    instance_path: version.path,
                    root,
                    gdk,
                    players,
                    target,
                    worlds,
                    host,
                    history: vec![],
                    history_loaded: false,
                    profile: storage
                        .catalog
                        .as_ref()
                        .and_then(Catalog::selected)
                        .cloned(),
                    revision: storage.revision,
                    pending: None,
                    downloaded: None,
                    busy: false,
                    status: None,
                    error: None,
                    view: CloudView::Local,
                    xbox_worlds: Vec::new(),
                    xbox_loaded: false,
                    simulated_worlds: Vec::new(),
                    simulated_loaded: false,
                    simulated_source: None,
                    _dropdown: cx.observe_global::<DropdownOverlayState>(move |_, cx| {
                        let next = cx
                            .global::<DropdownOverlayState>()
                            .revision_for_window(owner);
                        if menu != next {
                            menu = next;
                            cx.notify();
                        }
                    }),
                    refresh_requested: false,
                    next_player: None,
                    _account: cx
                        .observe_global::<crate::ui::state::bedrock_auth::BedrockAuthState>(
                            move |s: &mut Manager, cx| {
                                let active = crate::ui::components::gdk_player::active_xuid(cx);
                                if s.gdk && active != last_player {
                                    include_saved_players(&mut s.players, cx);
                                    last_player = active;
                                    s.next_player = active
                                        .and_then(|id| {
                                            s.players.iter().find(|p| p.evidence.matches(id))
                                        })
                                        .map(|p| p.folder.clone());
                                    cx.notify();
                                }
                            },
                        ),
                    _storage: cx.observe_global::<StorageSessions>(|s: &mut Manager, cx| {
                        let storage = cx.global::<StorageSessions>();
                        if storage.revision != s.revision {
                            s.revision = storage.revision;
                            s.profile = storage
                                .catalog
                                .as_ref()
                                .and_then(Catalog::selected)
                                .cloned();
                            s.clear_snapshots();
                        }
                        cx.notify();
                    }),
                }
            });
            let sessions = cx.default_global::<Sessions>();
            sessions.0.retain(|(_, weak)| weak.upgrade().is_some());
            sessions.0.push((window.window_handle(), view.downgrade()));
            let guard = view.clone();
            window.on_window_should_close(cx, move |_, cx| !guard.read(cx).busy);
            window.activate_window();
            cx.new(|cx| crate::ui::runtime::root_view::RootView::new(view, window, cx))
        })
        .is_err()
    {
        crate::ui::components::toast::error(cx, t!("CloudSaves.storage_error"));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CloudView {
    Local,
    Remote,
    Xbox,
    Simulated,
}

struct Manager {
    scope: Scope,
    instance_path: SharedString,
    root: Option<GameDataRoot>,
    gdk: bool,
    players: Vec<LocalPlayer>,
    target: ImportWindowTarget,
    worlds: Vec<LocalWorld>,
    host: AnyWindowHandle,
    history: Vec<Snapshot>,
    history_loaded: bool,
    profile: Option<Profile>,
    revision: u64,
    pending: Option<PendingBackup>,
    downloaded: Option<(Snapshot, PathBuf)>,
    busy: bool,
    status: Option<SharedString>,
    error: Option<Failure>,
    view: CloudView,
    xbox_worlds: Vec<XboxWorld>,
    xbox_loaded: bool,
    simulated_worlds: Vec<SimulatedWorld>,
    simulated_loaded: bool,
    simulated_source: Option<SharedString>,
    refresh_requested: bool,
    next_player: Option<SharedString>,
    _account: Subscription,
    _storage: Subscription,
    _dropdown: Subscription,
}

enum Job {
    FindMaps(GameDataRoot, SharedString),
    Refresh(Connection),
    Upload(Connection, LocalWorld),
    Download(Connection, Snapshot, PathBuf),
    Preview(Snapshot, PathBuf),
    XboxRefresh,
    XboxImport(XboxWorld),
    XboxBackup(Connection, XboxWorld),
    XboxExport(XboxWorld, PathBuf),
    SimulatedRefresh(PathBuf, Option<Connection>, Option<Evidence>),
    SimulatedImport(SimulatedWorld),
    SimulatedBackup(Connection, SimulatedWorld),
    SimulatedExport(SimulatedWorld, PathBuf),
}
enum Outcome {
    Maps(Vec<LocalWorld>),
    History(Vec<Snapshot>),
    Uploaded(Snapshot),
    Saved(Snapshot, PathBuf),
    Restored(PathBuf),
    Preview(PathBuf),
    XboxWorlds(Vec<XboxWorld>),
    XboxImport(PathBuf),
    XboxBacked(Snapshot),
    XboxExported(PathBuf),
    SimulatedWorlds(String, Vec<SimulatedWorld>),
    SimulatedImport(PathBuf),
    SimulatedBacked(Snapshot),
    SimulatedExported(PathBuf),
}

impl Job {
    fn perform(self, scope: Scope) -> Result<Outcome, Failure> {
        match self {
            Self::FindMaps(root, id) => cloud_saves::local_worlds(&root, &id).map(|rows| {
                Outcome::Maps(
                    rows.into_iter()
                        .map(|row| LocalWorld {
                            title: row.level_name.unwrap_or(row.folder_name).into(),
                            path: row.folder_path.into(),
                            date: row.modified.map(|s| {
                                s.split('T').next().unwrap_or(&s).replace('-', "/").into()
                            }),
                        })
                        .collect(),
                )
            }),
            Self::Refresh(store) => scope.history(&store).map(Outcome::History),
            Self::Upload(store, world) => scope
                .upload(&store, &world.path, &world.title)
                .map(Outcome::Uploaded),
            Self::Download(store, row, dir) => {
                if row.incremental.is_some() {
                    scope.restore(&store, &row, &dir).map(Outcome::Restored)
                } else {
                    scope
                        .save_copy(&store, &row, &dir)
                        .map(|path| Outcome::Saved(row, path))
                }
            }
            Self::Preview(entry, path) => scope.preview(&entry, path).map(Outcome::Preview),
            Self::XboxRefresh => xbox_saves::list_worlds().map(Outcome::XboxWorlds),
            Self::XboxImport(world) => xbox_saves::staged_export(&world).map(Outcome::XboxImport),
            Self::XboxBackup(store, world) => {
                let staged = tempfile::tempdir().map_err(|_| Failure::Storage)?;
                world.extract_to(staged.path())?;
                scope
                    .upload(&store, staged.path(), &world.title)
                    .map(Outcome::XboxBacked)
            }
            Self::XboxExport(world, directory) => {
                xbox_saves::export_to_directory(&world, &directory).map(Outcome::XboxExported)
            }
            Self::SimulatedRefresh(instance_dir, store, player) => {
                simulated_saves::list_worlds(&instance_dir, store.as_ref(), player)
                    .map(|(source, worlds)| Outcome::SimulatedWorlds(source, worlds))
            }
            Self::SimulatedImport(world) => {
                simulated_saves::staged_export(&world).map(Outcome::SimulatedImport)
            }
            Self::SimulatedBackup(store, world) => {
                let staged = tempfile::tempdir().map_err(|_| Failure::Storage)?;
                world.extract_to(staged.path())?;
                scope
                    .upload(&store, staged.path(), &world.title)
                    .map(Outcome::SimulatedBacked)
            }
            Self::SimulatedExport(world, directory) => {
                simulated_saves::export_to_directory(&world, &directory)
                    .map(Outcome::SimulatedExported)
            }
        }
    }
}

impl Manager {
    fn refresh_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || cx.global::<StorageSessions>().busy {
            return;
        }
        let store = self.connection(cx).cloned();
        match self.view {
            CloudView::Remote => {
                if let Some(store) = store {
                    self.run(Job::Refresh(store), window, cx);
                }
            }
            CloudView::Simulated if self.profile.is_none() || store.is_some() => {
                let player = self
                    .players
                    .iter()
                    .find(|p| Some(&p.folder) == self.target.user_id.as_ref())
                    .map(|p| p.evidence);
                self.run(
                    Job::SimulatedRefresh(self.instance_path.as_ref().into(), store, player),
                    window,
                    cx,
                );
            }
            CloudView::Xbox => self.run(Job::XboxRefresh, window, cx),
            _ => {}
        }
    }

    fn clear_snapshots(&mut self) {
        self.refresh_requested = self.view != CloudView::Local;
        self.simulated_worlds.clear();
        self.simulated_loaded = false;
        self.simulated_source = None;
        self.history.clear();
        self.history_loaded = false;
        self.pending = None;
        self.downloaded = None;
        self.error = None;
        self.status = None;
    }

    fn open_backup(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(world) = self.worlds.get(index) {
            let label = cx.new(|cx| {
                let mut editor = InputState::new(window, cx);
                editor.set_placeholder(t!("CloudSaves.backup_label"), cx);
                editor
            });
            self.pending = Some(PendingBackup {
                world: world.clone(),
                label,
            });
            self.downloaded = None;
            self.error = None;
            self.status = None;
            cx.notify();
        }
    }

    fn confirm_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(backup) = &self.pending
            && let Some(conn) = self.connection(cx).cloned()
        {
            let mut world = backup.world.clone();
            let title = backup.label.read(cx).value();
            match cloud_saves::snapshot_title(&title) {
                Ok(label) => {
                    if let Some(label) = label {
                        world.title = label.to_owned().into();
                    }
                    self.run(Job::Upload(conn, world), window, cx);
                }
                Err(error) => {
                    self.error = Some(error);
                    cx.notify();
                }
            }
        }
    }

    fn select_player(&mut self, id: &SharedString, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.target.user_id.as_ref() == Some(id) {
            return;
        }
        if let Some(player) = self.players.iter().find(|p| &p.folder == id)
            && let Some(root) = self.root.clone()
            && let Some(instance) = self.target.version_folder.as_ref()
        {
            self.scope = Scope::new(instance, &self.instance_path, Some(&player.folder));
            self.target.user_id = Some(player.folder.clone());
            self.target.player_label = Some(player.label.clone());
            self.worlds.clear();
            self.clear_snapshots();
            self.run(Job::FindMaps(root, id.clone()), window, cx);
        }
    }

    fn connection<'a>(&self, cx: &'a App) -> Option<&'a Connection> {
        let storage = cx.global::<StorageSessions>();
        (!storage.busy
            && storage.revision == self.revision
            && (!self.gdk || self.target.user_id.is_some()))
        .then_some(storage.connection.as_ref())
        .flatten()
    }

    fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.busy = busy;
        cx.update_global(|_: &mut Sessions, _| {});
        cx.notify();
    }

    fn run(&mut self, job: Job, window: &mut Window, cx: &mut Context<Self>) {
        let needs_connection = matches!(
            &job,
            Job::Refresh(..)
                | Job::Upload(..)
                | Job::Download(..)
                | Job::XboxBackup(..)
                | Job::SimulatedBackup(..)
        );
        if self.busy || (needs_connection && self.connection(cx).is_none()) {
            return;
        }
        self.status = Some(match job {
            Job::Upload(..) | Job::XboxBackup(..) | Job::SimulatedBackup(..) => {
                t!("CloudSaves.uploading")
            }
            Job::Download(_, ref row, _) if row.incremental.is_some() => {
                t!("CloudSaves.restoring_directory")
            }
            Job::Download(..) => t!("CloudSaves.downloading"),
            Job::Preview(..) => t!("CloudSaves.checking"),
            Job::Refresh(..) => t!("CloudSaves.reading"),
            Job::FindMaps(..) => t!("CloudSaves.finding_player"),
            Job::XboxRefresh => t!("CloudSaves.xbox_reading"),
            Job::XboxImport(..) | Job::XboxExport(..) => t!("CloudSaves.xbox_working"),
            Job::SimulatedRefresh(..) => t!("CloudSaves.simulated_reading"),
            Job::SimulatedImport(..) | Job::SimulatedExport(..) => {
                t!("CloudSaves.simulated_working")
            }
        });
        self.pending = None;
        self.error = None;
        self.set_busy(true, cx);
        let scope = self.scope.clone();
        let revision = self.revision;
        cx.spawn_in(window, async move |view, cx| {
            let result = crate::tasks::runtime::blocking::run_io(move || job.perform(scope))
                .await
                .unwrap_or(Err(Failure::Storage));
            let _ = view.update_in(cx, |s, _window, cx| {
                s.set_busy(false, cx);
                s.status = None;
                if revision != cx.global::<StorageSessions>().revision
                    && !matches!(result, Ok(Outcome::Maps(_)))
                {
                    return;
                }
                match result {
                    Ok(Outcome::Maps(worlds)) => s.worlds = worlds,
                    Ok(Outcome::History(rows)) => {
                        s.history = rows;
                        s.history_loaded = true;
                        s.view = CloudView::Remote;
                    }
                    Ok(Outcome::Uploaded(row)) => {
                        s.history.insert(0, row);
                        s.view = CloudView::Remote;
                        s.status = Some(match s.profile.as_ref().map(|p| &p.destination) {
                            Some(Destination::Folder(_)) => t!("CloudSaves.copied"),
                            _ => t!("CloudSaves.uploaded"),
                        });
                    }
                    Ok(Outcome::Restored(path)) => {
                        s.status = Some(t!(
                            "CloudSaves.directory_ready",
                            name = path.file_name().unwrap_or_default().to_string_lossy()
                        ));
                    }
                    Ok(Outcome::Saved(entry, path)) => {
                        s.status = Some(t!(
                            "CloudSaves.verified",
                            name = path.file_name().unwrap_or_default().to_string_lossy()
                        ));
                        s.downloaded = Some((entry, path));
                    }
                    Ok(Outcome::Preview(path)) => {
                        s.downloaded = None;
                        crate::ui::window::import::open_import_window(path, s.target.clone(), cx);
                    }
                    Ok(Outcome::XboxWorlds(rows)) => {
                        s.xbox_worlds = rows;
                        s.xbox_loaded = true;
                    }
                    Ok(Outcome::XboxImport(path)) => {
                        s.status = Some(t!("CloudSaves.xbox_import_ready"));
                        crate::ui::window::import::open_import_window(path, s.target.clone(), cx);
                    }
                    Ok(Outcome::XboxBacked(row)) => {
                        s.history.insert(0, row);
                        s.status = Some(t!("CloudSaves.xbox_backup_done"));
                    }
                    Ok(Outcome::XboxExported(path)) => {
                        s.status = Some(t!(
                            "CloudSaves.xbox_exported",
                            name = path.file_name().unwrap_or_default().to_string_lossy()
                        ));
                    }
                    Ok(Outcome::SimulatedWorlds(source, rows)) => {
                        s.simulated_worlds = rows;
                        s.simulated_loaded = true;
                        s.simulated_source = Some(source.into());
                    }
                    Ok(Outcome::SimulatedImport(path)) => {
                        s.status = Some(t!("CloudSaves.simulated_import_ready"));
                        crate::ui::window::import::open_import_window(path, s.target.clone(), cx);
                    }
                    Ok(Outcome::SimulatedBacked(row)) => {
                        s.history.insert(0, row);
                        s.status = Some(t!("CloudSaves.simulated_backup_done"));
                    }
                    Ok(Outcome::SimulatedExported(path)) => {
                        s.status = Some(t!(
                            "CloudSaves.simulated_exported",
                            name = path.file_name().unwrap_or_default().to_string_lossy()
                        ));
                    }
                    Err(reason) => s.error = Some(reason),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_export_folder(
        &mut self,
        world: XboxWorld,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let Some(dialog) = crate::utils::file_picker::prompt_for_directory_path(window) else {
            return;
        };
        self.pending = None;
        self.error = None;
        self.set_busy(true, cx);
        let revision = self.revision;
        cx.spawn_in(window, async move |view, cx| {
            let path = dialog.await;
            let _ = view.update_in(cx, |s, window, cx| {
                s.set_busy(false, cx);
                if let Some(dir) = path
                    && revision == s.revision
                    && s.view == CloudView::Xbox
                {
                    s.run(Job::XboxExport(world, dir), window, cx);
                }
            });
        })
        .detach();
    }

    fn choose_simulated_export_folder(
        &mut self,
        world: SimulatedWorld,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let Some(dialog) = crate::utils::file_picker::prompt_for_directory_path(window) else {
            return;
        };
        self.pending = None;
        self.error = None;
        self.set_busy(true, cx);
        let revision = self.revision;
        cx.spawn_in(window, async move |view, cx| {
            let path = dialog.await;
            let _ = view.update_in(cx, |s, window, cx| {
                s.set_busy(false, cx);
                if let Some(dir) = path
                    && revision == s.revision
                    && s.view == CloudView::Simulated
                {
                    s.run(Job::SimulatedExport(world, dir), window, cx);
                }
            });
        })
        .detach();
    }

    fn choose_copy_folder(&mut self, row: Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.connection(cx).is_none() {
            return;
        }
        let Some(dialog) = crate::utils::file_picker::prompt_for_directory_path(window) else {
            return;
        };
        self.pending = None;
        self.error = None;
        self.set_busy(true, cx);
        let revision = self.revision;
        cx.spawn_in(window, async move |view, cx| {
            let path = dialog.await;
            let _ = view.update_in(cx, |s, window, cx| {
                s.set_busy(false, cx);
                if let Some(dir) = path
                    && revision == s.revision
                    && let Some(store) = s.connection(cx).cloned()
                {
                    s.downloaded = None;
                    s.run(Job::Download(store, row, dir), window, cx);
                }
            });
        })
        .detach();
    }
}
