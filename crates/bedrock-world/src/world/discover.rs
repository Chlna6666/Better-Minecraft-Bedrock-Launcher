//! Discovery helpers for locating Bedrock world folders on disk.

use crate::error::Result;
use crate::level::parse;
use crate::nbt::NbtTag;
use crate::version::LevelVersion;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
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
    /// Last modified timestamp of the world directory or its saved metadata.
    pub modified: Option<SystemTime>,
    /// Last play time recorded by Bedrock in level.dat, when valid.
    #[serde(default)]
    pub last_played: Option<SystemTime>,
    /// Filesystem revision for efficient change detection; not persisted in world exports.
    #[serde(skip)]
    pub revision: WorldRevision,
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

const WORLD_ICON_NAMES: [&str; 3] = ["world_icon.jpeg", "world_icon.jpg", "world_icon.png"];

/// Cheap identity for a world metadata file. Includes creation time and, on Unix,
/// file identity/change time to detect atomic replacement even with preserved mtimes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileRevision {
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl FileRevision {
    fn from_metadata(metadata: fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
            len: metadata.len(),
            #[cfg(unix)]
            identity: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        }
    }

    fn read(path: &Path) -> io::Result<Option<Self>> {
        match fs::metadata(path) {
            Ok(metadata) if metadata.is_file() => Ok(Some(Self::from_metadata(metadata))),
            Ok(_) => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// Filesystem revision of a world's directory, level metadata and selected cover.
/// Reading it performs only bounded metadata lookups, never opens LevelDB or images.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorldRevision {
    directory: Option<FileRevision>,
    level: Option<FileRevision>,
    name: Option<FileRevision>,
    icon: Option<(usize, FileRevision)>,
}

impl WorldRevision {
    /// Returns no revision when the folder or its level.dat is absent; other I/O
    /// errors remain distinguishable from deletion for callers watching live worlds.
    pub fn read(folder: &Path) -> io::Result<Option<Self>> {
        let directory = match fs::metadata(folder) {
            Ok(metadata) if metadata.is_dir() => FileRevision::from_metadata(metadata),
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let Some(level) = FileRevision::read(&folder.join("level.dat"))? else {
            return Ok(None);
        };
        let name = FileRevision::read(&folder.join("levelname.txt"))?;
        let mut icon = None;
        for (index, file) in WORLD_ICON_NAMES.iter().enumerate() {
            if let Some(revision) = FileRevision::read(&folder.join(file))? {
                icon = Some((index, revision));
                break;
            }
        }
        Ok(Some(Self {
            directory: Some(directory),
            level: Some(level),
            name,
            icon,
        }))
    }

    /// Revision of the selected cover, including its directory's identity.
    /// The directory revision also catches same-size, timestamp-preserving
    /// atomic replacements on filesystems without a portable inode API.
    pub fn icon_revision(self) -> Option<(FileRevision, FileRevision)> {
        Some((self.icon?.1, self.directory?))
    }

    fn icon_path(self, folder: &Path) -> Option<PathBuf> {
        self.icon
            .map(|(index, _)| folder.join(WORLD_ICON_NAMES[index]))
    }

    /// Latest modification of the folder or saved level metadata. Updating a file
    /// in place does not necessarily update its parent directory's modification time.
    pub fn modified(self) -> Option<SystemTime> {
        [
            self.directory,
            self.level,
            self.name,
            self.icon.map(|(_, revision)| revision),
        ]
        .into_iter()
        .flatten()
        .filter_map(|file| file.modified)
        .max()
    }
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
    /// Read the display name, icon and metadata revision.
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
    if folder_name.starts_with('.') {
        return None;
    }
    // Capture before reading metadata, so a concurrent game write cannot make
    // stale parsed data appear to belong to a newer revision.
    let revision = WorldRevision::read(folder_path).ok()??;
    let full = matches!(detail, WorldDetail::Full(_));
    let (level_name, level_version, last_played) =
        read_level_metadata(folder_path, full, revision).ok()?;
    let has_leveldb = full && folder_path.join("db").is_dir();
    let has_chunks_dat = full && folder_path.join("chunks.dat").is_file();
    let has_entities_dat = full && folder_path.join("entities.dat").is_file();
    let icon_path = revision.icon_path(folder_path);
    // On Windows the game may permit metadata queries while denying file
    // reads. Don't commit a new icon revision until the file is readable.
    if let Some(icon) = &icon_path {
        fs::File::open(icon).ok()?;
    }
    let modified = revision.modified();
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
    // Writes or atomic replacement during this read must be revisited. The
    // launcher retains the previous row if the folder still exists.
    if WorldRevision::read(folder_path).ok()?? != revision {
        return None;
    }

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
        last_played,
        revision,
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
    revision: WorldRevision,
) -> io::Result<(Option<String>, Option<LevelVersion>, Option<SystemTime>)> {
    let text_name = match fs::read_to_string(folder_path.join("levelname.txt")) {
        Ok(value) => Some(value.trim().to_string()).filter(|value| !value.is_empty()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidData
            ) =>
        {
            None
        }
        Err(error) => return Err(error),
    };
    // LastPlayed comes from Bedrock, not the host filesystem. Keep the ordinary
    // list reader bounded for malformed/custom worlds; full discovery retains
    // its original detailed parsing contract.
    const LIST_LEVEL_DAT_LIMIT: u64 = 16 * 1024 * 1024;
    let level_path = folder_path.join("level.dat");
    let bytes = if include_version {
        Some(fs::read(level_path)?)
    } else if revision
        .level
        .is_some_and(|file| file.len <= LIST_LEVEL_DAT_LIMIT)
    {
        let mut bytes = Vec::new();
        fs::File::open(level_path)?
            .take(LIST_LEVEL_DAT_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        (bytes.len() as u64 <= LIST_LEVEL_DAT_LIMIT).then_some(bytes)
    } else {
        None
    };
    // Unlike malformed NBT on disk, sharing/permission errors cannot be
    // confirmed as a new revision. Let the caller keep the old summary/retry.
    let document = bytes.and_then(|bytes| parse(&bytes).ok());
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
    let last_played = document.as_ref().and_then(|document| {
        let NbtTag::Compound(root) = &document.root else {
            return None;
        };
        let seconds = match root.get("LastPlayed")? {
            NbtTag::Long(value) => u64::try_from(*value).ok()?,
            NbtTag::Int(value) => u64::try_from(*value).ok()?,
            _ => return None,
        };
        // Bedrock records Unix seconds. Reject zero, negative, and dates beyond
        // the maximum representable calendar year rather than inventing dates.
        (1..=253_402_300_799)
            .contains(&seconds)
            .then(|| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
            .flatten()
    });
    Ok((level_name, level_version, last_played))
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
        level.insert("LastPlayed".to_string(), NbtTag::Long(1_798_719_074));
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
        assert_eq!(
            list.last_played,
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_719_074))
        );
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
