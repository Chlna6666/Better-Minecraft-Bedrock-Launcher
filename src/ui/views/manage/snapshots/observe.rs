//! One scoped file-change hook for the Manage library. The native watcher
//! observes only immediate asset directories and known source dependencies;
//! changes flow through the existing AssetChange bridge, including writes
//! originating outside BMCBL. A bounded metadata probe covers missed events,
//! missing/remote paths, and updates made while another page was active.

use super::super::*;
use super::{AssetRevision, Key, Kind, revision};
use crate::core::minecraft::paths::{
    BuildType, GameDataRoot, GameTargetDir, com_mojang_dir, player_component, user_com_mojang_dir,
};
use crate::ui::hooks::asset_changes::{self, ChangeSet};
use bedrock_world::discover::{FileRevision, WorldRevision};
use std::path::{Path, PathBuf};
use std::time::Duration;

use revision::FileStamp;

const REJECTED_RETRY: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageRevision {
    World(FileRevision, FileRevision),
    Asset(FileStamp),
    Content(u128),
}

/// The current scope's displayed image resources. The real path stays the
/// GPUI resource identity; a changed file revision advances its generation.
#[derive(Default)]
pub(in crate::ui::views::manage) struct AssetImages {
    revisions: HashMap<PathBuf, ImageRevision>,
    order: VecDeque<PathBuf>,
}

impl AssetImages {
    fn record(&mut self, path: &Path, revision: ImageRevision, changed: &mut Vec<PathBuf>) {
        const MAX_IMAGE_REVISIONS: usize = 8192;
        if matches!(revision, ImageRevision::Asset(FileStamp::Missing))
            && !self.revisions.contains_key(path)
        {
            return;
        }
        if self.revisions.get(path) == Some(&revision) {
            return;
        }
        if !self.revisions.contains_key(path) {
            self.order.push_back(path.to_owned());
        }
        self.revisions.insert(path.to_owned(), revision);
        changed.push(path.to_owned());
        while self.revisions.len() > MAX_IMAGE_REVISIONS {
            if let Some(oldest) = self.order.pop_front() {
                self.revisions.remove(&oldest);
            } else {
                break;
            }
        }
    }

    fn changed(&mut self, assets: &[ManageAssetEntry]) -> Vec<PathBuf> {
        // No second whole-list HashMap on the UI thread: borrow stable source
        // paths and allocate only for newly observed or changed revisions.
        let mut changed = Vec::new();
        for asset in assets {
            if let (Some(path), Some((cover, directory))) = (
                asset.icon_path.as_ref(),
                asset.world_revision.and_then(WorldRevision::icon_revision),
            ) {
                self.record(
                    Path::new(path.as_ref()),
                    asset.icon_digest.map_or(
                        ImageRevision::World(cover, directory),
                        ImageRevision::Content,
                    ),
                    &mut changed,
                );
            }
            if let Some(revision) = &asset.asset_revision {
                let primary = asset
                    .primary_image_path()
                    .map(|path| Path::new(path.as_ref()));
                for (path, stamp) in revision.images() {
                    let value = if primary == Some(path) {
                        asset
                            .icon_digest
                            .map_or(ImageRevision::Asset(*stamp), ImageRevision::Content)
                    } else {
                        ImageRevision::Asset(*stamp)
                    };
                    self.record(path, value, &mut changed);
                }
            }
        }
        changed.sort_unstable();
        changed.dedup();
        changed
    }

    pub(in crate::ui::views::manage) fn apply(
        &mut self,
        assets: &[ManageAssetEntry],
        cx: &mut App,
    ) -> Vec<PathBuf> {
        let changed = self.changed(assets);
        for path in &changed {
            ImageSource::from(path.as_path()).remove_asset(cx);
        }
        changed
    }

    pub(in crate::ui::views::manage) fn apply_screenshots(
        &mut self,
        entries: &[ManageScreenshotEntry],
        cx: &mut App,
    ) -> Vec<PathBuf> {
        let mut changed = Vec::new();
        for (path, stamp) in entries
            .iter()
            .filter_map(|entry| entry.asset_revision.as_ref())
            .flat_map(|revision| revision.images())
        {
            self.record(path, ImageRevision::Asset(*stamp), &mut changed);
        }
        changed.sort_unstable();
        changed.dedup();
        for path in &changed {
            ImageSource::from(path.as_path()).remove_asset(cx);
        }
        changed
    }
}

pub(in crate::ui::views::manage) fn mod_scope_paths(instance: &Path) -> Vec<PathBuf> {
    [".bmcbl-levilamina-lock.json", ".bmcbl-lip-txn-active"]
        .into_iter()
        .map(|name| instance.join(name))
        .collect()
}

pub(in crate::ui::views::manage) fn server_scope_paths(
    root: &GameDataRoot,
    user: Option<&str>,
) -> Vec<PathBuf> {
    let mojang = match root.build_type {
        BuildType::Uwp => com_mojang_dir(&root.path),
        BuildType::Gdk => {
            let Some(user) = user.filter(|user| player_component(user)) else {
                return Vec::new();
            };
            user_com_mojang_dir(&root.path, user)
        }
    };
    vec![mojang.join("minecraftpe").join("external_servers.txt")]
}

