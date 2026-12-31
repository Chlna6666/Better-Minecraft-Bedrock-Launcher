use super::launch_versions::LaunchVersionEntry;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) mod downloads;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Usage {
    pub files: u64,
    pub worlds: u64,
    pub packs: u64,
}

impl Usage {
    pub fn bytes(&self) -> u64 {
        self.files
            .saturating_add(self.worlds)
            .saturating_add(self.packs)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Instance {
    pub folder: Arc<str>,
    pub path: Arc<str>,
    pub usage: Usage,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Report {
    pub versions: Vec<Instance>,
    pub downloads: u64,
    pub partial: bool,
}

impl Report {
    pub(crate) fn total(&self) -> u64 {
        self.versions
            .iter()
            .fold(self.downloads, |total, instance| {
                total.saturating_add(instance.usage.bytes())
            })
    }
}

const CACHE_SCHEMA: u8 = 2;
const MAX_CACHE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct CachedReport<T> {
    schema: u8,
    report: T,
}

fn cache_path() -> PathBuf {
    crate::utils::file_ops::cache_dir().join("storage-usage.json")
}

pub(crate) fn load_cached() -> Option<Report> {
    load(&cache_path())
}

pub(crate) fn save_cached(report: &Report) -> io::Result<()> {
    save(&cache_path(), report)
}

fn load(path: &Path) -> Option<Report> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_CACHE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_CACHE_BYTES {
        return None;
    }
    let cached: CachedReport<Report> = serde_json::from_slice(&bytes).ok()?;
    (cached.schema == CACHE_SCHEMA && !cached.report.partial).then_some(cached.report)
}

fn save(path: &Path, report: &Report) -> io::Result<()> {
    // Do not replace the last reliable snapshot with a partial scan.
    if report.partial {
        return Ok(());
    }
    let bytes = serde_json::to_vec(&CachedReport {
        schema: CACHE_SCHEMA,
        report,
    })?;
    if bytes.len() as u64 > MAX_CACHE_BYTES {
        return Ok(());
    }
    let parent = path.parent().expect("storage cache has a directory");
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(&bytes)?;
    tmp.flush()?;
    tmp.persist(path)?;
    Ok(())
}

pub(crate) fn inspect(versions: &[LaunchVersionEntry]) -> (Report, downloads::Snapshot) {
    let mut report = Report::default();
    let downloads = downloads::inspect(&mut report.partial);
    report.downloads = downloads.bytes;
    let mut seen = std::collections::HashSet::new();
    for entry in versions {
        let root = Path::new(entry.path.as_ref());
        if seen.insert(root) {
            report.versions.push(Instance {
                folder: entry.folder.clone(),
                path: entry.path.clone(),
                usage: measure(root, &mut report.partial),
            });
        }
    }
    report
        .versions
        .sort_by_key(|instance| std::cmp::Reverse(instance.usage.bytes()));
    (report, downloads)
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

// Report logical sizes inside instance roots only. Redirected game data can be
// shared by several versions and must not be attributed to each one.
fn measure(root: &Path, partial: &mut bool) -> Usage {
    let mut total = Usage::default();
    let root_components = root.components().count();
    let mut categories = Vec::<UsageBucket>::new();
    let mut entries = walkdir::WalkDir::new(root)
        .follow_root_links(false)
        .into_iter();
    while let Some(entry) = entries.next() {
        let Ok(entry) = entry else {
            *partial = true;
            continue;
        };
        if entry.file_type().is_symlink() {
            continue;
        }
        // WalkDir yields directories before their children. Reuse the first
        // classified ancestor instead of splitting every file's full path.
        let depth = entry.depth();
        categories.truncate(depth);
        let parent = if categories.len() == depth {
            categories.last().copied().unwrap_or(UsageBucket::Files)
        } else {
            classify_components(
                entry
                    .path()
                    .components()
                    .skip(root_components)
                    .take(depth.saturating_sub(1)),
            )
        };
        if entry.file_type().is_dir() && categories.len() == depth {
            let category = if depth != 0 && matches!(parent, UsageBucket::Files) {
                UsageBucket::from_name(entry.file_name())
            } else {
                parent
            };
            categories.push(category);
        }
        let Ok(meta) = entry.metadata() else {
            *partial = true;
            continue;
        };
        if is_link(&meta) {
            if meta.is_dir() {
                entries.skip_current_dir();
            }
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let bucket = match parent {
            UsageBucket::Files => &mut total.files,
            UsageBucket::Worlds => &mut total.worlds,
            UsageBucket::Packs => &mut total.packs,
        };
        *bucket = bucket.saturating_add(meta.len());
    }
    total
}

#[derive(Clone, Copy)]
enum UsageBucket {
    Files,
    Worlds,
    Packs,
}
impl UsageBucket {
    fn from_name(part: &std::ffi::OsStr) -> Self {
        if part.eq_ignore_ascii_case("minecraftWorlds") {
            Self::Worlds
        } else if [
            "mods",
            "resource_packs",
            "behavior_packs",
            "skin_packs",
            "development_resource_packs",
            "development_behavior_packs",
        ]
        .iter()
        .any(|name| part.eq_ignore_ascii_case(name))
        {
            Self::Packs
        } else {
            Self::Files
        }
    }
}
#[cold]
#[inline(never)]
fn classify_components<'a>(
    components: impl Iterator<Item = std::path::Component<'a>>,
) -> UsageBucket {
    for component in components {
        let category = UsageBucket::from_name(component.as_os_str());
        if !matches!(category, UsageBucket::Files) {
            return category;
        }
    }
    UsageBucket::Files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_cache_roundtrip_keeps_last_complete_report() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/storage-usage.json");
        assert!(load(&path).is_none());
        let old = Report {
            versions: vec![Instance {
                folder: Arc::from("test-instance"),
                path: Arc::from("library/test-instance"),
                usage: Usage {
                    files: 3,
                    worlds: 5,
                    packs: 7,
                },
            }],
            downloads: 11,
            partial: false,
        };
        save(&path, &old).unwrap();
        assert_eq!(load(&path), Some(old.clone()));
        save(
            &path,
            &Report {
                partial: true,
                ..Report::default()
            },
        )
        .unwrap();
        assert_eq!(load(&path), Some(old));
        save(&path, &Report::default()).unwrap();
        assert_eq!(load(&path).unwrap().total(), 0);
        std::fs::write(
            &path,
            br#"{"schema":1,"report":{"versions":[],"downloads":0,"partial":false}}"#,
        )
        .unwrap();
        assert!(load(&path).is_none());
        std::fs::write(&path, b"not json").unwrap();
        assert!(load(&path).is_none());
    }
    #[test]
    fn counts_each_file_in_one_category() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (file, bytes) in [
            ("Minecraft.exe", 3),
            ("games/minecraftWorlds/w/db/1", 5),
            ("mods/a", 7),
            ("minecraftWorlds/w/resource_packs/a", 9),
        ] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0; bytes]).unwrap();
        }
        let mut partial = false;
        let usage = measure(root, &mut partial);
        assert!(!partial);
        assert_eq!(
            (usage.files, usage.worlds, usage.packs, usage.bytes()),
            (3, 14, 7, 24)
        );
        measure(&root.join("absent"), &mut partial);
        assert!(partial);
    }
    #[test]
    fn directory_classification_resets_at_siblings_and_ignores_root_name() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("resource_packs");
        for (file, bytes) in [
            ("a/skin_packs", 3),
            ("mods/a/minecraftWorlds/w", 5),
            ("minecraftWorlds/w/MODS/a", 7),
            ("a/Development_Resource_Packs/p", 11),
            ("b/c", 13),
        ] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0; bytes]).unwrap();
        }
        let mut partial = false;
        let usage = measure(&root, &mut partial);
        assert!(!partial);
        assert_eq!(usage.files, 16);
        assert_eq!(usage.worlds, 7);
        assert_eq!(usage.packs, 16);
    }
}
