//! Discovery helpers for locating Bedrock world folders on disk.

use crate::error::Result;
use crate::level::read;
use crate::nbt::NbtTag;
use crate::version::LevelVersion;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use walkdir::WalkDir;

const SIZE_SCAN_FILE_LIMIT: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
/// Configuration for filesystem world discovery.
pub struct WorldDiscovery {
    /// Root directories to search.
    pub roots: Vec<PathBuf>,
    /// Maximum number of files considered when estimating world size.
    pub size_scan_file_limit: usize,
}

impl WorldDiscovery {
    #[must_use]
    /// Creates discovery options for the given root directories.
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            size_scan_file_limit: SIZE_SCAN_FILE_LIMIT,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// Summary metadata for a discovered Bedrock world folder.
pub struct WorldSummary {
    /// Folder name containing the world.
    pub folder_name: String,
    /// Path to the world folder.
    pub folder_path: PathBuf,
    /// Display name from `levelname.txt` or `level.dat`.
    pub level_name: Option<String>,
    /// Version evidence read directly from `level.dat`.
    #[serde(default)]
    pub level_version: Option<LevelVersion>,
    /// Whether the world contains the Bedrock `db` LevelDB directory.
    #[serde(default)]
    pub has_leveldb: bool,
    /// Whether the world contains the pre-LevelDB Pocket Edition `chunks.dat` file.
    #[serde(default)]
    pub has_chunks_dat: bool,
    /// Whether the world contains the pre-LevelDB Pocket Edition `entities.dat` file.
    #[serde(default)]
    pub has_entities_dat: bool,
    /// Optional `world_icon.*` path.
    pub icon_path: Option<PathBuf>,
    /// Last modified timestamp for the folder.
    pub modified: Option<SystemTime>,
    /// Approximate folder size when the scan stays within the file limit.
    pub size_bytes: Option<u64>,
    /// Parsed `world_behavior_packs.json` content.
    pub behavior_packs: Option<Value>,
    /// Parsed `world_resource_packs.json` content.
    pub resource_packs: Option<Value>,
    /// Number of behavior pack entries.
    pub behavior_packs_count: Option<usize>,
    /// Number of resource pack entries.
    pub resource_packs_count: Option<usize>,
    /// Root directory that yielded this world.
    pub source_root: PathBuf,
}

/// Discovers Bedrock worlds directly under the configured roots.
///
/// `level.dat` is parsed once per discovered world and reused for both the display-name fallback and
/// version detection. The summary also exposes the actual storage files present so callers can choose
/// LevelDB handling or the older `chunks.dat` importer without guessing from a game-version string.
pub fn worlds(options: &WorldDiscovery) -> Result<Vec<WorldSummary>> {
    Ok(entries(
        &options.roots,
        WorldDetail::Full(options.size_scan_file_limit),
    ))
}

/// Metadata read while discovering a world.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorldDetail {
    /// Read the display name, icon and directory timestamp.
    List,
    /// Include a bounded size estimate for a size-based list.
    Size(usize),
    /// Include version, storage markers, dependencies and a bounded size estimate.
    Full(usize),
}

/// Discovers world entries directly under the given storage roots.
pub fn entries(roots: &[PathBuf], detail: WorldDetail) -> Vec<WorldSummary> {
    let mut folders = Vec::new();
    for root in roots {
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push((path, root.clone()));
                }
            }
        }
    }

    let mut worlds: Vec<_> = folders
        .into_iter()
        .filter_map(|(folder, root)| entry(&folder, &root, detail))
        .collect();
    worlds.sort_by_key(|world| std::cmp::Reverse(world.modified));
    worlds
}

/// Reads summary metadata for one world folder without enumerating its siblings.
pub fn summarize(
    folder_path: &Path,
    source_root: &Path,
    size_scan_file_limit: usize,
) -> Option<WorldSummary> {
    entry(
        folder_path,
        source_root,
        WorldDetail::Full(size_scan_file_limit),
    )
}

/// Reads one world entry with the requested metadata.
pub fn entry(folder_path: &Path, source_root: &Path, detail: WorldDetail) -> Option<WorldSummary> {
    let folder_name = folder_path.file_name()?.to_string_lossy().into_owned();
    if folder_name.starts_with('.') || !folder_path.join("level.dat").exists() {
        return None;
    }
    let full = matches!(detail, WorldDetail::Full(_));
    let (level_name, level_version) = read_level_metadata(folder_path, full);
    let has_leveldb = full && folder_path.join("db").is_dir();
    let has_chunks_dat = full && folder_path.join("chunks.dat").is_file();
    let has_entities_dat = full && folder_path.join("entities.dat").is_file();
    let icon_path = find_world_icon(folder_path);
    let modified = fs::metadata(folder_path)
        .and_then(|metadata| metadata.modified())
        .ok();
    let size_bytes = match detail {
        WorldDetail::List => None,
        WorldDetail::Size(limit) | WorldDetail::Full(limit) => dir_size_limited(folder_path, limit),
    };
    let behavior_packs = full
        .then(|| read_json_file(&folder_path.join("world_behavior_packs.json")))
        .flatten();
    let resource_packs = full
        .then(|| read_json_file(&folder_path.join("world_resource_packs.json")))
        .flatten();
    let behavior_packs_count = behavior_packs.as_ref().map(count_packs);
    let resource_packs_count = resource_packs.as_ref().map(count_packs);

    Some(WorldSummary {
        folder_name,
        folder_path: folder_path.to_path_buf(),
        level_name,
        level_version,
        has_leveldb,
        has_chunks_dat,
        has_entities_dat,
        icon_path,
        modified,
        size_bytes,
        behavior_packs,
        resource_packs,
        behavior_packs_count,
        resource_packs_count,
        source_root: source_root.to_path_buf(),
    })
}