fn game_directories(
    root: &GameDataRoot,
    user: Option<&str>,
    target: GameTargetDir,
) -> Vec<PathBuf> {
    // Match the existing discovery layout, but retain expected missing roots
    // so the hook can observe the first import/create in a previously empty page.
    let mut dirs = root.scan_dirs(target, user);
    match root.build_type {
        BuildType::Uwp => dirs.push(com_mojang_dir(&root.path).join(target.name())),
        BuildType::Gdk => {
            if let Some(user) = user.filter(|user| player_component(user)) {
                dirs.push(user_com_mojang_dir(&root.path, user).join(target.name()));
                if target.should_include_shared() {
                    dirs.push(user_com_mojang_dir(&root.path, "Shared").join(target.name()));
                }
            }
        }
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

fn asset_directories(key: &Key) -> Vec<PathBuf> {
    match key {
        Key::Mods(instance) => {
            crate::tasks::manage_service::mod_roots(Path::new(instance.as_ref()))
                .into_iter()
                .map(|(_, dir)| dir)
                .collect()
        }
        Key::Game {
            root, user, kind, ..
        } => {
            let target = match kind {
                Kind::World | Kind::WorldSizes => GameTargetDir::MinecraftWorlds,
                Kind::ResourcePack => GameTargetDir::ResourcePacks,
                Kind::BehaviorPack => GameTargetDir::BehaviorPacks,
                Kind::SkinPack => GameTargetDir::SkinPacks,
                Kind::Cape => GameTargetDir::Capes,
                Kind::Screenshot => GameTargetDir::Screenshots,
                Kind::Server => GameTargetDir::MinecraftPe,
                _ => return Vec::new(),
            };
            game_directories(root, user.as_deref(), target)
        }
        _ => Vec::new(),
    }
}

#[derive(Clone)]
enum ActiveSnapshot {
    Assets(Arc<[ManageAssetEntry]>, Option<Arc<AssetRevision>>),
    Screenshots(Arc<[ManageScreenshotEntry]>),
    Servers(Arc<[ManageServerEntry]>, Option<Arc<AssetRevision>>),
}
impl ActiveSnapshot {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Assets(left, a), Self::Assets(right, b)) => {
                Arc::ptr_eq(left, right) && same_scope(a, b)
            }
            (Self::Screenshots(left), Self::Screenshots(right)) => Arc::ptr_eq(left, right),
            (Self::Servers(left, a), Self::Servers(right, b)) => {
                Arc::ptr_eq(left, right) && same_scope(a, b)
            }
            _ => false,
        }
    }
}
fn same_scope(a: &Option<Arc<AssetRevision>>, b: &Option<Arc<AssetRevision>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

type Rejected = HashMap<PathBuf, (AssetRevision, Instant)>;

type Probe = ChangeSet;

fn related(hints: Option<&[PathBuf]>, path: &Path) -> bool {
    hints.is_none_or(|paths| {
        paths
            .iter()
            .any(|event| event.starts_with(path) || path.starts_with(event))
    })
}
fn exact_event(hints: Option<&[PathBuf]>, path: &Path) -> bool {
    hints.is_some_and(|paths| paths.iter().any(|event| event == path))
}

fn watch_dependency(plan: &mut Vec<PathBuf>, dirs: &[PathBuf], path: &Path, stamp: &FileStamp) {
    // Never watch launcher-generated preview/cache trees outside the scope.
    if dirs.iter().any(|dir| path.starts_with(dir)) {
        if matches!(
            stamp,
            FileStamp::Present {
                directory: true,
                ..
            }
        ) {
            plan.push(path.to_owned());
        } else if let Some(parent) = path.parent() {
            plan.push(parent.to_owned());
        }
    }
}

fn scope_revision(
    key: &Key,
    current: Option<&ActiveSnapshot>,
    plan: &mut Probe,
    hints: Option<&[PathBuf]>,
) -> bool {
    let (paths, before) = match key {
        Key::Mods(instance) => {
            let paths = mod_scope_paths(Path::new(instance.as_ref()));
            if paths[1].exists() {
                // A Lip transaction owns the on-disk state until it completes.
                plan.directories.push(PathBuf::from(instance.as_ref()));
                return false;
            }
            let before = match current {
                Some(ActiveSnapshot::Assets(_, revision)) => revision.as_deref(),
                _ => None,
            };
            (paths, before)
        }
        Key::Game {
            root,
            kind: Kind::Server,
            user,
            ..
        } => {
            let before = match current {
                Some(ActiveSnapshot::Servers(_, revision)) => revision.as_deref(),
                _ => None,
            };
            (server_scope_paths(root, user.as_deref()), before)
        }
        _ => return true,
    };
    plan.directories.extend(
        paths
            .iter()
            .filter_map(|path| path.parent().map(Path::to_owned)),
    );
    if current.is_some()
        && let Ok(after) = revision::read_scope(&paths)
        && (before != Some(&after) || paths.first().is_some_and(|path| exact_event(hints, path)))
        && let Some(path) = paths.first()
    {
        plan.paths.push(path.clone());
    }
    true
}

fn probe_changes(
    key: &Key,
    current: Option<&ActiveSnapshot>,
    hints: Option<&[PathBuf]>,
    rejected: &mut Rejected,
) -> Probe {
    let dirs = asset_directories(key);
    let mut plan = Probe {
        directories: dirs.clone(),
        ..Default::default()
    };
    let kind = key.kind();
    if !scope_revision(key, current, &mut plan, hints) || kind == Kind::Server {
        return plan;
    }

    let mut dependency_directories = Vec::new();
    let mut known = HashMap::<PathBuf, &ManageAssetEntry>::new();
    let mut screenshots = HashMap::<PathBuf, &ManageScreenshotEntry>::new();
    match current {
        Some(ActiveSnapshot::Assets(rows, _)) => {
            for row in rows.iter() {
                let path = if kind == Kind::Mod {
                    &row.open_path
                } else {
                    &row.file_path
                };
                known.insert(PathBuf::from(path.as_ref()), row);
                if let Some(revision) = &row.asset_revision {
                    for (path, stamp) in revision.files() {
                        watch_dependency(&mut dependency_directories, &dirs, path, stamp);
                    }
                }
            }
        }
        Some(ActiveSnapshot::Screenshots(rows)) => {
            for row in rows.iter() {
                screenshots.insert(PathBuf::from(row.image_path.as_ref()), row);
                if let Some(revision) = &row.asset_revision {
                    for (path, stamp) in revision.files() {
                        watch_dependency(&mut dependency_directories, &dirs, path, stamp);
                    }
                }
            }
        }
        _ => {}
    }
    let mut seen_rejected = HashSet::new();
    let mut children = Vec::new();
    for dir in &dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if kind == Kind::Screenshot && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                plan.directories.push(path.clone());
                if let Ok(entries) = std::fs::read_dir(path) {
                    children.extend(entries.flatten().map(|entry| entry.path()));
                }
            } else {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    // Direct asset folder only; no recursive or symlink walk.
                    plan.directories.push(path.clone());
                }
                children.push(path);
            }
        }
    }
    plan.directories.extend(dependency_directories);
    if current.is_none() {
        return plan;
    }
    for path in children {
        if let Some(row) = known.remove(&path) {
            if !related(hints, &path) {
                continue;
            }
            if matches!(kind, Kind::World | Kind::WorldSizes) {
                if let Ok(Some(after)) = WorldRevision::read(&path) {
                    let forced = [
                        "level.dat",
                        "levelname.txt",
                        "world_icon.jpeg",
                        "world_icon.jpg",
                        "world_icon.png",
                    ]
                    .into_iter()
                    .any(|file| exact_event(hints, &path.join(file)));
                    if row.world_revision != Some(after) || forced {
                        plan.paths.push(path.clone());
                    }
                }
            } else {
                let after = row
                    .asset_revision
                    .as_ref()
                    .map_or_else(|| revision::read(row, kind), |before| before.resample());
                if let Ok(after) = after {
                    let before = row.asset_revision.as_deref();
                    let forced = after.watch_paths().any(|path| exact_event(hints, path));
                    if before != Some(&after) || forced {
                        plan.paths.push(path.clone());
                    }
                }
            }
            continue;
        }
        if let Some(row) = screenshots.remove(&path) {
            let relevant = related(hints, &path)
                || row
                    .asset_revision
                    .as_ref()
                    .is_some_and(|rev| rev.watch_paths().any(|path| related(hints, path)));
            if relevant {
                let after = row.asset_revision.as_ref().map_or_else(
                    || revision::read_screenshot(row),
                    |before| before.resample(),
                );
                if let Ok(after) = after {
                    let before = row.asset_revision.as_deref();
                    if before != Some(&after)
                        || after.watch_paths().any(|path| exact_event(hints, path))
                    {
                        plan.paths.push(path.clone());
                    }
                }
            }
            continue;
        }

        if matches!(kind, Kind::World | Kind::WorldSizes) {
            if !path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with('.'))
                && related(hints, &path)
                && WorldRevision::read(&path).is_ok_and(|revision| revision.is_some())
            {
                plan.paths.push(path);
            }
        } else if let Some(stamp) = revision::candidate_revision(&path, kind) {
            seen_rejected.insert(path.clone());
            // Invalid descriptors need a bounded retry, not a parser invocation
            // on every backstop tick. Relevant native events bypass the delay.
            if related(hints, &path)
                && (hints.is_some_and(|events| !events.is_empty())
                    || rejected.get(&path).is_none_or(|(before, at)| {
                        before != &stamp || at.elapsed() >= REJECTED_RETRY
                    }))
            {
                rejected.insert(path.clone(), (stamp, Instant::now()));
                plan.paths.push(path);
            }
        }
    }
    for path in known.keys().chain(screenshots.keys()) {
        if key.contains_path(path)
            && std::fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        {
            plan.paths.push(path.to_owned());
        }
    }
    rejected.retain(|path, _| seen_rejected.contains(path));
    plan.paths.sort();
    plan.paths.dedup();
    plan
}

