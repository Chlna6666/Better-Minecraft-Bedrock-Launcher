//! Local, account-scoped asset transfers. No import fallback or cloud/account mutation.
use super::notify_paths_changed;
use crate::core::minecraft::{
    cloud_saves::{Failure, archive, repository},
    paths::{BuildType, GameDataRoot, GameTargetDir, user_com_mojang_dir},
    player_directory::{self, Evidence},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Account {
    pub folder: String,
    pub xuid: u64,
}

/// A disconnected world's local folder is a file scope, never a sign-in identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Verified(Account),
    UnlinkedWorld(String),
}
impl Source {
    pub(crate) fn folder(&self) -> &str { match self { Self::Verified(a) => &a.folder, Self::UnlinkedWorld(f) => f } }
    pub(crate) fn xuid(&self) -> Option<u64> { match self { Self::Verified(a) => Some(a.xuid), Self::UnlinkedWorld(_) => None } }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Copy,
    Move,
}

#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub root: GameDataRoot,
    pub source: Source,
    pub destination: Account,
    pub kind: GameTargetDir,
    pub paths: Vec<PathBuf>,
    pub mode: Mode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    UnsafePath,
    Busy,
    Changed,
    Exists,
    Invalid,
    Dependency,
    Storage,
    Partial,
}

impl From<Failure> for Error {
    fn from(error: Failure) -> Self {
        match error {
            Failure::UnsafePath => Self::UnsafePath,
            Failure::Busy => Self::Busy,
            Failure::Changed | Failure::CopyChanged => Self::Changed,
            Failure::AlreadyExists => Self::Exists,
            Failure::InvalidWorld | Failure::InvalidArchive => Self::Invalid,
            _ => Self::Storage,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::AlreadyExists => Self::Exists,
            _ => Self::Storage,
        }
    }
}

type Result<T> = std::result::Result<T, Error>;
static TRANSFERS: Mutex<()> = Mutex::new(());

pub(crate) fn is_unlinked_directory(name: &str) -> bool {
    name.parse::<u64>().is_ok_and(|id| id != 0 && id.to_string() == name)
}

fn plain_component(value: &str) -> Result<()> {
    archive::safe_path(value)?;
    if value.contains('/') || value == "." || value == ".." || value.is_empty() {
        return Err(Error::UnsafePath);
    }
    Ok(())
}

fn scope(root: &Path, account: &Account, create: bool) -> Result<PathBuf> {
    plain_component(&account.folder)?;
    if account.xuid == 0 || player_directory::is_shared(&account.folder) {
        return Err(Error::UnsafePath);
    }
    let users = root.join("Users");
    archive::directories(&users)?;
    let player = users.join(&account.folder);
    if player.try_exists()? {
        archive::directories(&player)?;
        let evidence = Evidence::new(
            &account.folder,
            player_directory::read_recorded_xuid(&player),
        );
        if !evidence.matches(account.xuid) {
            return Err(Error::UnsafePath);
        }
    } else if !create || account.folder != player_directory::folder_id(account.xuid).to_string() {
        return Err(Error::UnsafePath);
    }
    let mojang = user_com_mojang_dir(root, &account.folder);
    if create {
        ensure_directory(&player)?;
        ensure_directory(&player.join("games"))?;
        ensure_directory(&mojang)?;
    }
    archive::directories(&mojang)?;
    Ok(mojang)
}

fn ensure_directory(path: &Path) -> Result<()> {
    if !path.try_exists()? {
        archive::directories(path.parent().ok_or(Error::UnsafePath)?)?;
        fs::create_dir(path)?;
    }
    archive::directories(path)?;
    Ok(())
}

fn source_path(parent: &Path, candidate: &Path) -> Result<PathBuf> {
    let name = candidate
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(Error::UnsafePath)?;
    plain_component(name)?;
    archive::directories(candidate.parent().ok_or(Error::UnsafePath)?)?;
    if fs::canonicalize(candidate.parent().ok_or(Error::UnsafePath)?)? != fs::canonicalize(parent)?
    {
        return Err(Error::UnsafePath);
    }
    let expected = parent.join(name);
    if archive::link(&fs::symlink_metadata(&expected)?) {
        return Err(Error::UnsafePath);
    }
    Ok(expected)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    Directory,
    File(u64, SystemTime),
}
type Inventory = BTreeMap<PathBuf, Entry>;

