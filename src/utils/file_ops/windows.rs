use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context as _, Result};

const PORTABLE_MARKER: &str = "BMCBL.portable";
const LEGACY_VERSIONS: &str = "legacy-versions.json";
static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

fn standard_dir() -> Result<PathBuf> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join("BMCBL"))
        .context("无法定位 Windows Roaming AppData")
}

pub(super) fn data_dir() -> PathBuf {
    DATA_DIR
        .get()
        .cloned()
        .unwrap_or_else(|| standard_dir().unwrap_or_else(|_| super::exe_dir().join("BMCBL")))
}

pub(crate) fn initialize() -> Result<Option<StorageMigration>> {
    let executable_dir = super::exe_dir();
    let legacy = executable_dir.join("BMCBL");
    let portable_marker = executable_dir.join(PORTABLE_MARKER);
    if portable_marker.is_file() {
        let _ = DATA_DIR.set(legacy);
        return Ok(None);
    }
    let standard = standard_dir()?;
    let migration = !(legacy == standard
        || legacy
            .canonicalize()
            .is_ok_and(|path| standard.canonicalize().is_ok_and(|other| path == other))
        || standard.join(LEGACY_VERSIONS).is_file()
        || !has_legacy_data(&legacy));
    let _ = DATA_DIR.set(if migration {
        legacy.clone()
    } else {
        standard.clone()
    });
    Ok(migration.then(|| StorageMigration::new(legacy, standard, portable_marker)))
}

// TODO(legacy-portable-migration): remove detection, prompt and copying when
// releases with EXE-adjacent storage are outside the supported upgrade range.
// Keep reading the registered instance root after removing the migration.
fn has_legacy_data(legacy: &Path) -> bool {
    legacy.join("config/settings.toml").is_file()
        || ["versions", "plugins", "backups", "map_history"]
            .into_iter()
            .any(|name| {
                fs::read_dir(legacy.join(name)).is_ok_and(|mut entries| entries.next().is_some())
            })
}

#[derive(Clone)]
pub(crate) struct StorageMigration {
    pub(crate) source: PathBuf,
    pub(crate) destination: PathBuf,
    pub(crate) uses_existing_destination: bool,
    portable_marker: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MigrationProgress {
    Scanning,
    Copying { copied: u64, total: u64 },
    Finishing,
}

impl MigrationProgress {
    pub(crate) fn percent(self) -> u8 {
        match self {
            Self::Scanning => 0,
            Self::Copying { copied, total } => copied
                .saturating_mul(100)
                .checked_div(total.max(1))
                .unwrap_or(0)
                .min(99) as u8,
            Self::Finishing => 99,
        }
    }
}

impl StorageMigration {
    fn new(source: PathBuf, destination: PathBuf, portable_marker: PathBuf) -> Self {
        let uses_existing_destination = migration_entries(&source).is_ok_and(|entries| {
            entries
                .iter()
                .any(|entry| destination.join(entry.file_name()).exists())
        });
        Self {
            source,
            destination,
            uses_existing_destination,
            portable_marker,
        }
    }

    pub(crate) fn migrate(&self, progress: impl FnMut(MigrationProgress)) -> Result<()> {
        migrate(
            &self.source,
            &self.destination,
            self.uses_existing_destination,
            progress,
        )
    }

    pub(crate) fn keep_portable(&self) -> Result<()> {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.portable_marker)
        {
            Ok(_) => Ok(()),
            Err(error)
                if error.kind() == io::ErrorKind::AlreadyExists
                    && self.portable_marker.is_file() =>
            {
                Ok(())
            }
            Err(error) => Err(error).context("无法保存便携模式"),
        }
    }
}

fn migrate(
    legacy: &Path,
    standard: &Path,
    use_existing: bool,
    mut progress: impl FnMut(MigrationProgress),
) -> Result<()> {
    let roots = serde_json::to_vec(&legacy.join("versions"))?;
    if use_existing {
        progress(MigrationProgress::Finishing);
        // An explicit decision to use the already-initialized destination.
        let mut record = tempfile::NamedTempFile::new_in(standard)?;
        std::io::Write::write_all(&mut record, &roots)?;
        record.as_file().sync_all()?;
        record.persist_noclobber(standard.join(LEGACY_VERSIONS))?;
        return Ok(());
    }

    let parent = standard.parent().context("缺少迁移目标的父目录")?;
    fs::create_dir_all(parent)?;
    let staging = tempfile::Builder::new()
        .prefix(".bmcbl-migrate-")
        .tempdir_in(parent)?;
    copy_migration_data(legacy, staging.path(), &mut progress)?;
    progress(MigrationProgress::Finishing);
    fs::write(staging.path().join(LEGACY_VERSIONS), roots)?;
    if standard.exists() {
        commit_into_existing(staging.path(), standard)
    } else {
        fs::rename(staging.path(), standard).context("无法启用迁移后的目录")
    }
}