#[cfg(test)]
fn changed_paths(key: &Key, assets: &[ManageAssetEntry]) -> Vec<PathBuf> {
    probe_changes(
        key,
        Some(&ActiveSnapshot::Assets(Arc::from(assets), None)),
        None,
        &mut Rejected::new(),
    )
    .paths
}

impl ManagePageView {
    pub(in crate::ui::views::manage) fn watch_assets(&mut self, key: &Key, cx: &mut Context<Self>) {
        if !matches!(
            key.kind(),
            Kind::World
                | Kind::WorldSizes
                | Kind::ResourcePack
                | Kind::BehaviorPack
                | Kind::SkinPack
                | Kind::Cape
                | Kind::Mod
                | Kind::Screenshot
                | Kind::Server
        ) {
            self.asset_watch.clear();
            return;
        }
        self.asset_watch.update(key.clone(), |key| {
            let requested = key.clone();
            let observed = key.clone();
            let published = key.clone();
            asset_changes::observe(
                cx,
                move |view: &ManagePageView, cx| view.watch_snapshot(&requested, cx),
                move |current: Option<&ActiveSnapshot>, hints, rejected: &mut Rejected| {
                    probe_changes(&observed, current, hints, rejected)
                },
                move |view, cx, current, result| {
                    if view
                        .watch_snapshot(&published, cx)
                        .as_ref()
                        .is_some_and(|snapshot| current.same(snapshot))
                    {
                        if !result.paths.is_empty() {
                            crate::core::minecraft::assets::notify_paths_changed(result.paths);
                        }
                    }
                },
            )
        });
    }