fn inventory(path: &Path, world: bool) -> Result<Inventory> {
    let mut entries = Inventory::new();
    let mut names = HashSet::new();
    for entry in walkdir::WalkDir::new(path).follow_root_links(false) {
        let entry = entry.map_err(|_| Error::Storage)?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if archive::link(&metadata) || !(metadata.is_dir() || metadata.is_file()) {
            return Err(Error::UnsafePath);
        }
        let relative = entry
            .path()
            .strip_prefix(path)
            .map_err(|_| Error::UnsafePath)?;
        if !relative.as_os_str().is_empty() {
            for name in relative.components() {
                plain_component(name.as_os_str().to_str().ok_or(Error::UnsafePath)?)?;
            }
            if !names.insert(relative.to_string_lossy().to_lowercase()) {
                return Err(Error::UnsafePath);
            }
        }
        if world && relative == Path::new("db").join("LOCK") {
            continue;
        }
        let value = if metadata.is_dir() {
            Entry::Directory
        } else {
            Entry::File(metadata.len(), metadata.modified()?)
        };
        entries.insert(relative.to_owned(), value);
    }
    Ok(entries)
}

fn world_lock(world: &Path) -> Result<Option<File>> {
    archive::directories(&world.join("db"))?;
    let path = world.join("db/LOCK");
    if !path.try_exists()? {
        return Ok(None);
    }
    archive::check_file(&path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // Hold the real database lock until the commit boundary; allow normal sharing.
        options.share_mode(7).custom_flags(0x0020_0000);
    }
    let handle = options.open(path).map_err(|_| Error::Busy)?;
    if archive::link(&handle.metadata()?) || !archive::one_link(&handle)? {
        return Err(Error::UnsafePath);
    }
    handle.try_lock().map_err(|_| Error::Busy)?;
    Ok(Some(handle))
}

fn validate_world(path: &Path, files: &Inventory) -> Result<()> {
    archive::validate_level(archive::regular_file(&path.join("level.dat"))?)?;
    let manifest = archive::manifest_path(archive::regular_file(&path.join("db/CURRENT"))?)?;
    // Manifest path comes from the validated LevelDB pointer.
    let manifest = PathBuf::from(manifest.replace('/', std::path::MAIN_SEPARATOR_STR));
    if !matches!(files.get(&manifest), Some(Entry::File(size, _)) if *size != 0) {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn json(path: &Path) -> Result<Option<Value>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let mut text = String::new();
    archive::regular_file(path)?
        .take(2 * 1024 * 1024 + 1)
        .read_to_string(&mut text)?;
    if text.len() > 2 * 1024 * 1024 {
        return Err(Error::Invalid);
    }
    let text = crate::core::minecraft::resource_packs::strip_json_comments(&text);
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|_| Error::Invalid)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PackId {
    uuid: String,
    version: Option<Value>,
}

fn pack_id(value: &Value, field: &str) -> Option<PackId> {
    let uuid = Uuid::parse_str(value.get(field)?.as_str()?).ok()?;
    Some(PackId {
        uuid: uuid.to_string(),
        version: value.get("version").cloned(),
    })
}
fn matches_pack(id: &PackId, reference: &PackId) -> bool {
    id.uuid == reference.uuid && (reference.version.is_none() || id.version == reference.version)
}

fn packs(parent: &Path) -> Result<Vec<(PathBuf, PackId, Vec<PackId>)>> {
    if !parent.try_exists()? {
        return Ok(Vec::new());
    }
    archive::directories(parent)?;
    let mut result = Vec::new();
    for entry in fs::read_dir(parent)? {
        let path = entry?.path();
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_dir() || archive::link(&metadata) {
            continue;
        }
        if let Some(manifest) = json(&path.join("manifest.json"))?
            && let Some(id) = manifest
                .get("header")
                .and_then(|header| pack_id(header, "uuid"))
        {
            let dependencies = manifest
                .get("dependencies")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|value| pack_id(value, "uuid"))
                .collect();
            result.push((path, id, dependencies));
        }
    }
    Ok(result)
}

