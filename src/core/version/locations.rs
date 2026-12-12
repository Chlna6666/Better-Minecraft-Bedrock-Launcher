use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

use super::launch_versions::folder_matches;
use crate::utils::file_ops;

type Locations = BTreeMap<String, PathBuf>;
static LOCATIONS: LazyLock<Mutex<io::Result<Locations>>> = LazyLock::new(|| Mutex::new(load()));

pub(crate) fn default_root() -> PathBuf {
    file_ops::bmcbl_subdir("versions")
}

pub(crate) fn install_root() -> PathBuf {
    crate::config::settings::read()
        .ok()
        .and_then(|config| config.game.install_directory)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(default_root)
}

fn lock_registry() -> io::Result<fs::File> {
    let directory = file_ops::config_dir();
    fs::create_dir_all(&directory)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("instances.lock"))?;
    lock.lock()?;
    Ok(lock)
}

pub(super) fn legacy_root() -> Option<PathBuf> {
    #[cfg(windows)]
    return file_ops::windows::legacy_versions();
    #[cfg(not(windows))]
    None
}

pub(crate) fn roots() -> impl Iterator<Item = PathBuf> {
    std::iter::once(default_root()).chain(legacy_root())
}

pub(crate) fn instance_directories() -> impl Iterator<Item = PathBuf> {
    roots()
        .flat_map(|root| {
            fs::read_dir(root)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .map(|entry| entry.path())
        })
        .chain(
            registered()
                .unwrap_or_default()
                .into_iter()
                .filter(|path| path.is_dir()),
        )
}

fn registry() -> PathBuf {
    file_ops::config_dir().join("instances.json")
}

fn load() -> io::Result<Locations> {
    match fs::read(registry()) {
        Ok(bytes) => {
            let locations: Locations = serde_json::from_slice(&bytes)?;
            for (folder, path) in &locations {
                let valid_name = super::api::validate_version_folder_component(folder).is_ok()
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| folder_matches(name, folder));
                let valid_path = path.is_absolute()
                    || path
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)));
                if !valid_name || !valid_path {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("实例 {folder} 的目录登记无效"),
                    ));
                }
            }
            Ok(locations)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Locations::new()),
        Err(error) => Err(error),
    }
}

fn lock() -> MutexGuard<'static, io::Result<Locations>> {
    LOCATIONS.lock().unwrap_or_else(|error| error.into_inner())
}

fn lookup<'a>(locations: &'a Locations, folder: &str) -> Option<&'a PathBuf> {
    locations.get(folder).or_else(|| {
        locations
            .iter()
            .find(|(name, _)| folder_matches(name, folder))
            .map(|(_, path)| path)
    })
}

fn resolve(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        file_ops::bmcbl_dir().join(path)
    }
}

pub(crate) fn directory(folder: &str) -> PathBuf {
    // Managed locations retain their identity even when the drive is disconnected.
    if let Ok(locations) = &*lock()
        && let Some(path) = lookup(locations, folder)
    {
        return resolve(path);
    }
    let default = default_root().join(folder);
    if let Some(legacy) = legacy_root().map(|root| root.join(folder))
        && !default.exists()
        && legacy.exists()
    {
        return legacy;
    }
    default
}

pub(crate) fn registered() -> io::Result<Vec<PathBuf>> {
    let mut cached = lock();
    *cached = load();
    match &*cached {
        Ok(locations) => Ok(locations.values().map(|path| resolve(path)).collect()),
        Err(error) => Err(io::Error::other(format!("无法读取实例目录登记：{error}"))),
    }
}

fn persist(locations: &Locations) -> io::Result<()> {
    let path = registry();
    let parent = file_ops::config_dir();
    fs::create_dir_all(&parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temporary, locations)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

fn name_in_use(locations: &Locations, folder: &str) -> bool {
    lookup(locations, folder).is_some()
        || default_root().join(folder).exists()
        || legacy_root().is_some_and(|root| root.join(folder).exists())
}

pub(super) fn exists(folder: &str) -> io::Result<bool> {
    let guard = lock();
    let locations = guard
        .as_ref()
        .map_err(|error| io::Error::other(error.to_string()))?;
    Ok(name_in_use(locations, folder))
}

pub(crate) fn reserve(preferred: &str, parent: Option<&Path>) -> io::Result<String> {
    let preferred =
        super::api::validate_version_folder_component(preferred).map_err(io::Error::other)?;
    let default = default_root();
    let selected = parent.is_none().then(install_root);
    let parent = parent.or(selected.as_deref()).unwrap_or(&default);
    if !parent.is_absolute() {
        return Err(io::Error::other("实例安装位置必须是绝对路径"));
    }
    if parent
        .ancestors()
        .any(|path| path.join("AppxManifest.xml").is_file())
    {
        return Err(io::Error::other("请在现有游戏实例之外选择安装位置"));
    }
    fs::create_dir_all(parent)?;
    let managed = parent != default && default.canonicalize().ok() != Some(parent.canonicalize()?);
    let mut guard = lock();
    let _file_lock = lock_registry()?;
    *guard = load();
    let locations = guard
        .as_mut()
        .map_err(|error| io::Error::other(error.to_string()))?;
    for suffix in 1_u64.. {
        let folder = if suffix == 1 {
            preferred.clone()
        } else {
            format!("{preferred} ({suffix})")
        };
        if name_in_use(locations, &folder) {
            continue;
        }
        let directory = parent.join(&folder);
        match fs::create_dir(&directory) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
            Ok(()) => {}
        }
        if managed && let Err(error) = update(locations, &folder, Some((&folder, &directory))) {
            let _ = fs::remove_dir(&directory);
            return Err(error);
        }
        return Ok(folder);
    }
    unreachable!("instance folder suffix exhausted")
}

fn update(locations: &mut Locations, folder: &str, new: Option<(&str, &Path)>) -> io::Result<()> {
    let mut next = locations.clone();
    next.retain(|name, _| !folder_matches(name, folder));
    if let Some((name, path)) = new {
        let path = path.strip_prefix(file_ops::bmcbl_dir()).unwrap_or(path);
        next.insert(name.to_owned(), path.to_path_buf());
    }
    persist(&next)?;
    *locations = next;
    Ok(())
}

pub(crate) fn relocate(folder: &str, new: Option<(&str, &Path)>) -> io::Result<()> {
    let mut guard = lock();
    let _file_lock = lock_registry()?;
    *guard = load();
    let locations = guard
        .as_mut()
        .map_err(|error| io::Error::other(error.to_string()))?;
    if lookup(locations, folder).is_some() {
        update(locations, folder, new)?;
    }
    Ok(())
}
