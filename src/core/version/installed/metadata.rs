use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Instant, SystemTime};

use crate::core::minecraft::appx::utils::{
    find_manifest_path, read_executable_product_version, read_identity_file,
};

const MAX_FILES: usize = 512;
type ManifestIdentity = (String, String);
static MANIFESTS: LazyLock<Mutex<FileCache<ManifestIdentity>>> = LazyLock::new(Default::default);
static EXECUTABLES: LazyLock<Mutex<FileCache<Option<String>>>> = LazyLock::new(Default::default);

#[derive(PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64),
}

impl Stamp {
    fn read(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;

        let metadata = fs::metadata(path).ok()?;
        Some(Self {
            size: metadata.len(),
            modified: metadata.modified().ok()?,
            created: metadata.created().ok(),
            #[cfg(unix)]
            identity: (metadata.dev(), metadata.ino()),
        })
    }
}

struct Record<T> {
    stamp: Stamp,
    value: T,
    accessed: Instant,
}

struct FileCache<T>(HashMap<PathBuf, Record<T>>);

impl<T> Default for FileCache<T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

fn parse<T: Clone, E>(
    cache: &Mutex<FileCache<T>>,
    path: &Path,
    read: impl FnOnce(&Path) -> Result<T, E>,
) -> Result<T, E> {
    let before = Stamp::read(path);
    if let Some(stamp) = before.as_ref() {
        let mut cache = cache.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(record) = cache.0.get_mut(path)
            && &record.stamp == stamp
        {
            record.accessed = Instant::now();
            return Ok(record.value.clone());
        }
    }

    let value = read(path)?;
    if let Some(stamp) = before
        && Stamp::read(path).as_ref() == Some(&stamp)
    {
        let mut cache = cache.lock().unwrap_or_else(|error| error.into_inner());
        cache.0.insert(
            path.to_owned(),
            Record {
                stamp,
                value: value.clone(),
                accessed: Instant::now(),
            },
        );
        if cache.0.len() > MAX_FILES
            && let Some(oldest) = cache
                .0
                .iter()
                .min_by_key(|(_, entry)| entry.accessed)
                .map(|(path, _)| path.clone())
        {
            cache.0.remove(&oldest);
        }
    }
    Ok(value)
}

pub(super) fn identity(directory: &Path) -> Result<ManifestIdentity, String> {
    let path = find_manifest_path(directory)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("未找到 AppxManifest.xml: {}", directory.display()))?;
    parse(&MANIFESTS, &path, read_identity_file)
}

pub(super) fn product_version(path: &Path) -> Result<Option<String>, String> {
    parse(&EXECUTABLES, path, read_executable_product_version)
}

pub(in crate::core::version) fn relocate(old: &Path, new: Option<&Path>) {
    move_records(&MANIFESTS, old, new);
    move_records(&EXECUTABLES, old, new);
}

fn move_records<T>(cache: &Mutex<FileCache<T>>, old: &Path, new: Option<&Path>) {
    let mut cache = cache.lock().unwrap_or_else(|error| error.into_inner());
    let keys = cache
        .0
        .keys()
        .filter(|path| path.starts_with(old))
        .cloned()
        .collect::<Vec<_>>();
    for key in keys {
        if let Some(record) = cache.0.remove(&key)
            && let Some(new) = new
            && let Ok(relative) = key.strip_prefix(old)
        {
            cache.0.entry(new.join(relative)).or_insert(record);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_files_reuse_parsed_values_and_replacements_are_read() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("manifest");
        let cache = Mutex::new(FileCache::default());
        fs::write(&path, "one").unwrap();
        let read = |path: &Path| fs::read_to_string(path);
        assert_eq!(parse(&cache, &path, read).unwrap(), "one");
        assert_eq!(
            parse(&cache, &path, |_| -> std::io::Result<String> {
                panic!("unchanged file should not be parsed again");
            })
            .unwrap(),
            "one"
        );
        fs::write(&path, "second").unwrap();
        assert_eq!(parse(&cache, &path, read).unwrap(), "second");
    }
}