fn world_refs(world: &Path, kind: GameTargetDir) -> Result<Vec<PackId>> {
    let name = match kind {
        GameTargetDir::ResourcePacks => "world_resource_packs.json",
        GameTargetDir::BehaviorPacks => "world_behavior_packs.json",
        _ => return Ok(Vec::new()),
    };
    pack_refs(&world.join(name))
}

fn pack_refs(path: &Path) -> Result<Vec<PackId>> {
    let Some(json) = json(path)? else {
        return Ok(Vec::new());
    };
    let array = json.as_array().ok_or(Error::Invalid)?;
    array
        .iter()
        .map(|item| pack_id(item, "pack_id").ok_or(Error::Invalid))
        .collect()
}

fn contains_pack(packs: &[(PathBuf, PackId, Vec<PackId>)], reference: &PackId) -> bool {
    packs.iter().any(|(_, id, _)| matches_pack(id, reference))
}

/// A map is transferred with its bundled packs; private external dependencies
/// must be available at the destination already. Shared packs stay where they are.
fn check_dependencies(
    kind: GameTargetDir,
    mode: Mode,
    paths: &[PathBuf],
    from: &Path,
    to: &Path,
    shared: &Path,
) -> Result<()> {
    if kind == GameTargetDir::MinecraftWorlds {
        for kind in [GameTargetDir::ResourcePacks, GameTargetDir::BehaviorPacks] {
            let private = packs(&from.join(kind.name()))?;
            if private.is_empty() {
                continue;
            }
            let mut available = packs(&to.join(kind.name()))?;
            available.extend(packs(&shared.join(kind.name()))?);
            for world in paths {
                let embedded = packs(&world.join(kind.name()))?;
                for reference in world_refs(world, kind)? {
                    if contains_pack(&private, &reference)
                        && !contains_pack(&available, &reference)
                        && !contains_pack(&embedded, &reference)
                    {
                        return Err(Error::Dependency);
                    }
                }
            }
        }
    } else if matches!(
        kind,
        GameTargetDir::ResourcePacks | GameTargetDir::BehaviorPacks | GameTargetDir::SkinPacks
    ) {
        let primary = packs(&from.join(kind.name()))?;
        let mut available = packs(&to.join(kind.name()))?;
        available.extend(packs(&shared.join(kind.name()))?);
        let selected: Vec<_> = primary
            .iter()
            .filter(|(p, _, _)| paths.contains(p))
            .collect();
        if selected.len() != paths.len() {
            return Err(Error::Invalid);
        }
        for (_, id, _) in &selected {
            if available.iter().any(|(_, other, _)| other.uuid == id.uuid)
                || selected
                    .iter()
                    .filter(|(_, other, _)| other.uuid == id.uuid)
                    .count()
                    > 1
            {
                return Err(Error::Exists);
            }
        }
        if kind == GameTargetDir::SkinPacks {
            return Ok(());
        }
        let other = if kind == GameTargetDir::ResourcePacks {
            GameTargetDir::BehaviorPacks
        } else {
            GameTargetDir::ResourcePacks
        };
        let mut private = primary.clone();
        private.extend(packs(&from.join(other.name()))?);
        available.extend(packs(&to.join(other.name()))?);
        available.extend(packs(&shared.join(other.name()))?);
        for (_, _, dependencies) in &selected {
            for dependency in dependencies {
                if contains_pack(&private, dependency)
                    && !contains_pack(&available, dependency)
                    && !selected
                        .iter()
                        .any(|(_, id, _)| matches_pack(id, dependency))
                {
                    return Err(Error::Dependency);
                }
            }
        }
        if mode == Mode::Move {
            if kind == GameTargetDir::ResourcePacks
                && pack_refs(&from.join("minecraftpe/global_resource_packs.json"))?
                    .iter()
                    .any(|reference| {
                        selected
                            .iter()
                            .any(|(_, id, _)| matches_pack(id, reference))
                    })
            {
                return Err(Error::Dependency);
            }
            let worlds = from.join(GameTargetDir::MinecraftWorlds.name());
            if worlds.try_exists()? {
                archive::directories(&worlds)?;
                for entry in fs::read_dir(worlds)? {
                    let world = entry?.path();
                    if !world.join("level.dat").try_exists()? {
                        continue;
                    }
                    archive::directories(&world)?;
                    if world_refs(&world, kind)?.iter().any(|reference| {
                        selected
                            .iter()
                            .any(|(_, id, _)| matches_pack(id, reference))
                    }) {
                        return Err(Error::Dependency);
                    }
                }
            }
            for (path, _, dependencies) in &private {
                if !paths.contains(path)
                    && dependencies.iter().any(|reference| {
                        selected
                            .iter()
                            .any(|(_, id, _)| matches_pack(id, reference))
                    })
                {
                    return Err(Error::Dependency);
                }
            }
        }
    }
    Ok(())
}