    fn watch_snapshot(&self, key: &Key, cx: &App) -> Option<ActiveSnapshot> {
        let state = cx.global::<ManagePageState>();
        let kind = Kind::for_tab(state.tab, state.pack_subtype);
        if !self.active
            || self.asset_watch.key() != Some(key)
            || (kind != Some(key.kind())
                && !(kind == Some(Kind::World) && key.kind() == Kind::WorldSizes))
        {
            return None;
        }
        match key {
            Key::Game { root, user, .. } => {
                if self.game_root.as_ref() != Some(root)
                    || (root.build_type == BuildType::Gdk
                        && state.selected_gdk_user.as_ref() != user.as_ref())
                {
                    return None;
                }
            }
            Key::Mods(instance)
                if self.last_selected_instance_revision.path.as_ref() != Some(instance) =>
            {
                return None;
            }
            _ => {}
        }
        if let Some(snapshot) = super::cached(key) {
            return match snapshot {
                super::Snapshot::Assets(rows) => Some(ActiveSnapshot::Assets(rows, None)),
                super::Snapshot::Mods(rows, revision) => {
                    Some(ActiveSnapshot::Assets(rows, Some(revision)))
                }
                super::Snapshot::Screenshots(rows) => Some(ActiveSnapshot::Screenshots(rows)),
                super::Snapshot::Servers(rows, revision) => {
                    Some(ActiveSnapshot::Servers(rows, Some(revision)))
                }
                _ => None,
            };
        }
        match key.kind() {
            Kind::Screenshot
                if state.tab == ManageTab::Screenshot
                    && self.last_screenshots_signature.as_ref() == Some(key)
                    && state.screenshots_loaded
                    && !state.screenshots_loading =>
            {
                Some(ActiveSnapshot::Screenshots(state.screenshots.clone()))
            }
            Kind::Server
                if state.tab == ManageTab::Server
                    && self.last_servers_signature.as_ref() == Some(key)
                    && state.servers_loaded
                    && !state.servers_loading =>
            {
                Some(ActiveSnapshot::Servers(
                    state.servers.clone(),
                    self.server_scope_revision.clone(),
                ))
            }
            kind if self.last_assets_signature.as_ref() == Some(key)
                && state.assets_loaded
                && !state.assets_loading
                && (Kind::for_tab(state.tab, state.pack_subtype) == Some(kind)
                    || (state.tab == ManageTab::Map && kind == Kind::WorldSizes)) =>
            {
                Some(ActiveSnapshot::Assets(
                    state.assets.clone(),
                    self.mod_scope_revision.clone(),
                ))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::minecraft::paths::{BuildType, Edition, GameDataRoot, user_com_mojang_dir};
    use std::fs;

    fn root(path: &Path) -> GameDataRoot {
        GameDataRoot {
            path: Arc::from(path),
            build_type: BuildType::Gdk,
            edition: Edition::Release,
        }
    }

    fn key(root: &GameDataRoot, user: &str, kind: Kind) -> Key {
        Key::game(
            root,
            kind,
            Some(&user.to_owned().into()),
            &SharedString::default(),
        )
    }

    fn make_world(root: &GameDataRoot, user: &str, folder: &str) -> PathBuf {
        let dir = user_com_mojang_dir(&root.path, user)
            .join("minecraftWorlds")
            .join(folder);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("level.dat"), b"fixture metadata").unwrap();
        fs::write(dir.join("levelname.txt"), b"Fixture world").unwrap();
        dir
    }

    fn scan(root: &GameDataRoot, user: &str) -> Vec<ManageAssetEntry> {
        crate::core::minecraft::worlds::list(root, Some(user), false)
            .unwrap()
            .into_iter()
            .map(data::asset_from_world)
            .collect()
    }

    #[::core::prelude::v1::test]
    fn live_cover_create_overwrite_replace_remove_and_new_world_are_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let root = root(tmp.path());
        let world = make_world(&root, "1001", "world");
        let other = make_world(&root, "1002", "world");
        let shared = make_world(&root, "Shared", "shared-world");
        let cover = world.join("world_icon.jpeg");
        let key = key(&root, "1001", Kind::World);
        let mut assets = scan(&root, "1001");
        let mut images = AssetImages::default();
        assert_eq!(assets.len(), 1);
        assert!(assets[0].icon_path.is_none());
        assert!(images.changed(&assets).is_empty());

        // The screenshot is first created after leaving the world.
        fs::write(&cover, b"first cover").unwrap();
        fs::write(other.join("world_icon.jpeg"), b"other user").unwrap();
        fs::write(shared.join("world_icon.jpeg"), b"shared user").unwrap();
        assert_eq!(changed_paths(&key, &assets), [world.clone()]);
        assets = scan(&root, "1001");
        assert_eq!(images.changed(&assets).len(), 1);
        assert!(changed_paths(&key, &assets).is_empty());
        assert!(images.changed(&assets).is_empty());
        let other_assets = scan(&root, "1002");
        assert_eq!(assets[0].folder_name, other_assets[0].folder_name);
        assert_ne!(assets[0].icon_path, other_assets[0].icon_path);
        assert_eq!(
            images.changed(&other_assets),
            [PathBuf::from(
                other_assets[0].icon_path.as_ref().unwrap().as_ref()
            )]
        );
        assert!(images.changed(&assets).is_empty());

        // Overwrite the same path, with equal-length bytes and unchanged dentry.
        let directory_time = fs::metadata(&world).unwrap().modified().unwrap();
        std::thread::sleep(Duration::from_millis(25));
        fs::write(&cover, b"other cover").unwrap();
        assert_eq!(
            fs::metadata(&world).unwrap().modified().unwrap(),
            directory_time
        );
        let started = Instant::now();
        assert_eq!(changed_paths(&key, &assets), [world.clone()]);
        let updated = scan(&root, "1001");
        assert_eq!(updated[0].icon_path, assets[0].icon_path);
        assert_ne!(updated[0].world_revision, assets[0].world_revision);
        assert_eq!(images.changed(&updated).len(), 1);
        assert!(images.changed(&updated).is_empty());
        eprintln!("same-path overwrite probe + scan: {:?}", started.elapsed());

        // Atomic replacement changes file identity, not the selected image path.
        let replacement = world.join("new-cover");
        fs::write(&replacement, b"third cover").unwrap();
        let old_mtime = fs::metadata(&cover).unwrap().modified().unwrap();
        fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old_mtime))
            .unwrap();
        fs::rename(&replacement, &cover).unwrap();
        assert_eq!(changed_paths(&key, &updated), [world.clone()]);
        assets = scan(&root, "1001");
        assert_eq!(images.changed(&assets).len(), 1);

