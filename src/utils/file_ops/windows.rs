use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context as _, Result};

const PORTABLE_MARKER: &str = "BMCBL.portable";
const MANUAL_MIGRATION: &str = "BMCBL.migrate-to-user";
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
        // Explicitly armed portable migration does not change the live root.
        // Only at startup, and only for the exact same source/target, may it
        // pass through the existing pre-service confirmation.
        if let Ok(standard) = standard_dir() {
            let intent = executable_dir.join(MANUAL_MIGRATION);
            if manual_intent_matches(&intent, &legacy, &standard) {
                if portable_record_matches(&legacy, &standard) {
                    let _ = DATA_DIR.set(standard);
                    return Ok(None);
                }
                if safe_manual_paths(&legacy, &standard).is_ok() {
                    let _ = DATA_DIR.set(legacy.clone());
                    return Ok(Some(StorageMigration {
                        source: legacy,
                        destination: standard,
                        uses_existing_destination: false,
                        portable_marker,
                        manual_intent: Some(intent),
                    }));
                }
            }
        }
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
    manual_intent: Option<PathBuf>,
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
            manual_intent: None,
        }
    }

    pub(crate) fn migrate(&self, progress: impl FnMut(MigrationProgress)) -> Result<()> {
        if let Some(intent) = self.manual_intent.as_ref() {
            anyhow::ensure!(
                manual_intent_matches(intent, &self.source, &self.destination),
                "迁移预约已取消或数据路径已改变"
            );
            safe_manual_paths(&self.source, &self.destination)?;
            return migrate_impl(&self.source, &self.destination, false, true, progress);
        }
        migrate(
            &self.source,
            &self.destination,
            self.uses_existing_destination,
            progress,
        )
    }

    pub(crate) fn keep_portable(&self) -> Result<()> {
        if let Some(intent) = self.manual_intent.as_ref() {
            // Only clear our own scheduling marker. Never remove either data directory.
            if manual_intent_matches(intent, &self.source, &self.destination) {
                fs::remove_file(intent).context("无法取消迁移预约")?;
            }
            return Ok(());
        }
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

/// A read-only plan for the current process. Enabling it only creates a
/// marker beside the executable; the next process re-checks the plan.
#[derive(Clone)]
pub(crate) struct ManualMigration {
    pub(crate) source: PathBuf,
    pub(crate) destination: PathBuf,
    pub(crate) pending: bool,
    intent: PathBuf,
}

impl ManualMigration {
    pub(crate) fn for_current_process() -> Result<Self> {
        let executable_dir = super::exe_dir();
        let source = executable_dir.join("BMCBL");
        let destination = standard_dir()?;
        anyhow::ensure!(
            DATA_DIR.get() == Some(&source) && plain_file(&executable_dir.join(PORTABLE_MARKER)),
            "当前未使用便携数据目录"
        );
        let intent = executable_dir.join(MANUAL_MIGRATION);
        let pending = manual_intent_matches(&intent, &source, &destination);
        if !pending {
            safe_manual_paths(&source, &destination)?;
        }
        Ok(Self {
            source,
            destination,
            pending,
            intent,
        })
    }

    pub(crate) fn schedule(&self) -> Result<()> {
        let plan = Self::for_current_process()?;
        anyhow::ensure!(
            self.source == plan.source
                && self.destination == plan.destination
                && self.intent == plan.intent,
            "迁移路径已改变"
        );
        if plan.pending {
            return Ok(());
        }
        safe_manual_paths(&self.source, &self.destination)?;
        let payload = serde_json::to_vec(&manual_identity(&self.source, &self.destination)?)?;
        let parent = self.intent.parent().context("缺少程序目录")?;
        let mut flag = tempfile::NamedTempFile::new_in(parent)?;
        std::io::Write::write_all(&mut flag, &payload)?;
        flag.as_file().sync_all()?;
        flag.persist_noclobber(&self.intent)
            .context("未写入迁移预约文件")?;
        Ok(())
    }

    pub(crate) fn cancel(&self) -> Result<()> {
        let plan = Self::for_current_process()?;
        anyhow::ensure!(
            plan.pending
                && self.source == plan.source
                && self.destination == plan.destination
                && self.intent == plan.intent,
            "没有匹配的迁移预约"
        );
        fs::remove_file(&self.intent).context("无法取消迁移预约")
    }
}

fn plain_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && !is_reparse_point(&meta))
}

fn is_reparse_point(meta: &fs::Metadata) -> bool {
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
}

fn read_small_file(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    if !plain_file(path) {
        return None;
    }
    let mut value = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(256 * 1024)
        .read_to_end(&mut value)
        .ok()?;
    Some(value)
}