struct Item {
    source: PathBuf,
    destination: PathBuf,
    files: Inventory,
    lock: Option<File>,
}

fn copy(item: &Item, staged: &Path) -> Result<()> {
    for (relative, entry) in &item.files {
        let from = if relative.as_os_str().is_empty() {
            item.source.clone()
        } else {
            item.source.join(relative)
        };
        let to = if relative.as_os_str().is_empty() {
            staged.to_owned()
        } else {
            staged.join(relative)
        };
        match entry {
            Entry::Directory => fs::create_dir(&to)?,
            Entry::File(size, modified) => {
                let mut input = archive::regular_file(&from)?;
                let before = input.metadata()?;
                if before.len() != *size || before.modified()? != *modified {
                    return Err(Error::Changed);
                }
                let mut output = OpenOptions::new().write(true).create_new(true).open(&to)?;
                if io::copy(&mut input.by_ref().take(*size + 1), &mut output)? != *size {
                    return Err(Error::Changed);
                }
                output.set_times(fs::FileTimes::new().set_modified(*modified))?;
                output.sync_all()?;
                if input.metadata()?.modified()? != *modified || input.metadata()?.len() != *size {
                    return Err(Error::Changed);
                }
            }
        }
    }
    Ok(())
}

fn apply(request: &Request, idle: impl Fn() -> Result<()>) -> Result<Vec<PathBuf>> {
    idle()?;
    if request.root.build_type != BuildType::Gdk
        || request.source.xuid() == Some(request.destination.xuid)
        || request
            .source
            .folder()
            .eq_ignore_ascii_case(&request.destination.folder)
        || request.paths.is_empty()
        || !matches!(
            request.kind,
            GameTargetDir::MinecraftWorlds
                | GameTargetDir::ResourcePacks
                | GameTargetDir::BehaviorPacks
                | GameTargetDir::SkinPacks
                | GameTargetDir::Capes
        )
    {
        return Err(Error::UnsafePath);
    }
    archive::directories(&request.root.path)?;
    let source_scope = match &request.source {
        Source::Verified(a) => scope(&request.root.path, a, false)?,
        Source::UnlinkedWorld(folder) => {
            if request.kind != GameTargetDir::MinecraftWorlds
                || !is_unlinked_directory(folder)
                || folder == &player_directory::folder_id(request.destination.xuid).to_string() {
                return Err(Error::UnsafePath);
            }
            let users = request.root.path.join("Users");
            archive::directories(&users)?;
            let player = users.join(folder);
            archive::directories(&player)?;
            // A conflicting or newly identified owner requires fresh selection.
            if !matches!(player_directory::read_recorded_xuid(&player), player_directory::RecordedXuid::Missing) {
                return Err(Error::Changed);
            }
            let dir = user_com_mojang_dir(&request.root.path, folder);
            archive::directories(&dir)?;
            dir
        }
    };
    let target_scope = scope(&request.root.path, &request.destination, true)?;
    let shared = user_com_mojang_dir(&request.root.path, "Shared");
    let source_parent = source_scope.join(request.kind.name());
    let target_parent = target_scope.join(request.kind.name());
    archive::directories(&source_parent)?;
    ensure_directory(&target_parent)?;
    if fs::canonicalize(&source_parent)? == fs::canonicalize(&target_parent)? {
        return Err(Error::UnsafePath);
    }
    let is_world = request.kind == GameTargetDir::MinecraftWorlds;
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for candidate in &request.paths {
        let source = source_path(&source_parent, candidate)?;
        if !seen.insert(source.file_name().unwrap().to_string_lossy().to_lowercase()) {
            return Err(Error::UnsafePath);
        }
        if request.kind != GameTargetDir::Capes && !source.is_dir() {
            return Err(Error::Invalid);
        }
        paths.push(source);
    }
    check_dependencies(
        request.kind,
        request.mode,
        &paths,
        &source_scope,
        &target_scope,
        &shared,
    )?;
    let mut items = Vec::new();
    for source in paths {
        let lock = if is_world { world_lock(&source)? } else { None };
        let files = inventory(&source, is_world)?;
        if is_world {
            validate_world(&source, &files)?;
        }
        // No in-place merge: a map with a colliding storage ID receives a fresh ID.
        // A pack retains its identity and must not be duplicated at the destination.
        let mut destination = target_parent.join(source.file_name().ok_or(Error::UnsafePath)?);
        if destination.try_exists()? {
            if !is_world {
                return Err(Error::Exists);
            }
            destination = target_parent.join(format!("BMCBL-{}", Uuid::new_v4().simple()));
        }
        if destination.try_exists()?
            || items
                .iter()
                .any(|item: &Item| item.destination == destination)
        {
            return Err(Error::Exists);
        }
        items.push(Item {
            source,
            destination,
            files,
            lock,
        });
    }
    // Publication is no-clobber, and copies are built outside directories that
    // Minecraft scans. A failed batch restores earlier moves/publications.
    let temp = if request.mode == Mode::Copy {
        Some(
            tempfile::Builder::new()
                .prefix(".bmcbl-transfer-")
                .tempdir_in(&target_scope)?,
        )
    } else {
        None
    };
    let mut staged = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if let Some(temp) = &temp {
            let path = temp.path().join(i.to_string());
            copy(item, &path)?;
            if is_world {
                validate_world(&path, &inventory(&path, true)?)?;
            }
            staged.push(path);
        } else {
            // Validate each real file, including hard-link exclusion, without copying data.
            for (path, entry) in &item.files {
                if matches!(entry, Entry::File(..)) {
                    archive::regular_file(&if path.as_os_str().is_empty() {
                        item.source.clone()
                    } else {
                        item.source.join(path)
                    })?;
                }
            }
            staged.push(item.source.clone());
        }
    }
    idle()?;
    for item in &items {
        if item.files != inventory(&item.source, is_world)?
            || (is_world && item.lock.is_some() != item.source.join("db/LOCK").try_exists()?)
        {
            return Err(Error::Changed);
        }
    }
    let mut completed = 0;
    for i in 0..items.len() {
        let publication = (|| {
            let item = &mut items[i];
            if request.mode == Mode::Move && item.files != inventory(&item.source, is_world)? {
                return Err(Error::Changed);
            }
            idle()?;
            #[cfg(windows)]
            if request.mode == Mode::Move {
                // NTFS refuses ancestor-directory renames while DB LOCK is open,
                // even with delete sharing. Release only at the final atomic rename
                // after the idle and inventory checks. A newly opened DB can block
                // the rename; in that case the original directory is not removed.
                drop(item.lock.take());
            }
            repository::move_directory(&staged[i], &item.destination).map_err(Error::from)
        })();
        if let Err(error) = publication {
            let mut rollback_failed = false;
            for i in (0..completed).rev() {
                if repository::move_directory(&items[i].destination, &staged[i]).is_err() {
                    rollback_failed = true;
                }
            }
            if rollback_failed {
                notify_paths_changed(vec![source_parent, target_parent]);
                return Err(Error::Partial);
            }
            return Err(error);
        }
        completed += 1;
    }
    let result = items.iter().map(|item| item.destination.clone()).collect();
    notify_paths_changed(if request.mode == Mode::Move {
        vec![source_parent, target_parent]
    } else {
        vec![target_parent]
    });
    Ok(result)
}