fn read_level_metadata(
    folder_path: &Path,
    include_version: bool,
) -> (Option<String>, Option<LevelVersion>) {
    let text_name = fs::read_to_string(folder_path.join("levelname.txt"))
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if !include_version && text_name.is_some() {
        return (text_name, None);
    }
    let document = read(&folder_path.join("level.dat")).ok();
    let level_name = text_name.or_else(|| {
        let document = document.as_ref()?;
        let NbtTag::Compound(root) = &document.root else {
            return None;
        };
        match root.get("LevelName") {
            Some(NbtTag::String(name)) if !name.is_empty() => Some(name.clone()),
            _ => None,
        }
    });
    let level_version = if include_version {
        document
            .as_ref()
            .and_then(|document| LevelVersion::detect(document).ok())
    } else {
        None
    };
    (level_name, level_version)
}

fn find_world_icon(folder_path: &Path) -> Option<PathBuf> {
    ["world_icon.jpeg", "world_icon.jpg", "world_icon.png"]
        .iter()
        .map(|file_name| folder_path.join(file_name))
        .find(|path| path.exists())
}

/// Reads the resource and behavior pack counts for one world.
pub fn pack_counts(folder: &Path) -> (Option<usize>, Option<usize>) {
    (
        read_json_file(&folder.join("world_resource_packs.json"))
            .as_ref()
            .map(count_packs),
        read_json_file(&folder.join("world_behavior_packs.json"))
            .as_ref()
            .map(count_packs),
    )
}

fn read_json_file(path: &Path) -> Option<Value> {
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

fn dir_size_limited(path: &Path, file_limit: usize) -> Option<u64> {
    let mut total = 0_u64;
    let mut file_count = 0_usize;
    for entry in WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_map(std::result::Result::ok)
    {
        let metadata = entry.metadata().ok()?;
        if metadata.is_file() {
            file_count = file_count.saturating_add(1);
            if file_count > file_limit {
                return None;
            }
            total = total.saturating_add(metadata.len());
        }
    }
    Some(total)
}

fn count_packs(value: &Value) -> usize {
    match value {
        Value::Array(values) => values.len(),
        Value::Object(values) => values
            .get("entries")
            .or_else(|| values.get("packs"))
            .and_then(Value::as_array)
            .map_or(values.len(), Vec::len),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::level::{LevelDatDocument, write};
    use indexmap::IndexMap;
    use std::io::Write as _;

    #[test]
    fn discovers_level_dat_worlds_with_version_and_storage_evidence() {
        let root = std::env::temp_dir().join(format!(
            "bedrock-world-worlds-{}",
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        let world = root.join("world");
        fs::create_dir_all(world.join("db")).expect("create world db");
        fs::File::create(world.join("levelname.txt"))
            .expect("create levelname")
            .write_all(b"Test World")
            .expect("write levelname");
        fs::File::create(world.join("chunks.dat")).expect("create chunks.dat");
        fs::File::create(world.join("entities.dat")).expect("create entities.dat");
        let mut level = IndexMap::new();
        level.insert(
            "LevelName".to_string(),
            NbtTag::String("Fallback".to_string()),
        );
        level.insert("StorageVersion".to_string(), NbtTag::Int(8));
        level.insert(
            "LastOpenedWithVersion".to_string(),
            NbtTag::List(vec![
                NbtTag::Int(1),
                NbtTag::Int(14),
                NbtTag::Int(60),
                NbtTag::Int(5),
            ]),
        );
        write(
            &world.join("level.dat"),
            &LevelDatDocument::new(10, NbtTag::Compound(level)),
        )
        .expect("write level.dat");

        let worlds = worlds(&WorldDiscovery::new(vec![root.clone()])).expect("worlds");
        assert_eq!(worlds.len(), 1);
        assert_eq!(worlds[0].level_name.as_deref(), Some("Test World"));
        assert_eq!(
            worlds[0]
                .level_version
                .as_ref()
                .and_then(|version| version.last_opened_with.as_ref())
                .map(|version| version.components()),
            Some(&[1, 14, 60, 5][..])
        );
        assert!(worlds[0].has_leveldb);
        assert!(worlds[0].has_chunks_dat);
        assert!(worlds[0].has_entities_dat);

        fs::write(world.join("world_resource_packs.json"), b"[{}]").unwrap();
        fs::write(world.join("db/00001.ldb"), [0; 64]).unwrap();
        let list = entry(&world, &root, WorldDetail::List).unwrap();
        assert_eq!(list.level_name.as_deref(), Some("Test World"));
        assert_eq!(list.size_bytes, None);
        assert_eq!(list.level_version, None);
        assert_eq!(list.resource_packs_count, None);
        assert!(!list.has_leveldb);

        let sizes = entry(&world, &root, WorldDetail::Size(10)).unwrap();
        assert!(sizes.size_bytes.is_some_and(|bytes| bytes > 64));
        assert_eq!(sizes.resource_packs_count, None);
        let full = summarize(&world, &root, 10).unwrap();
        assert_eq!(full.resource_packs_count, Some(1));
        assert_eq!(pack_counts(&world), (Some(1), None));

        fs::remove_dir_all(root).expect("cleanup");
    }
}