fn manual_identity(source: &Path, destination: &Path) -> Result<(PathBuf, PathBuf)> {
    fn named_directory(path: &Path) -> Result<PathBuf> {
        // Canonicalize the parent, not the leaf: the target is allowed not to
        // exist, and removing an already-migrated portable tree must not
        // accidentally switch a completed setup back into portable mode.
        let parent = fs::canonicalize(path.parent().context("缺少数据目录的父目录")?)?;
        Ok(parent.join(path.file_name().context("缺少数据目录名称")?))
    }
    Ok((named_directory(source)?, named_directory(destination)?))
}

fn manual_intent_matches(marker: &Path, source: &Path, destination: &Path) -> bool {
    let Ok(expected) = manual_identity(source, destination) else {
        return false;
    };
    read_small_file(marker)
        .and_then(|bytes| serde_json::from_slice::<(PathBuf, PathBuf)>(&bytes).ok())
        .is_some_and(|record| record == expected)
}

fn portable_record_matches(source: &Path, destination: &Path) -> bool {
    fs::symlink_metadata(destination).is_ok_and(|meta| meta.is_dir() && !is_reparse_point(&meta))
        && read_small_file(&destination.join(LEGACY_VERSIONS))
            .and_then(|bytes| serde_json::from_slice::<PathBuf>(&bytes).ok())
            .is_some_and(|versions| versions == source.join("versions"))
}

fn safe_manual_paths(source: &Path, destination: &Path) -> Result<()> {
    let opened_source = fs::symlink_metadata(source)?;
    anyhow::ensure!(
        opened_source.is_dir() && !is_reparse_point(&opened_source) && has_legacy_data(source),
        "未找到可迁移的便携数据"
    );
    let (canonical_source, candidate) = manual_identity(source, destination)?;
    fn path_begins_with_case_insensitive(path: &Path, prefix: &Path) -> bool {
        let mut path = path.components();
        prefix.components().all(|part| {
            path.next()
                .is_some_and(|check| check.as_os_str().eq_ignore_ascii_case(part.as_os_str()))
        })
    }
    anyhow::ensure!(
        !path_begins_with_case_insensitive(&candidate, &canonical_source)
            && !path_begins_with_case_insensitive(&canonical_source, &candidate),
        "原位置与目标相同或互相包含"
    );
    match fs::symlink_metadata(destination) {
        Ok(meta) => {
            anyhow::ensure!(
                meta.is_dir() && !is_reparse_point(&meta),
                "目标目录不是普通目录"
            );
            anyhow::ensure!(
                fs::read_dir(destination)?.next().is_none(),
                "目标目录已有文件；手动迁移不会使用或覆盖现有数据"
            );
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("无法验证迁移目标"),
    }
    Ok(())
}

fn migrate(
    legacy: &Path,
    standard: &Path,
    use_existing: bool,
    progress: impl FnMut(MigrationProgress),
) -> Result<()> {
    migrate_impl(legacy, standard, use_existing, false, progress)
}

fn migrate_impl(
    legacy: &Path,
    standard: &Path,
    use_existing: bool,
    strict_target: bool,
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
    if strict_target {
        // Long copies leave time for another process to initialize the target.
        // The manual path must not merge into such a destination.
        safe_manual_paths(legacy, standard)?;
    }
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
    let metadata = fs::symlink_metadata(source)?;
    if is_reparse_point(&metadata) {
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
    fn manual_plan_rejects_nested_and_initialized_destinations() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("portable");
        fs::create_dir_all(source.join("versions/instance")).unwrap();
        let valid = temporary.path().join("user");
        assert!(safe_manual_paths(&source, &valid).is_ok());
        assert!(safe_manual_paths(&source, &source.join("user")).is_err());
        fs::create_dir(&valid).unwrap();
        assert!(safe_manual_paths(&source, &valid).is_ok());
        fs::write(valid.join("existing.txt"), b"unchanged").unwrap();
        assert!(safe_manual_paths(&source, &valid).is_err());
        assert_eq!(fs::read(valid.join("existing.txt")).unwrap(), b"unchanged");
    }

    #[test]
    fn manual_marker_does_not_accept_a_different_destination() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("portable");
        let destination = temporary.path().join("user");
        let marker = temporary.path().join(MANUAL_MIGRATION);
        fs::create_dir(&source).unwrap();
        fs::write(
            &marker,
            serde_json::to_vec(&manual_identity(&source, &destination).unwrap()).unwrap(),
        )
        .unwrap();
        assert!(manual_intent_matches(&marker, &source, &destination));
        assert!(!manual_intent_matches(
            &marker,
            &source,
            &temporary.path().join("other")
        ));
        assert!(!portable_record_matches(&source, &destination));
    }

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