pub(crate) fn transfer(request: &Request) -> Result<Vec<PathBuf>> {
    let _exclusive = TRANSFERS.try_lock().map_err(|_| Error::Busy)?;
    apply(request, || archive::game_closed().map_err(Error::from))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::minecraft::paths::Edition;
    use std::sync::Arc;

    fn fixture() -> (tempfile::TempDir, Request, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let account = |xuid| Account {
            folder: player_directory::folder_id(xuid).to_string(),
            xuid,
        };
        let source = account(10);
        let destination = account(20);
        let from = user_com_mojang_dir(root.path(), &source.folder);
        let to = user_com_mojang_dir(root.path(), &destination.folder);
        fs::create_dir_all(from.join("minecraftWorlds")).unwrap();
        fs::create_dir_all(&to).unwrap();
        let world = from.join("minecraftWorlds/world");
        bedrock_world::FlatWorldPlan::parse(2, 2, "bedrock*1,dirt*2,grass_block*1")
            .unwrap()
            .create_new(
                &world,
                bedrock_world::CreateOptions::new("Transfer test", -123),
            )
            .unwrap();
        let request = Request {
            root: GameDataRoot {
                path: Arc::from(root.path()),
                build_type: BuildType::Gdk,
                edition: Edition::Release,
            },
            source: Source::Verified(source),
            destination,
            kind: GameTargetDir::MinecraftWorlds,
            paths: vec![world.clone()],
            mode: Mode::Copy,
        };
        (root, request, world, to)
    }

    #[test]
    fn copies_real_world_and_moves_without_overwriting() {
        let (_root, mut request, world, to) = fixture();
        let meta = fs::read(world.join("level.dat")).unwrap();
        let copied = apply(&request, || Ok(())).unwrap().remove(0);
        assert_eq!(fs::read(copied.join("level.dat")).unwrap(), meta);
        assert_eq!(world.parent().unwrap().join("world"), world);
        assert!(world.exists());
        assert!(bedrock_world::World::open(&copied, bedrock_world::OpenOptions::default()).is_ok());
        request.mode = Mode::Move;
        let moved = apply(&request, || Ok(())).unwrap().remove(0);
        assert_ne!(moved, copied);
        assert!(!world.exists());
        assert!(copied.starts_with(&to) && moved.starts_with(&to));
        assert_eq!(fs::read(moved.join("level.dat")).unwrap(), meta);
        assert_eq!(fs::read(copied.join("level.dat")).unwrap(), meta);
        assert!(bedrock_world::World::open(&moved, bedrock_world::OpenOptions::default()).is_ok());
    }

    #[test]
    fn active_game_locked_world_shared_and_foreign_paths_are_rejected() {
        let (_root, mut req, world, to) = fixture();
        assert_eq!(apply(&req, || Err(Error::Busy)), Err(Error::Busy));
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(world.join("db/LOCK"))
            .unwrap();
        lock.try_lock().unwrap();
        assert_eq!(apply(&req, || Ok(())), Err(Error::Busy));
        drop(lock);
        req.paths = vec![to.clone()];
        assert_eq!(apply(&req, || Ok(())), Err(Error::UnsafePath));
        req.paths = vec![world.clone()];
        req.destination.folder = "Shared".into();
        assert_eq!(apply(&req, || Ok(())), Err(Error::UnsafePath));
        assert!(world.exists());
    }

    #[test]
    fn world_account_offline_private_folder_can_only_transfer_local_worlds() {
        let (_root, mut req, world, to) = fixture();
        let folder = req.source.folder().to_owned();
        req.source = Source::UnlinkedWorld(folder.clone());
        assert!(apply(&req, || Ok(())).unwrap()[0].starts_with(&to));
        assert!(world.exists()); // copy is default
        req.kind = GameTargetDir::ResourcePacks;
        assert_eq!(apply(&req, || Ok(())), Err(Error::UnsafePath));
        req.kind = GameTargetDir::MinecraftWorlds;
        for invalid in ["Shared", "../outside", "001", "0"] {
            req.source = Source::UnlinkedWorld(invalid.into());
            assert_eq!(apply(&req, || Ok(())), Err(Error::UnsafePath));
        }
        req.source = Source::UnlinkedWorld(folder.clone());
        let options = user_com_mojang_dir(&req.root.path, &folder).join("minecraftpe");
        fs::create_dir_all(&options).unwrap();
        fs::write(options.join("options.txt"), "last_xuid:999\n").unwrap();
        assert_eq!(apply(&req, || Ok(())), Err(Error::Changed));
    }

    #[test]
    fn missing_private_world_dependency_requires_copying_pack_first() {
        let (_root, mut req, world, to) = fixture();
        let from = world.parent().unwrap().parent().unwrap();
        let pack = from.join("resource_packs/fixture");
        fs::create_dir_all(&pack).unwrap();
        let id = "11111111-1111-1111-1111-111111111111";
        fs::write(
            pack.join("manifest.json"),
            format!(r#"{{"header":{{"uuid":"{id}","version":[1,0,0]}}}}"#),
        )
        .unwrap();
        fs::write(
            world.join("world_resource_packs.json"),
            format!(r#"[{{"pack_id":"{id}","version":[1,0,0]}}]"#),
        )
        .unwrap();
        assert_eq!(apply(&req, || Ok(())), Err(Error::Dependency));
        req.kind = GameTargetDir::ResourcePacks;
        req.paths = vec![pack.clone()];
        req.mode = Mode::Move;
        assert_eq!(apply(&req, || Ok(())), Err(Error::Dependency));
        req.mode = Mode::Copy;
        let copied = apply(&req, || Ok(())).unwrap().remove(0);
        assert_eq!(copied, to.join("resource_packs/fixture"));
        assert_eq!(apply(&req, || Ok(())), Err(Error::Exists));
        req.kind = GameTargetDir::MinecraftWorlds;
        req.paths = vec![world];
        assert!(apply(&req, || Ok(())).is_ok());
    }
    #[test]
    fn failed_second_move_rolls_back_first_world() {
        let (_root, mut req, world, to) = fixture();
        let second = world.with_file_name("second");
        bedrock_world::FlatWorldPlan::parse(2, 2, "bedrock*1,dirt*2,grass_block*1")
            .unwrap()
            .create_new(&second, bedrock_world::CreateOptions::new("Second", 124))
            .unwrap();
        req.paths.push(second.clone());
        req.mode = Mode::Move;
        let calls = std::cell::Cell::new(0);
        let outcome = apply(&req, || {
            calls.set(calls.get() + 1);
            if calls.get() == 4 {
                Err(Error::Busy)
            } else {
                Ok(())
            }
        });
        assert_eq!(outcome, Err(Error::Busy));
        assert!(world.exists() && second.exists());
        assert_eq!(fs::read_dir(to.join("minecraftWorlds")).unwrap().count(), 0);
    }

    #[test]
    fn nonexistent_known_target_and_single_file_cape_work() {
        let (_root, mut req, world, _) = fixture();
        req.destination = Account {
            xuid: 99,
            folder: player_directory::folder_id(99).to_string(),
        };
        let cape_dir = world.parent().unwrap().parent().unwrap().join("capes");
        fs::create_dir(&cape_dir).unwrap();
        let cape = cape_dir.join("example.mccapes");
        fs::write(&cape, b"fixture cape data").unwrap();
        req.kind = GameTargetDir::Capes;
        req.paths = vec![cape.clone()];
        let installed = apply(&req, || Ok(())).unwrap().remove(0);
        assert_eq!(fs::read(&installed).unwrap(), b"fixture cape data");
        assert!(cape.exists());
    }
}