        // Remove the cover and fall back to placeholder. The world stays.
        fs::remove_file(&cover).unwrap();
        assert_eq!(changed_paths(&key, &assets), [world.clone()]);
        assets = scan(&root, "1001");
        assert!(assets[0].icon_path.is_none());
        assert!(images.changed(&assets).is_empty());

        // Discover a game-created world even if our previous snapshot was warm.
        let new = make_world(&root, "1001", "new-world");
        assert_eq!(changed_paths(&key, &assets), [new.clone()]);
        assets = scan(&root, "1001");
        fs::remove_dir_all(&new).unwrap();
        assert_eq!(changed_paths(&key, &assets), [new]);
    }

    #[::core::prelude::v1::test]
    fn saved_metadata_updates_date_and_temporary_missing_level_is_not_deletion() {
        let tmp = tempfile::tempdir().unwrap();
        let root = root(tmp.path());
        let world = make_world(&root, "1001", "world");
        let key = key(&root, "1001", Kind::WorldSizes);
        let assets = scan(&root, "1001");
        let before = assets[0].world_revision.unwrap().modified().unwrap();
        std::thread::sleep(Duration::from_millis(25));
        fs::write(world.join("level.dat"), b"updated world...").unwrap();
        assert_eq!(changed_paths(&key, &assets), [world.clone()]);
        let updated = scan(&root, "1001");
        assert!(updated[0].world_revision.unwrap().modified().unwrap() > before);
        fs::rename(world.join("level.dat"), world.join("level.dat_old")).unwrap();
        assert!(changed_paths(&key, &updated).is_empty());
        fs::rename(world.join("level.dat_old"), world.join("level.dat")).unwrap();
        assert_eq!(changed_paths(&key, &updated), [world]);
    }

    #[gpui::test]
    fn real_same_path_cover_reloads_through_gpui_sized_asset_cache(cx: &mut gpui::TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let root = root(tmp.path());
        let world = make_world(&root, "1001", "world");
        let cover = world.join("world_icon.png");
        let write_cover = |color| {
            image::RgbaImage::from_pixel(8, 8, image::Rgba(color))
                .save(&cover)
                .unwrap();
        };
        write_cover([255, 0, 0, 255]);
        let before = scan(&root, "1001");
        let mut images = AssetImages::default();
        let (old_request, old_image) = cx.update(|cx| {
            images.apply(&before, cx);
            let request = cx
                .image_render_request(
                    AssetLocation::from(cover.clone()),
                    size(px(32.), px(32.)),
                    1.,
                    ObjectFit::Cover,
                )
                .unwrap();
            let image = cx.preload_sized_image(request.clone());
            (request, image)
        });
        cx.run_until_parked();
        let old = old_image.get().unwrap().unwrap();
        std::thread::sleep(Duration::from_millis(25));
        write_cover([0, 0, 255, 255]);
        let after = scan(&root, "1001");
        let started = Instant::now();
        let new_image = cx.update(|cx| {
            images.apply(&after, cx);
            let request = cx
                .image_render_request(
                    AssetLocation::from(cover.clone()),
                    size(px(32.), px(32.)),
                    1.,
                    ObjectFit::Cover,
                )
                .unwrap();
            assert_ne!(
                old_request, request,
                "the sized cache must use a new generation"
            );
            images.apply(&after, cx);
            assert_eq!(
                request,
                cx.image_render_request(
                    AssetLocation::from(cover.clone()),
                    size(px(32.), px(32.)),
                    1.,
                    ObjectFit::Cover,
                )
                .unwrap(),
                "unchanged covers must not trigger decoding"
            );
            cx.preload_sized_image(request)
        });
        cx.run_until_parked();
        let new = new_image.get().unwrap().unwrap();
        assert_ne!(old.as_bytes(0), new.as_bytes(0));
        eprintln!("GPUI updated cover pixel decode: {:?}", started.elapsed());
    }

    #[gpui::test]
    fn active_map_page_observes_game_writes_without_game_exit_or_navigation(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::core::minecraft::paths::com_mojang_dir;
        use crate::ui::views::manage::snapshots::{self, Snapshot};
        let tmp = tempfile::tempdir().unwrap();
        let root = GameDataRoot {
            build_type: BuildType::Uwp,
            ..root(tmp.path())
        };
        let world = com_mojang_dir(&root.path)
            .join("minecraftWorlds")
            .join("world");
        fs::create_dir_all(&world).unwrap();
        let save = |last_played| {
            let tags = indexmap::IndexMap::from([
                (
                    "LevelName".to_owned(),
                    bedrock_world::nbt::NbtTag::String("Fixture".to_owned()),
                ),
                (
                    "LastPlayed".to_owned(),
                    bedrock_world::nbt::NbtTag::Long(last_played),
                ),
            ]);
            bedrock_world::level::write(
                &world.join("level.dat"),
                &bedrock_world::level::LevelDatDocument::new(
                    10,
                    bedrock_world::nbt::NbtTag::Compound(tags),
                ),
            )
            .unwrap();
        };
        save(1_798_459_874);
        fs::write(world.join("levelname.txt"), b"Fixture").unwrap();
        let assets: Arc<[_]> = crate::core::minecraft::worlds::list(&root, None, false)
            .unwrap()
            .into_iter()
            .map(data::asset_from_world)
            .collect();
        let key = Key::game(&root, Kind::World, None, &SharedString::default());
        let instance = ManagedVersionEntry {
            folder: "live-cover-fixture".into(),
            name: "Fixture".into(),
            version: "26.70".into(),
            manifest_version: "1.26.70.3".into(),
            path: tmp.path().to_string_lossy().into_owned().into(),
            kind: "uwp".into(),
            icon_path: None,
            mod_loaders: Arc::from([]),
            game_info: Default::default(),
        };
        crate::tasks::runtime::initialize_app_runtime().unwrap();
        let manager = cx.update(|cx| {
            gpui_tokio::init_from_handle(cx, crate::tasks::runtime::io_handle().unwrap());
            cx.set_global(ManagePageState {
                versions: Arc::from([instance.clone()]),
                selected_folder: Some(instance.folder.clone()),
                tab: ManageTab::Map,
                asset_sort_key: ManageAssetSortKey::Date,
                ..Default::default()
            });
            cx.set_global(I18n::new());
            cx.set_global(ThemeState::default());
            cx.default_global::<crate::ui::state::bedrock_auth::BedrockAuthState>();
            cx.default_global::<AssetChangeState>();
            snapshots::store(key.clone(), Snapshot::Assets(assets.clone()));
            snapshots::start_asset_change_bridge(cx);
            cx.new(ManagePageView::new)
        });
        manager.update(cx, |view, cx| {
            cx.update_global(|state: &mut ManagePageState, _| {
                state.assets = assets.clone();
                state.assets_loaded = true;
                state.assets_loading = false;
            });
            view.active = true;
            view.game_root = Some(root.clone());
            view.last_selected_instance_revision =
                cx.global::<ManagePageState>().selected_instance_revision();
            view.last_version_config_signature = Some(Key::config(&instance));
            view.last_assets_signature = Some(key.clone());
            view.visible_assets_key = Some(key.clone());
            view.thumbnails.update_assets(&assets, &[], cx);
            view.watch_assets(&key, cx);
        });
        let event_count = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let _events = cx.update(|cx| {
            let count = event_count.clone();
            cx.observe_global::<AssetChangeState>(move |_| count.set(count.get() + 1))
        });
        // Drive the GPUI test clock at real elapsed time; the IO/asset bus use
        // the real worker executor, and no window or Minecraft process is started.
        let wait_for_revision = |cx: &mut gpui::TestAppContext, old: Option<WorldRevision>| {
            let start = Instant::now();
            loop {
                cx.run_until_parked();
                if manager.read_with(cx, |view, cx| {
                    let state = cx.global::<ManagePageState>();
                    view.thumbnails
                        .assets(&state.assets)
                        .first()
                        .is_some_and(|asset| {
                            asset.icon_path.is_some() && asset.world_revision != old
                        })
                }) {
                    return start.elapsed();
                }
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "map page never refreshed"
                );
                std::thread::sleep(Duration::from_millis(10));
                cx.executor().advance_clock(Duration::from_millis(10));
            }
        };
        // Let the first probe settle, then simulate the actual game writing a
        // cover while the launcher remains parked on the map page.
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(80));
        cx.run_until_parked();
        let cover = world.join("world_icon.png");
        fs::write(&cover, b"first cover").unwrap();
        save(1_798_719_074);
        let latency = wait_for_revision(cx, assets[0].world_revision);
        eprintln!("game save -> live map snapshot: {latency:?}");
        cx.read_global::<ManagePageState, _>(|state, _| {
            let expected = chrono::DateTime::from_timestamp(1_798_719_074, 0)
                .unwrap()
                .to_rfc3339();
            assert_eq!(
                state.assets[0].modified_iso.as_deref(),
                Some(expected.as_str())
            );
        });
        let before = manager.read_with(cx, |view, cx| {
            view.thumbnails
                .assets(&cx.global::<ManagePageState>().assets)[0]
                .world_revision
        });
        let stable_rows = cx.read_global::<ManagePageState, _>(|state, _| state.assets.clone());
        let stable_layout =
            cx.read_global::<ManagePageState, _>(|state, _| state.assets_layout_revision);
        // A cover-only replacement keeps the list and all row layout inputs
        // stable. Its actual image resource is nevertheless replaced.
        std::thread::sleep(Duration::from_millis(25));
        fs::write(&cover, b"new cover!!").unwrap();
        let image_only_latency = wait_for_revision(cx, before);
        eprintln!("cover-only replacement -> image leaf: {image_only_latency:?}");
        cx.read_global::<ManagePageState, _>(|state, _| {
            assert!(Arc::ptr_eq(&stable_rows, &state.assets));
            assert_eq!(stable_layout, state.assets_layout_revision);
        });
        let image_revision = manager.read_with(cx, |view, cx| {
            let rows = view
                .thumbnails
                .assets(&cx.global::<ManagePageState>().assets);
            (rows[0].world_revision, rows[0].icon_digest)
        });
        let events_before = event_count.get();
        // Another game's file write of identical bytes advances the disk
        // observation but must never publish a visible event.
        std::thread::sleep(Duration::from_millis(25));
        fs::write(&cover, b"new cover!!").unwrap();
        let start = Instant::now();
        loop {
            cx.run_until_parked();
            if matches!(snapshots::cached(&key), Some(Snapshot::Assets(rows))
                if rows[0].world_revision != image_revision.0
                    && rows[0].icon_digest == image_revision.1)
            {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "same-content observation never settled"
            );
            std::thread::sleep(Duration::from_millis(10));
            cx.executor().advance_clock(Duration::from_millis(10));
        }
        // Drive one more debounce window so a late event cannot hide.
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(10));
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
        }
        assert_eq!(
            event_count.get(),
            events_before,
            "identical content emitted a UI event"
        );
        cx.read_global::<ManagePageState, _>(|state, _| {
            assert!(Arc::ptr_eq(&stable_rows, &state.assets));
            assert_eq!(stable_layout, state.assets_layout_revision);
        });
        eprintln!("same-content observation: 0 AssetChange publications, 0 list revisions");
        let before = image_revision.0;
        // Away from maps there is no polling task. Returning must immediately
        // catch changes made while the previously cached page was inactive.
        manager.update(cx, |view, cx| {
            view.set_tab(ManageTab::Mod, cx);
            assert!(view.asset_watch.key().is_none());
        });
        std::thread::sleep(Duration::from_millis(25));
        fs::write(&cover, b"other cover").unwrap();
        manager.update(cx, |view, cx| {
            view.set_tab(ManageTab::Map, cx);
            view.sync_data_requests(cx);
        });
        let latency = wait_for_revision(cx, before);
        eprintln!("return to map page -> updated snapshot: {latency:?}");
        manager.update(cx, |view, cx| view.set_active(false, cx));
        manager.update(cx, |view, _| assert!(view.asset_watch.key().is_none()));
    }

    #[::core::prelude::v1::test]
    fn scope_probe_routes_only_selected_resources_and_suppresses_transaction_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = root(tmp.path());
        let pack_dir = |user| {
            user_com_mojang_dir(&root.path, user)
                .join("resource_packs")
                .join("same")
        };
        let pack = pack_dir("1001");
        let other = pack_dir("1002");
        let shared = pack_dir("Shared");
        for dir in [&pack, &other, &shared] {
            fs::create_dir_all(dir).unwrap();
            fs::write(
                dir.join("manifest.json"),
                r#"{"header":{"name":"Fixture"}}"#,
            )
            .unwrap();
        }
        let rows = [&pack, &shared]
            .into_iter()
            .map(|path| {
                data::read_asset(Kind::ResourcePack, &root, "en-US", path)
                    .unwrap()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let key = key(&root, "1001", Kind::ResourcePack);
        let mut rejected = Rejected::new();
        let state = ActiveSnapshot::Assets(rows.into(), None);
        assert!(
            probe_changes(&key, Some(&state), None, &mut rejected)
                .paths
                .is_empty()
        );
        fs::write(other.join("pack_icon.png"), b"other user").unwrap();
        let event = other.join("pack_icon.png");
        assert!(
            probe_changes(&key, Some(&state), Some(&[event]), &mut rejected)
                .paths
                .is_empty()
        );
        fs::write(shared.join("pack_icon.png"), b"shared icon").unwrap();
        let event = shared.join("pack_icon.png");
        assert_eq!(
            probe_changes(&key, Some(&state), Some(&[event]), &mut rejected).paths,
            [shared]
        );

        let server = server_scope_paths(&root, Some("1001")).remove(0);
        let scope = Arc::new(revision::read_scope(&[server.clone()]).unwrap());
        let state = ActiveSnapshot::Servers(Arc::from([]), Some(scope));
        let server_key = Key::game(&root, Kind::Server, Some(&"1001".into()), &"en-US".into());
        fs::create_dir_all(server.parent().unwrap()).unwrap();
        fs::write(&server, b"Test|localhost|19132").unwrap();
        assert_eq!(
            probe_changes(&server_key, Some(&state), None, &mut rejected).paths,
            [server]
        );

        let instance = tmp.path().join("instance");
        fs::create_dir_all(&instance).unwrap();
        let lock = mod_scope_paths(&instance);
        let prior = Arc::new(revision::read_scope(&lock).unwrap());
        let state = ActiveSnapshot::Assets(Arc::from([]), Some(prior));
        let mod_key = Key::Mods(instance.to_string_lossy().into_owned().into());
        fs::write(&lock[1], b"active").unwrap();
        fs::write(&lock[0], b"updated").unwrap();
        assert!(
            probe_changes(&mod_key, Some(&state), None, &mut rejected)
                .paths
                .is_empty()
        );
        fs::remove_file(&lock[1]).unwrap();
        assert_eq!(
            probe_changes(&mod_key, Some(&state), None, &mut rejected).paths,
            [lock[0].clone()]
        );
    }

    #[gpui::test]
    fn one_hook_refreshes_resource_icon_then_screenshot_on_scope_change(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ui::views::manage::snapshots::{self, Snapshot};
        let tmp = tempfile::tempdir().unwrap();
        let root = GameDataRoot {
            build_type: BuildType::Uwp,
            ..root(tmp.path())
        };
        let pack = com_mojang_dir(&root.path)
            .join("resource_packs")
            .join("pack");
        let photos = com_mojang_dir(&root.path).join("Screenshots");
        fs::create_dir_all(&pack).unwrap();
        fs::create_dir_all(&photos).unwrap();
        fs::write(
            pack.join("manifest.json"),
            r#"{"header":{"name":"Fixture"}}"#,
        )
        .unwrap();
        let asset = data::read_asset(Kind::ResourcePack, &root, "en-US", &pack)
            .unwrap()
            .unwrap();
        let locale = SharedString::from("en-US");
        let pack_key = Key::game(&root, Kind::ResourcePack, None, &locale);
        let screenshot_key = Key::game(&root, Kind::Screenshot, None, &locale);
        let instance = ManagedVersionEntry {
            folder: "hook-fixture".into(),
            name: "Fixture".into(),
            version: "26.70".into(),
            manifest_version: "1.26.70.3".into(),
            path: tmp.path().to_string_lossy().into_owned().into(),
            kind: "uwp".into(),
            icon_path: None,
            mod_loaders: Arc::from([]),
            game_info: Default::default(),
        };
        crate::tasks::runtime::initialize_app_runtime().unwrap();
        let manager = cx.update(|cx| {
            gpui_tokio::init_from_handle(cx, crate::tasks::runtime::io_handle().unwrap());
            cx.set_global(ManagePageState {
                versions: Arc::from([instance.clone()]),
                selected_folder: Some(instance.folder.clone()),
                tab: ManageTab::ResourcePack,
                ..Default::default()
            });
            cx.set_global(I18n::new());
            cx.set_global(ThemeState::default());
            cx.default_global::<crate::ui::state::bedrock_auth::BedrockAuthState>();
            cx.default_global::<AssetChangeState>();
            snapshots::store(
                pack_key.clone(),
                Snapshot::Assets(Arc::from([asset.clone()])),
            );
            snapshots::store(screenshot_key.clone(), Snapshot::Screenshots(Arc::from([])));
            snapshots::start_asset_change_bridge(cx);
            cx.new(ManagePageView::new)
        });
        manager.update(cx, |view, cx| {
            cx.update_global(|state: &mut ManagePageState, _| {
                state.assets = Arc::from([asset]);
                state.assets_loaded = true;
                state.assets_loading = false;
            });
            view.active = true;
            view.game_root = Some(root.clone());
            view.last_selected_instance_revision =
                cx.global::<ManagePageState>().selected_instance_revision();
            view.last_version_config_signature = Some(Key::config(&instance));
            // The key must use the active locale to exercise the shared cache entry.
            let actual = Key::game(
                &root,
                Kind::ResourcePack,
                None,
                &SharedString::from(cx.global::<I18n>().locale().code()),
            );
            let before = cx.global::<ManagePageState>().assets.clone();
            snapshots::store(actual.clone(), Snapshot::Assets(before.clone()));
            view.last_assets_signature = Some(actual.clone());
            view.visible_assets_key = Some(actual.clone());
            view.thumbnails.update_assets(&before, &[], cx);
            view.watch_assets(&actual, cx);
        });
        let settle = |cx: &mut gpui::TestAppContext| {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(120));
            cx.run_until_parked();
        };
        let wait = |cx: &mut gpui::TestAppContext, screenshot: bool| {
            let start = Instant::now();
            loop {
                cx.run_until_parked();
                if manager.read_with(cx, |view, cx| {
                    let state = cx.global::<ManagePageState>();
                    if screenshot {
                        state.screenshots.len() == 1
                    } else {
                        view.thumbnails
                            .assets(&state.assets)
                            .first()
                            .is_some_and(|row| row.icon_path.is_some())
                    }
                }) {
                    return start.elapsed();
                }
                assert!(
                    start.elapsed() < Duration::from_secs(3),
                    "native hook failed to refresh"
                );
                std::thread::sleep(Duration::from_millis(10));
                cx.executor().advance_clock(Duration::from_millis(10));
            }
        };
        settle(cx);
        image::RgbaImage::from_pixel(8, 8, image::Rgba([3, 5, 7, 255]))
            .save(pack.join("pack_icon.png"))
            .unwrap();
        eprintln!(
            "native resource icon event -> active snapshot: {:?}",
            wait(cx, false)
        );
        manager.update(cx, |view, cx| {
            view.set_tab(ManageTab::Screenshot, cx);
            assert!(view.asset_watch.key().is_none());
            view.sync_data_requests(cx);
            assert_eq!(view.asset_watch.key(), Some(&screenshot_key));
        });
        settle(cx);
        image::RgbaImage::from_pixel(8, 8, image::Rgba([9, 11, 13, 255]))
            .save(photos.join("photo.png"))
            .unwrap();
        eprintln!(
            "native screenshot event -> active snapshot: {:?}",
            wait(cx, true)
        );
        manager.update(cx, |view, cx| view.set_active(false, cx));
        manager.update(cx, |view, _| assert!(view.asset_watch.key().is_none()));
    }
}