fn copy_migration_data(
    legacy: &Path,
    staging: &Path,
    progress: &mut impl FnMut(MigrationProgress),
) -> Result<()> {
    progress(MigrationProgress::Scanning);
    let mut plan = Vec::new();
    for entry in migration_entries(legacy)? {
        collect_copy_entries(&entry.path(), staging.join(entry.file_name()), &mut plan)?;
    }
    let total = plan
        .iter()
        .map(|entry| entry.2.unwrap_or_default())
        .fold(0_u64, u64::saturating_add);
    let mut copied = 0_u64;
    progress(MigrationProgress::Copying { copied, total });
    for (source, target, size) in plan {
        let result = if size.is_some() {
            fs::copy(&source, &target)
        } else {
            fs::create_dir(&target).map(|()| 0)
        };
        let bytes = result.with_context(|| format!("无法复制 {}", source.display()))?;
        if size.is_some() {
            copied = copied.saturating_add(bytes);
            progress(MigrationProgress::Copying { copied, total });
        }
    }
    Ok(())
}

fn migration_entries(legacy: &Path) -> io::Result<Vec<fs::DirEntry>> {
    fs::read_dir(legacy)?
        .filter(|result| {
            result.as_ref().is_err()
                || result.as_ref().is_ok_and(|entry| {
                    let name = entry.file_name();
                    !["versions", "cache", "runtime", LEGACY_VERSIONS]
                        .iter()
                        .any(|skip| name.to_string_lossy().eq_ignore_ascii_case(skip))
                })
        })
        .collect()
}

fn commit_into_existing(staging: &Path, standard: &Path) -> Result<()> {
    let mut entries = fs::read_dir(staging)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    // Publish the decision only after every migrated directory is in place.
    entries.sort_by_key(|name| name == LEGACY_VERSIONS);
    let mut installed = Vec::new();
    for name in entries {
        let target = standard.join(&name);
        let result = match target.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::rename(staging.join(&name), &target)
            }
            Ok(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, "目标已存在")),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            for copied in installed.into_iter().rev() {
                fs::rename(standard.join(&copied), staging.join(&copied)).with_context(|| {
                    format!("无法撤回迁移文件 {}", standard.join(&copied).display())
                })?;
            }
            return Err(error).with_context(|| format!("无法迁移到 {}", target.display()));
        }
        installed.push(name);
    }
    Ok(())
}

fn collect_copy_entries(
    source: &Path,
    target: PathBuf,
    plan: &mut Vec<(PathBuf, PathBuf, Option<u64>)>,
) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(io::Error::other(format!(
            "迁移目录包含链接：{}",
            source.display()
        )));
    }
    if metadata.is_dir() {
        plan.push((source.to_path_buf(), target.clone(), None));
        for child in fs::read_dir(source)? {
            let child = child?;
            collect_copy_entries(&child.path(), target.join(child.file_name()), plan)?;
        }
    } else {
        plan.push((source.to_path_buf(), target, Some(metadata.len())));
    }
    Ok(())
}

pub(crate) fn legacy_versions() -> Option<PathBuf> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| {
        let record = fs::read(data_dir().join(LEGACY_VERSIONS)).ok()?;
        let path: PathBuf = serde_json::from_slice(&record).ok()?;
        path.is_absolute().then_some(path)
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_keeps_instances_and_copies_backup() {
        let directory = tempfile::tempdir().unwrap();
        let legacy = directory.path().join("portable/BMCBL");
        let standard = directory.path().join("local/BMCBL");
        fs::create_dir_all(legacy.join("versions/instance")).unwrap();
        fs::create_dir_all(legacy.join("backups")).unwrap();
        fs::write(legacy.join("backups/world"), b"data").unwrap();
        let mut progress = Vec::new();
        migrate(&legacy, &standard, false, |event| progress.push(event)).unwrap();
        assert_eq!(progress.first(), Some(&MigrationProgress::Scanning));
        assert!(progress.contains(&MigrationProgress::Copying {
            copied: 4,
            total: 4
        }));
        assert_eq!(progress.last(), Some(&MigrationProgress::Finishing));
        assert!(legacy.join("versions/instance").is_dir());
        assert!(!standard.join("versions").exists());
        assert_eq!(fs::read(standard.join("backups/world")).unwrap(), b"data");
        assert_eq!(
            serde_json::from_slice::<PathBuf>(&fs::read(standard.join(LEGACY_VERSIONS)).unwrap())
                .unwrap(),
            legacy.join("versions"),
        );
    }

    #[test]
    fn migration_preserves_existing_runtime_and_rejects_conflicting_settings() {
        let directory = tempfile::tempdir().unwrap();
        let legacy = directory.path().join("portable/BMCBL");
        let standard = directory.path().join("local/BMCBL");
        fs::create_dir_all(legacy.join("config")).unwrap();
        fs::create_dir_all(standard.join("runtime")).unwrap();
        fs::write(legacy.join("config/settings.toml"), b"old settings").unwrap();
        fs::write(standard.join("runtime/BLoader.dll"), b"runtime").unwrap();
        migrate(&legacy, &standard, false, |_| {}).unwrap();
        assert_eq!(
            fs::read(standard.join("config/settings.toml")).unwrap(),
            b"old settings"
        );
        assert_eq!(
            fs::read(standard.join("runtime/BLoader.dll")).unwrap(),
            b"runtime"
        );

        let conflict = directory.path().join("conflict");
        fs::create_dir_all(conflict.join("config")).unwrap();
        fs::write(conflict.join("config/settings.toml"), b"existing settings").unwrap();
        assert!(migrate(&legacy, &conflict, false, |_| {}).is_err());
        assert_eq!(
            fs::read(conflict.join("config/settings.toml")).unwrap(),
            b"existing settings"
        );
        assert!(!conflict.join(LEGACY_VERSIONS).exists());
    }
}
