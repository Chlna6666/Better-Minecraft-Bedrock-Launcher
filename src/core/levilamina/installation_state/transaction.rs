//! Stage all assets before publishing a single installation record.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::{
    InstallLock, InstallSnapshot, LegacyMetadata, LOCK_FILE_NAME, LockedPackage, is_loader_component, lock_workspace,
    read_snapshot, read_lock, safe_locked_path, validated_preloader_version, preloader_descriptor,
    disabled_manifest_path, physical_path,
};
use crate::core::levilamina::archive::{
    AssetReader, is_link, is_preserved, plan_mcmod, plan_uncompressed, plan_zip,
};
use crate::core::levilamina::install::{DownloadedAsset, PRELOADER_PACKAGE};
use crate::core::levilamina::lip::{AssetKind, AssetPlacement, PackageId, PlacementKind, legacy_role};
use crate::core::levilamina::planner::{ResolvedPackage, edge_matches};

type Owner = (String, String);

fn owner(id: &str, variant: &str) -> Owner {
    (id.to_ascii_lowercase(), variant.to_owned())
}

fn key(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

fn ownership(lock: &InstallLock) -> Result<BTreeMap<String, Owner>, String> {
    let mut owners = BTreeMap::new();
    let mut identities = BTreeSet::new();
    for package in &lock.packages {
        let id = owner(&package.package_id, &package.variant);
        if !identities.insert(id.clone()) {
            return Err(format!("Lip 安装记录存在重复包身份: {}", package.package_id));
        }
        for relative in &package.disabled_manifests {
            if !package.files.contains(relative) {
                return Err("Lip 禁用状态缺少对应登记清单".to_string());
            }
            let physical = disabled_manifest_path(relative)?;
            check_owner(&owners, &physical, &id)?;
            if owners.insert(key(&physical), id.clone()).is_some() {
                return Err(format!("Lip 禁用清单所有权冲突: {physical}"));
            }
        }
        for path in &package.files {
            check_owner(&owners, path, &id)?;
            let path = key(path);
            if owners.insert(path.clone(), id.clone()).is_some() {
                return Err(format!("Lip 安装记录存在重复文件路径: {path}"));
            }
        }
    }
    Ok(owners)
}

fn check_owner(owners: &BTreeMap<String, Owner>, path: &str, id: &Owner) -> Result<(), String> {
    let path = key(path);
    if owners.get(&path).is_some_and(|existing| existing != id) {
        return Err(format!("Lip 文件已由其他包拥有: {path}"));
    }
    let mut parent = Path::new(&path).parent();
    while let Some(dir) = parent {
        if owners.contains_key(&dir.to_string_lossy().replace('\\', "/")) {
            return Err(format!("Lip 文件与父路径冲突: {path}"));
        }
        parent = dir.parent();
    }
    let prefix = format!("{path}/");
    if owners.range(prefix.clone()..).next().is_some_and(|(candidate, _)| candidate.starts_with(&prefix)) {
        return Err(format!("Lip 文件与子路径冲突: {path}"));
    }
    Ok(())
}

struct Change {
    relative: String,
    staged: Option<PathBuf>,
}

const TRANSACTION_DIR: &str = ".bmcbl-lip-txn-active";
const CLEANUP_DIR: &str = ".bmcbl-lip-txn-cleanup";
const JOURNAL: &str = "journal.json";
const COMMITTED: &str = "committed";

#[derive(serde::Deserialize, serde::Serialize)]
struct JournalEntry {
    target: String,
    staged: Option<String>,
    had_original: bool,
}

struct Stage {
    path: PathBuf,
    retain: bool,
}

impl Stage {
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.retain {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

struct Transaction {
    temporary: Stage,
    changes: BTreeMap<String, Change>,
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(path)
        .map_err(|error| error.to_string())?;
    file.write_all(bytes).map_err(|error| error.to_string())?;
    file.sync_all().map_err(|error| error.to_string())
}

fn target_path(root: &Path, relative: &str) -> Result<PathBuf, String> {
    if relative == LOCK_FILE_NAME {
        let path = root.join(relative);
        if fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.file_type().is_file() || is_link(&metadata)) {
            return Err("Lip 安装记录不是普通文件".to_string());
        }
        return Ok(path);
    }
    safe_locked_path(root, relative)
}

fn exists_file(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() && !is_link(&metadata) => Ok(true),
        Ok(_) => Err(format!("Lip 目标不是普通文件: {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

fn remove_file(path: &Path) -> Result<(), String> {
    if exists_file(path)? {
        fs::remove_file(path).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn cleanup(root: &Path) -> Result<(), String> {
    let path = root.join(CLEANUP_DIR);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_dir() && !is_link(&metadata) => {
            fs::remove_dir_all(&path).map_err(|error| error.to_string())
        }
        Ok(_) => Err("Lip 清理目录不安全".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

// Move the completed journal out of the recovery namespace before deleting
// any backups. Interrupted recursive cleanup can never cause a second rollback.
fn retire(root: &Path, stage: &Path) -> Result<(), String> {
    cleanup(root)?;
    fs::rename(stage, root.join(CLEANUP_DIR)).map_err(|error| error.to_string())?;
    cleanup(root)
}

fn mark_completed(stage: &Path, marker: &[u8]) -> Result<(), String> {
    let temporary = stage.join("committed.tmp");
    remove_file(&temporary)?;
    write_synced(&temporary, marker)?;
    fs::rename(&temporary, stage.join(COMMITTED)).map_err(|error| error.to_string())
}

pub(super) fn is_pending(root: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(root.join(TRANSACTION_DIR)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

/// Only explicit install/uninstall operations call recovery. No directory scan.
pub(super) fn recover(root: &Path) -> Result<(), String> {
    cleanup(root)?;
    let stage = root.join(TRANSACTION_DIR);
    match fs::symlink_metadata(&stage) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
        Ok(metadata) if !metadata.file_type().is_dir() || is_link(&metadata) => return Err("Lip 暂存目录不安全".to_string()),
        Ok(_) => {}
    }
    if exists_file(&stage.join(COMMITTED))? {
        let marker = fs::read(stage.join(COMMITTED)).map_err(|error| error.to_string())?;
        if marker != b"committed" && marker != b"rolled-back" {
            return Err("Lip 提交标记损坏".to_string());
        }
        return retire(root, &stage);
    }
    let journal_path = stage.join(JOURNAL);
    if !exists_file(&journal_path)? {
        // No published journal means no game file has been changed.
        return retire(root, &stage);
    }
    let entries: Vec<JournalEntry> = serde_json::from_slice(
        &fs::read(&journal_path).map_err(|error| error.to_string())?,
    ).map_err(|error| format!("Lip 恢复记录损坏: {error}"))?;
    for (index, entry) in entries.iter().enumerate().rev() {
        let target = target_path(root, &entry.target)?;
        let backup = super::super::archive::safe_destination(&stage, &PathBuf::from(format!("backup/{index}")))?;
        if exists_file(&backup)? {
            remove_file(&target)?;
            fs::rename(&backup, &target).map_err(|error| format!("恢复 {} 失败: {error}", target.display()))?;
        } else if !entry.had_original && let Some(staged) = &entry.staged {
            let staged = super::super::archive::safe_destination(&stage, Path::new(staged))?;
            if !exists_file(&staged)? {
                remove_file(&target)?;
            }
        }
    }
    // The rollback is idempotent. Mark completion before removing backups.
    mark_completed(&stage, b"rolled-back")?;
    retire(root, &stage)
}

impl Transaction {
    fn new(root: &Path) -> Result<Self, String> {
        let path = root.join(TRANSACTION_DIR);
        fs::create_dir(&path).map_err(|error| format!("创建 Lip 暂存目录失败: {error}"))?;
        Ok(Self { temporary: Stage { path, retain: false }, changes: BTreeMap::new() })
    }

    fn set(&mut self, relative: String, staged: Option<PathBuf>) {
        self.changes.insert(key(&relative), Change { relative, staged });
    }

    fn commit(mut self, root: &Path, lock: &InstallLock, expected_preloader: Option<&str>) -> Result<(), String> {
        // Validate the final lock, including newly introduced aliases, before
        // publishing any journal or touching live files.
        ownership(lock)?;
        let stage = self.temporary.path().to_path_buf();
        let backup_dir = stage.join("backup");
        fs::create_dir(&backup_dir).map_err(|error| error.to_string())?;
        let lock_stage = stage.join("new-lock.json");
        write_synced(&lock_stage, &serde_json::to_vec_pretty(lock).map_err(|error| error.to_string())?)?;
        let mut entries = Vec::with_capacity(self.changes.len() + 1);
        for change in self.changes.values() {
            let target = target_path(root, &change.relative)?;
            let staged = change.staged.as_ref().map(|path| {
                if !exists_file(path)? {
                    return Err(format!("Lip 暂存文件缺失: {}", path.display()));
                }
                // Flush only changed staged files before publishing the journal.
                fs::OpenOptions::new().read(true).write(true).open(path)
                    .and_then(|file| file.sync_all()).map_err(|error| error.to_string())?;
                path.strip_prefix(&stage).map(|relative| relative.to_string_lossy().replace('\\', "/"))
                    .map_err(|error| error.to_string())
            }).transpose()?;
            entries.push(JournalEntry {
                target: change.relative.clone(), staged, had_original: exists_file(&target)?,
            });
        }
        entries.push(JournalEntry {
            target: LOCK_FILE_NAME.to_owned(),
            staged: (!lock.packages.is_empty()).then(|| "new-lock.json".to_owned()),
            had_original: exists_file(&target_path(root, LOCK_FILE_NAME)?)?,
        });
        let journal_tmp = stage.join("journal.tmp");
        write_synced(&journal_tmp, &serde_json::to_vec(&entries).map_err(|error| error.to_string())?)?;
        fs::rename(&journal_tmp, stage.join(JOURNAL)).map_err(|error| error.to_string())?;
        // Once the journal is published, preserve the directory on all failure paths.
        self.temporary.retain = true;
        let result = (|| {
            for (index, entry) in entries.iter().enumerate() {
                if entry.target == LOCK_FILE_NAME
                    && let Some(expected) = expected_preloader
                    && validated_preloader_version(root)?.as_deref() != Some(expected)
                {
                    return Err(format!("PreLoader 安装验证失败: {expected}"));
                }
                let target = target_path(root, &entry.target)?;
                if exists_file(&target)? != entry.had_original {
                    return Err(format!("Lip 文件状态已变化: {}", target.display()));
                }
                if entry.had_original {
                    fs::rename(&target, backup_dir.join(index.to_string()))
                        .map_err(|error| format!("备份 {} 失败: {error}", target.display()))?;
                }
                if let Some(staged) = &entry.staged {
                    let staged = super::super::archive::safe_destination(&stage, Path::new(staged))?;
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
                    }
                    fs::rename(&staged, &target)
                        .map_err(|error| format!("提交 {} 失败: {error}", target.display()))?;
                }
            }
            mark_completed(&stage, b"committed")?;
            Ok::<(), String>(())
        })();
        if let Err(error) = result {
            // A failed marker write must not be mistaken for a completed commit.
            let marker = stage.join(COMMITTED);
            if let Err(cleanup) = remove_file(&marker) {
                return Err(format!("{error}; 无法清理 Lip 提交标记: {cleanup}"));
            }
            return match recover(root) {
                Ok(()) => Err(error),
                Err(rollback) => Err(format!("{error}; Lip 回滚失败: {rollback}; 恢复记录保留于 {}", stage.display())),
            };
        }
        if let Err(error) = retire(root, &stage) {
            tracing::warn!(%error, "Lip 安装已提交，暂存文件将在下次操作清理");
        }
        Ok(())
    }
}

/// Transfer a proven legacy role's ownership to the selected counterpart.
/// Never merge genuine format-4 variants or invalidate retained dependencies.
fn migrate_role(
    lock: &mut InstallLock,
    owners: &mut BTreeMap<String, Owner>,
    candidate: &ResolvedPackage,
    planned_dependencies: &std::collections::HashSet<PackageId>,
) -> Result<(), String> {
    if candidate.id.variant != candidate.variant.label {
        return Ok(());
    }
    let id = owner(&candidate.id.path, &candidate.id.variant);
    if lock.packages.iter().any(|record| owner(&record.package_id, &record.variant) == id) {
        return Ok(());
    }
    let mut matches = lock.packages.iter().enumerate().filter(|(_, record)| {
        record.package_id.eq_ignore_ascii_case(&candidate.id.path)
            && record.manifest_label.as_deref() == Some(record.variant.as_str())
            && match (record.manifest_format, candidate.manifest.format_version) {
                (Some(3), 4) => legacy_role(&record.variant) == Some(candidate.id.variant.as_str()),
                (Some(4), 3) => legacy_role(&candidate.id.variant) == Some(record.variant.as_str()),
                _ => false,
            }
    });
    let Some((index, previous)) = matches.next() else {
        return Ok(());
    };
    if matches.next().is_some() {
        return Err(format!("Lip 旧变体身份不唯一: {}", candidate.id.display()));
    }
    let previous_id = PackageId {
        path: previous.package_id.clone(),
        variant: previous.variant.clone(),
    };
    if planned_dependencies.contains(&previous_id) {
        return Err(format!("Lip 安装计划仍依赖旧变体: {}", previous_id.display()));
    }
    for (other_index, record) in lock.packages.iter().enumerate() {
        if other_index == index {
            continue;
        }
        let Some(deps) = &record.dependencies else {
            return Err(format!("无法验证 {} 对旧变体的依赖", record.package_id));
        };
        for (raw, range) in deps {
            let dependency = PackageId::parse(raw)?;
            if edge_matches(&dependency, record.manifest_format == Some(3), &previous_id, previous.manifest_format.unwrap_or(0))
                && !(edge_matches(&dependency, record.manifest_format == Some(3), &candidate.id, candidate.manifest.format_version)
                    && crate::core::levilamina::lip::version_matches(&candidate.manifest.version, range))
            {
                return Err(format!("{} 仍依赖旧变体 {}", record.package_id, previous_id.display()));
            }
        }
    }
    let previous = &mut lock.packages[index];
    for path in &previous.files {
        owners.insert(key(path), id.clone());
        if previous.disabled_manifests.contains(path) {
            owners.insert(key(&disabled_manifest_path(path)?), id.clone());
        }
    }
    previous.variant.clone_from(&candidate.id.variant);
    Ok(())
}

pub(in crate::core::levilamina) fn install_packages(
    root: &Path,
    downloaded: Vec<(ResolvedPackage, Vec<DownloadedAsset>)>,
    expected: &InstallSnapshot,
    legacy: Vec<LegacyMetadata>,
    expected_preloader: Option<&str>,
    operation_id: Option<&str>,
) -> Result<(), String> {
    let _guard = lock_workspace(root)?;
    recover(root)?;
    let current = read_snapshot(root)?;
    if &current != expected {
        return Err("Lip 安装状态已变化，请重新安装".to_string());
    }
    if downloaded.is_empty() && legacy.is_empty() {
        return Ok(());
    }
    let mut lock = current.lock;
    for metadata in legacy {
        if let Some(package) = lock.packages.iter_mut().find(|package| {
            package.package_id.eq_ignore_ascii_case(&metadata.id.path)
                && package.variant == metadata.id.variant
                && package.version == metadata.version
        }) {
            if package.dependencies.is_none() {
                package.dependencies = Some(metadata.dependencies);
            }
            if package.manifest_format.is_none() {
                package.manifest_format = Some(metadata.manifest_format);
                package.manifest_label = Some(metadata.manifest_label);
            }
            if package.preserve.is_empty() {
                package.preserve = metadata.preserve;
            }
        }
    }
    let mut owners = ownership(&lock)?;
    let planned_dependencies = downloaded.iter().flat_map(|(package, _)| {
        package.dependencies.iter().cloned()
    }).collect::<std::collections::HashSet<_>>();
    let mut transaction = Transaction::new(root)?;
    let mut changed_dirs = BTreeSet::new();
    for (index, (package, assets)) in downloaded.into_iter().enumerate() {
        if operation_id.is_some_and(crate::tasks::task_manager::is_cancelled) {
            return Err("Lip 安装已取消".to_string());
        }
        let stage = transaction.temporary.path().join(format!("package-{index}"));
        fs::create_dir(&stage).map_err(|error| error.to_string())?;
        let id = owner(&package.id.path, &package.id.variant);
        migrate_role(&mut lock, &mut owners, &package, &planned_dependencies)?;
        let preserve = &package.variant.preserve_files;
        let mut assets = assets;
        if package.id.path.eq_ignore_ascii_case(PRELOADER_PACKAGE) {
            let metadata = serde_json::json!({
                "name": "PreLoader", "entry": "PreLoader.dll",
                "type": "preloader-bootstrap", "version": package.manifest.version,
            });
            let source = transaction.temporary.path().join(format!("bootstrap-{index}.json"));
            fs::write(&source, serde_json::to_vec_pretty(&metadata).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
            assets.push(DownloadedAsset {
                archive_path: source,
                strip_root: false,
                kind: AssetKind::Uncompressed,
                placements: vec![AssetPlacement {
                    kind: PlacementKind::File,
                    src: String::new(),
                    destination: "mods/PreLoader/bloader.json".to_owned(),
                }],
            });
        }
        // Resolve final destinations across all assets before opening entry
        // data. Later assets override earlier assets, even across archives.
        let mut paths = BTreeMap::new();
        for (asset_index, asset) in assets.iter().enumerate() {
            let entries = match asset.kind {
                AssetKind::Uncompressed => plan_uncompressed(&asset.placements)?
                    .into_iter().map(|path| (0, path)).collect(),
                AssetKind::Mcmod => plan_mcmod(&asset.archive_path)?.into_entries(),
                _ => plan_zip(&asset.archive_path, &asset.placements, asset.strip_root, package.manifest.format_version == 4)?.into_entries(),
            };
            for (entry_index, relative) in entries {
                let relative = relative.to_string_lossy().replace('\\', "/");
                safe_locked_path(root, &relative)?;
                let path_key = key(&relative);
                if let Some((_, _, old)) = paths.insert(path_key, (asset_index, entry_index, relative.clone()))
                    && old != relative
                {
                    return Err(format!("Lip 资产存在大小写路径冲突: {relative}"));
                }
            }
        }
        if package.id.path.eq_ignore_ascii_case(PRELOADER_PACKAGE)
            && !paths.contains_key("mods/preloader/preloader.dll")
        {
            return Err("PreLoader 资产缺少引导 DLL".to_string());
        }
        if !package.variant.scripts.pre_install.is_empty()
            || !package.variant.scripts.install.is_empty()
            || !package.variant.scripts.post_install.is_empty()
        {
            tracing::warn!(package = %package.id.display(), "忽略 Lip 生命周期脚本");
        }
        let mut retained = BTreeSet::new();
        let mut identities = BTreeMap::new();
        let mut previous = BTreeMap::new();
        let mut previous_preserve = Vec::new();
        let mut disabled_manifests = BTreeSet::new();
        let mut explicit = package.explicit;
        lock.packages.retain(|old| {
            if owner(&old.package_id, &old.variant) == id {
                previous.extend(old.files.iter().map(|path| (key(path), path.clone())));
                previous_preserve.extend(old.preserve.iter().cloned());
                disabled_manifests.extend(old.disabled_manifests.iter().cloned());
                explicit |= old.explicit;
                false
            } else {
                true
            }
        });
        for (path_key, path) in &previous {
            let physical = physical_path(path, &disabled_manifests)?;
            let target = safe_locked_path(root, &physical)?;
            if paths.contains_key(path_key) || !target.exists() {
                continue;
            }
            // Files protected by the old manifest remain on disk but are no
            // longer claimed if the new manifest no longer provides them.
            if !is_preserved(Path::new(path), &previous_preserve)
                && !is_preserved(Path::new(path), preserve)
            {
                transaction.set(physical, None);
            }
        }
        let mut adopted = 0_u64;
        let mut unchanged = 0_u64;
        let mut by_asset = vec![Vec::new(); assets.len()];
        for (path_key, (asset_index, entry_index, source)) in paths {
            by_asset[asset_index].push((entry_index, path_key, source));
        }
        for (asset, mut entries) in assets.into_iter().zip(by_asset) {
            if entries.is_empty() {
                continue;
            }
            entries.sort_unstable_by_key(|(index, _, _)| *index);
            let mut reader = AssetReader::open(&asset.archive_path, asset.kind != AssetKind::Uncompressed)?;
            struct Target {
                path_key: String,
                path: String,
                source: String,
                destination: PathBuf,
                existing: bool,
                owned: bool,
            }
            // Reuse these vectors for each entry rather than allocating
            // comparison and write plans for every file in the archive.
            let mut targets = Vec::<Target>::new();
            let mut matches = Vec::new();
            for group in entries.chunk_by(|left, right| left.0 == right.0) {
                targets.clear();
                for (_, path_key, source) in group {
                    if operation_id.is_some_and(crate::tasks::task_manager::is_cancelled) {
                        return Err("Lip 安装已取消".to_string());
                    }
                    let path = previous.get(path_key).cloned().unwrap_or_else(|| source.clone());
                    check_owner(&owners, &path, &id)?;
                    let physical = physical_path(&path, &disabled_manifests)?;
                    check_owner(&owners, &physical, &id)?;
                    let destination = safe_locked_path(root, &physical)?;
                    if physical != path && exists_file(&safe_locked_path(root, &path)?)? {
                        return Err("Mod 启用和禁用清单同时存在，拒绝覆盖".to_string());
                    }
                    let existing = exists_file(&destination)?;
                    let owned = owners.get(path_key) == Some(&id);
                    if existing && is_preserved(Path::new(&path), preserve) {
                        if owned {
                            retained.insert(path);
                        }
                        continue;
                    }
                    targets.push(Target {
                        path_key: path_key.clone(),
                        path,
                        source: source.clone(),
                        destination,
                        existing,
                        owned,
                    });
                }
                if targets.is_empty() {
                    continue;
                }
                let entry_index = group[0].0;
                matches.clear();
                let mut compared_identity = if targets.len() == 1 {
                    let target = &targets[0];
                    if target.existing {
                        let identity = reader.matches_identified(entry_index, &target.destination)?;
                        matches.push(identity.is_some());
                        identity
                    } else {
                        None
                    }
                } else {
                    let existing = targets.iter().filter(|target| target.existing)
                        .map(|target| target.destination.as_path()).collect::<Vec<_>>();
                    reader.matches_many(entry_index, &existing, &mut matches)?
                };
                let mut compared = matches.iter().copied();
                let mut first_staged: Option<PathBuf> = None;
                for target in targets.drain(..) {
                    // Earlier destinations in this same fan-out group may
                    // have acquired ownership since the comparison plan.
                    check_owner(&owners, &target.path, &id)?;
                    if operation_id.is_some_and(crate::tasks::task_manager::is_cancelled) {
                        return Err("Lip 安装已取消".to_string());
                    }
                    if target.existing {
                        if compared.next().ok_or("Lip 资产比较结果缺失")? {
                            if target.owned {
                                unchanged += 1;
                            } else {
                                adopted += 1;
                                owners.insert(target.path_key, id.clone());
                            }
                            if !is_preserved(Path::new(&target.path), preserve) {
                                let identity = compared_identity.as_ref().ok_or("Lip 比较缺少内容摘要")?;
                                identities.insert(target.path.clone(), identity.clone());
                            }
                            retained.insert(target.path);
                            continue;
                        }
                        if !target.owned {
                            let recognized_bootstrap = package.id.path.eq_ignore_ascii_case(PRELOADER_PACKAGE)
                                && target.path_key == "mods/preloader/bloader.json"
                                && preloader_descriptor(&target.destination)?.is_some_and(|value| {
                                    value.get("version").and_then(serde_json::Value::as_str)
                                        == Some(package.manifest.version.as_str())
                                });
                            if !recognized_bootstrap {
                                return Err(format!("Lip 拒绝覆盖内容不同的未登记文件: {}", target.path));
                            }
                        }
                    }
                    let staged = safe_locked_path(&stage, &target.source)?;
                    if let Some(first) = &first_staged {
                        if let Some(parent) = staged.parent() {
                            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
                        }
                        // Independent files: never hard-link two final game
                        // destinations together. Reuse the decoded bytes only.
                        fs::copy(first, &staged).map_err(|error| error.to_string())?;
                    } else {
                        let identity = reader.stage(entry_index, &staged)?;
                        if compared_identity.as_ref().is_some_and(|previous| previous != &identity) {
                            return Err("Lip 资产在比较和暂存期间发生变化".to_string());
                        }
                        compared_identity = Some(identity);
                        first_staged = Some(staged.clone());
                    }
                    owners.insert(target.path_key, id.clone());
                    transaction.set(physical_path(&target.path, &disabled_manifests)?, Some(staged));
                    if !is_preserved(Path::new(&target.path), preserve) {
                        let identity = compared_identity.as_ref().ok_or("Lip 暂存缺少内容摘要")?;
                        identities.insert(target.path.clone(), identity.clone());
                    }
                    retained.insert(target.path);
                }
            }
        }
        if package.id.path.eq_ignore_ascii_case(PRELOADER_PACKAGE) {
            let legacy = "mods/PreLoader/manifest.json";
            let target = safe_locked_path(root, legacy)?;
            if exists_file(&target)? {
                check_owner(&owners, legacy, &id)?;
                if preloader_descriptor(&target)?.is_none() {
                    return Err("PreLoader 目录包含无法认领的旧 manifest.json".to_string());
                }
                // The DLL and new descriptor have passed the normal ownership
                // checks. Retire the recognized old descriptor in the journal.
                transaction.set(legacy.to_owned(), None);
                retained.remove(legacy);
                identities.remove(legacy);
            }
        }
        disabled_manifests.retain(|path| retained.contains(path));
        for path in previous.values().chain(retained.iter()) {
            if let Some(directory) = mod_directory_for_file(root, path) {
                changed_dirs.insert(directory);
            }
        }
        tracing::debug!(package = %package.id.display(), adopted, unchanged, "Lip 文件增量计划");
        lock.packages.push(LockedPackage {
            package_id: package.id.path,
            variant: package.id.variant,
            version: package.manifest.version,
            explicit,
            files: retained.into_iter().collect(),
            preserve: preserve.clone(),
            dependencies: Some(package.variant.dependencies.clone()),
            manifest_format: Some(package.manifest.format_version),
            manifest_label: Some(package.variant.label.clone()),
            source_commit: package.manifest.source_commit,
            identities,
            disabled_manifests,
        });
    }
    lock.format_version = 1;
    lock.canonicalize();
    if operation_id.is_some_and(crate::tasks::task_manager::is_cancelled) {
        return Err("Lip 安装已取消".to_string());
    }
    if transaction.changes.is_empty() && lock == expected.lock {
        if let Some(expected) = expected_preloader
            && validated_preloader_version(root)?.as_deref() != Some(expected)
        {
            return Err(format!("PreLoader 安装验证失败: {expected}"));
        }
        return Ok(());
    }
    transaction.commit(root, &lock, expected_preloader)?;
    crate::core::minecraft::assets::notify_paths_changed(changed_dirs.into_iter().collect());
    Ok(())
}

/// Refuse direct removal of a dependency-only package or any package still
/// referenced by retained records. Unknown historical constraints fail closed.
fn validate_package_removal(lock: &InstallLock, id: &PackageId) -> Result<usize, String> {
    validate_removal(lock, id, &BTreeSet::new())
}

fn validate_removal(lock: &InstallLock, id: &PackageId, removing: &BTreeSet<Owner>) -> Result<usize, String> {
    if is_loader_component(&id.path) {
        return Err("加载器组件只能通过 LeviLamina 管理入口卸载".to_string());
    }
    let identity = owner(&id.path, &id.variant);
    let mut matches = lock.packages.iter().enumerate()
        .filter(|(_, package)| owner(&package.package_id, &package.variant) == identity);
    let Some((index, package)) = matches.next() else {
        return Err(format!("未登记的 Lip 包: {}", id.display()));
    };
    if matches.next().is_some() {
        return Err(format!("Lip 包身份重复: {}", id.display()));
    }
    if !package.explicit {
        return Err(format!("{} 是自动安装的依赖，不能单独卸载", id.display()));
    }
    for (other_index, other) in lock.packages.iter().enumerate() {
        if other_index == index || removing.contains(&owner(&other.package_id, &other.variant)) {
            continue;
        }
        let Some(dependencies) = &other.dependencies else {
            return Err(format!("无法验证历史包 {} 的依赖，请先补全安装记录", other.package_id));
        };
        for raw in dependencies.keys() {
            let dependency = PackageId::parse(raw)?;
            if dependency == *id
                || (dependency.path.eq_ignore_ascii_case(&id.path)
                    && (legacy_role(&dependency.variant) == Some(id.variant.as_str())
                        || legacy_role(&id.variant) == Some(dependency.variant.as_str())))
            {
                return Err(format!("已安装包 {} 仍依赖 {}", other.package_id, id.display()));
            }
        }
    }
    Ok(index)
}

pub(super) fn uninstall_package(root: &Path, id: &PackageId) -> Result<(), String> {
    if !root.is_dir() {
        return Err("游戏目录不存在".to_string());
    }
    let _guard = lock_workspace(root)?;
    recover(root)?;
    let mut lock = read_lock(root)?;
    let owners = ownership(&lock)?;
    let index = validate_package_removal(&lock, id)?;
    remove_packages(root, &mut lock, &owners, &[index], None).map(|_| ())
}

fn mod_directory_for_file(root: &Path, relative: &str) -> Option<PathBuf> {
    let mut parts = relative.split('/');
    let first = parts.next()?;
    if first.eq_ignore_ascii_case("mods") {
        let name = parts.next()?;
        parts.next()?;
        Some(root.join(first).join(name))
    } else if first.eq_ignore_ascii_case("BLoader") {
        let second = parts.next()?;
        if !second.eq_ignore_ascii_case("mods") {
            return None;
        }
        let name = parts.next()?;
        parts.next()?;
        Some(root.join(first).join(second).join(name))
    } else {
        None
    }
}

fn remove_packages(
    root: &Path,
    lock: &mut InstallLock,
    owners: &BTreeMap<String, Owner>,
    indices: &[usize],
    task_id: Option<&str>,
) -> Result<usize, String> {
    let mut transaction = Transaction::new(root)?;
    let mut changed_dirs = BTreeSet::new();
    let mut indices = indices.to_vec();
    indices.sort_unstable();
    indices.dedup();
    for &index in indices.iter().rev() {
        let package = lock.packages.remove(index);
        let identity = owner(&package.package_id, &package.variant);
        for path in package.files {
            if task_id.is_some_and(crate::tasks::task_manager::is_cancelled) {
                return Err("Mod 卸载已取消".to_string());
            }
            check_owner(owners, &path, &identity)?;
            let physical = physical_path(&path, &package.disabled_manifests)?;
            let target = safe_locked_path(root, &physical)?;
            // A disabled manifest has been renamed by the management UI.
            // Its bytes are not independently identified by the old lock.
            if physical == path
                && target.file_name().is_some_and(|name| name == "manifest.json" || name == "bloader.json")
                && !exists_file(&target)?
            {
                let name = target.file_name().ok_or("无效清单路径")?.to_string_lossy();
                if target.with_file_name(format!(".{name}")).exists() {
                    return Err("请先启用 Mod，再通过安装记录卸载".to_string());
                }
            }
            if !is_preserved(Path::new(&path), &package.preserve) && exists_file(&target)? {
                transaction.set(physical, None);
                if let Some(directory) = mod_directory_for_file(root, &path) {
                    changed_dirs.insert(directory);
                }
            }
        }
    }
    if task_id.is_some_and(crate::tasks::task_manager::is_cancelled) {
        return Err("Mod 卸载已取消".to_string());
    }
    transaction.commit(root, lock, None)?;
    crate::core::minecraft::assets::notify_paths_changed(changed_dirs.into_iter().collect());
    Ok(indices.len())
}

/// Toggle a registered manifest and publish its physical-name mapping in
/// the same journal. For unmanaged Mods return the held workspace guard.
pub(crate) fn set_registered_mod_enabled(
    root: &Path,
    enabled_path: &Path,
    disabled_path: &Path,
    enabled: bool,
    task_id: &str,
) -> Result<ModRemoval, String> {
    let guard = lock_workspace(root)?;
    recover(root)?;
    let mut lock = read_lock(root)?;
    let owners = ownership(&lock)?;
    let relative = enabled_path.strip_prefix(root).map_err(|_| "Mod 不属于当前实例")?
        .to_string_lossy().replace('\\', "/");
    let Some(identity) = owners.get(&key(&relative)) else {
        let disabled = disabled_path.strip_prefix(root).map_err(|_| "Mod 不属于当前实例")?
            .to_string_lossy().replace('\\', "/");
        if owners.contains_key(&key(&disabled)) {
            return Err("禁用清单由另一个登记包拥有".to_string());
        }
        return Ok(ModRemoval::Unregistered(guard));
    };
    let package = lock.packages.iter_mut().find(|record| owner(&record.package_id, &record.variant) == *identity)
        .ok_or("Lip 清单所有权缺少包记录")?;
    if is_loader_component(&package.package_id) {
        return Err("不能独立禁用 LeviLamina 核心组件".to_string());
    }
    let canonical = package.files.iter().find(|path| key(path) == key(&relative))
        .cloned().ok_or("Lip 清单未登记")?;
    let disabled = disabled_manifest_path(&canonical)?;
    let normal_path = safe_locked_path(root, &canonical)?;
    let inactive_path = safe_locked_path(root, &disabled)?;
    check_owner(&owners, &disabled, identity)?;
    let normal = exists_file(&normal_path)?;
    let inactive = exists_file(&inactive_path)?;
    if normal == inactive {
        return Err("Mod 清单缺失或启停清单同时存在".to_string());
    }
    // Do not silently adopt an old manually renamed file as a newly
    // registered disabled manifest. Re-enabling it restores its known path.
    if !normal && !package.disabled_manifests.contains(&canonical) && !enabled {
        return Err("历史禁用清单需要先恢复启用状态".to_string());
    }
    let already = normal == enabled;
    let recorded = package.disabled_manifests.contains(&canonical);
    if already && recorded == !enabled {
        return Ok(ModRemoval::Registered(0));
    }
    let mut transaction = Transaction::new(root)?;
    if !already {
        let (from, to, source) = if enabled {
            (&disabled, &canonical, &inactive_path)
        } else {
            (&canonical, &disabled, &normal_path)
        };
        let staged = transaction.temporary.path().join("manifest");
        fs::copy(source, &staged).map_err(|error| error.to_string())?;
        transaction.set(from.clone(), None);
        transaction.set(to.clone(), Some(staged));
    }
    if enabled {
        package.disabled_manifests.remove(&canonical);
    } else {
        package.disabled_manifests.insert(canonical);
    }
    if crate::tasks::task_manager::is_cancelled(task_id) {
        return Err("Mod 状态操作已取消".to_string());
    }
    transaction.commit(root, &lock, None)?;
    Ok(ModRemoval::Registered(1))
}

/// The unmanaged path retains the instance guard until its ordinary
/// directory deletion finishes, preventing an installer from claiming it
/// between classification and removal.
pub(crate) enum ModRemoval {
    Unregistered(fs::File),
    Registered(usize),
}

pub(crate) fn remove_registered_mods(
    root: &Path,
    directories: &[PathBuf],
    task_id: &str,
) -> Result<ModRemoval, String> {
    let guard = lock_workspace(root)?;
    recover(root)?;
    let mut lock = read_lock(root)?;
    let owners = ownership(&lock)?;
    let mut removing = BTreeSet::new();
    let mut unmanaged = false;
    for directory in directories {
        let relative = directory.strip_prefix(root).map_err(|_| "Mod 路径不属于当前实例")?;
        let prefix = key(&relative.to_string_lossy());
        if ["mods/levilamina", "mods/preloader"].contains(&prefix.as_str()) {
            return Err("加载器组件只能通过 LeviLamina 管理入口卸载".to_string());
        }
        // Verify the entire directory path, not merely the display name.
        let _ = safe_locked_path(root, &relative.to_string_lossy().replace('\\', "/"))?;
        let prefix = format!("{prefix}/");
        let identities = owners.range(prefix.clone()..)
            .take_while(|(path, _)| path.starts_with(&prefix))
            .map(|(_, owner)| owner.clone()).collect::<BTreeSet<_>>();
        match identities.len() {
            0 => unmanaged = true,
            1 => removing.extend(identities),
            _ => return Err("该 Mod 目录包含多个登记包，不能按目录推断卸载身份".to_string()),
        }
    }
    if removing.is_empty() {
        return Ok(ModRemoval::Unregistered(guard));
    }
    if unmanaged {
        return Err("请分别卸载已登记和手动安装的 Mod，以保证事务一致性".to_string());
    }
    let mut indices = Vec::with_capacity(removing.len());
    for (path, variant) in &removing {
        indices.push(validate_removal(&lock, &PackageId {
            path: path.clone(),
            variant: variant.clone(),
        }, &removing)?);
    }
    let count = remove_packages(root, &mut lock, &owners, &indices, Some(task_id))?;
    Ok(ModRemoval::Registered(count))
}

fn validate_loader_removal(lock: &InstallLock) -> Result<(), String> {
    for package in &lock.packages {
        if is_loader_component(&package.package_id) {
            continue;
        }
        let Some(dependencies) = &package.dependencies else {
            return Err(format!("无法验证历史包 {} 的依赖，请先补全安装记录", package.package_id));
        };
        if dependencies.keys().any(|id| {
            is_loader_component(id.split('#').next().unwrap_or(id))
        }) {
            return Err(format!("已安装包 {} 仍依赖 LeviLamina 组件", package.package_id));
        }
    }
    Ok(())
}

pub(super) fn uninstall(root: &Path) -> Result<(), String> {
    if !root.exists() {
        return Ok(());
    }
    let _guard = lock_workspace(root)?;
    recover(root)?;
    let mut lock = read_lock(root)?;
    ownership(&lock)?;
    if !lock.packages.iter().any(|package| is_loader_component(&package.package_id)) {
        if super::inspect_installation_sync(root)?.loader_version.is_some()
            || super::validated_preloader_version(root)?.is_some()
        {
            return Err("检测到未登记的 LeviLamina 安装，拒绝自动删除".to_string());
        }
        return Ok(());
    }
    validate_loader_removal(&lock)?;
    let mut transaction = Transaction::new(root)?;
    lock.packages.retain(|package| {
        if !is_loader_component(&package.package_id) {
            return true;
        }
        for path in &package.files {
            if !is_preserved(Path::new(path), &package.preserve) {
                transaction.set(path.clone(), None);
            }
        }
        false
    });
    transaction.commit(root, &lock, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ownership_rejects_case_and_parent_conflicts() {
        let id = owner("github.com/Test/A", "");
        let owners = BTreeMap::from([("mods/test/a.dll".into(), id.clone())]);
        assert!(check_owner(&owners, "Mods/Test/A.dll", &owner("github.com/Test/B", "")).is_err());
        assert!(check_owner(&owners, "mods/test", &id).is_err());
        assert!(check_owner(&owners, "mods/test/a.dll/child", &id).is_err());
        assert!(check_owner(&owners, "mods/test/b.dll", &id).is_ok());
    }

    #[test]
    fn missing_staged_file_leaves_original_and_lock_unchanged() -> Result<(), String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        fs::write(root.path().join("a.dll"), b"old").map_err(|error| error.to_string())?;
        fs::write(root.path().join(LOCK_FILE_NAME), b"old-lock").map_err(|error| error.to_string())?;
        let mut transaction = Transaction::new(root.path())?;
        let staged = transaction.temporary.path().join("new");
        fs::write(&staged, b"new").map_err(|error| error.to_string())?;
        transaction.set("a.dll".into(), Some(staged));
        transaction.set("z.dll".into(), Some(transaction.temporary.path().join("missing")));
        assert!(transaction.commit(root.path(), &InstallLock::default(), None).is_err());
        assert_eq!(fs::read(root.path().join("a.dll")).map_err(|error| error.to_string())?, b"old");
        assert_eq!(fs::read(root.path().join(LOCK_FILE_NAME)).map_err(|error| error.to_string())?, b"old-lock");
        assert!(!root.path().join("z.dll").exists());
        Ok(())
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn interrupted_commit_recovers_original_files() -> Result<(), String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let stage = root.path().join(TRANSACTION_DIR);
        fs::create_dir_all(stage.join("backup")).map_err(|error| error.to_string())?;
        fs::write(stage.join("backup/0"), b"old").map_err(|error| error.to_string())?;
        fs::write(root.path().join("a.dll"), b"new").map_err(|error| error.to_string())?;
        fs::write(root.path().join("b.dll"), b"new").map_err(|error| error.to_string())?;
        let entries = vec![
            JournalEntry { target: "a.dll".into(), staged: Some("package-0/a.dll".into()), had_original: true },
            JournalEntry { target: "b.dll".into(), staged: Some("package-0/b.dll".into()), had_original: false },
        ];
        write_synced(&stage.join(JOURNAL), &serde_json::to_vec(&entries).map_err(|error| error.to_string())?)?;
        recover(root.path())?;
        assert_eq!(fs::read(root.path().join("a.dll")).map_err(|error| error.to_string())?, b"old");
        assert!(!root.path().join("b.dll").exists());
        assert!(!stage.exists());
        recover(root.path())?;
        Ok(())
    }

    #[test]
    fn committed_transaction_keeps_new_files() -> Result<(), String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let stage = root.path().join(TRANSACTION_DIR);
        fs::create_dir_all(stage.join("backup")).map_err(|error| error.to_string())?;
        fs::write(stage.join("backup/0"), b"old").map_err(|error| error.to_string())?;
        fs::write(root.path().join("a.dll"), b"new").map_err(|error| error.to_string())?;
        write_synced(&stage.join(COMMITTED), b"committed")?;
        recover(root.path())?;
        assert_eq!(fs::read(root.path().join("a.dll")).map_err(|error| error.to_string())?, b"new");
        assert!(!stage.exists());
        Ok(())
    }
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    #[test]
    fn partial_cleanup_cannot_roll_back_committed_files() -> Result<(), String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let cleanup_dir = root.path().join(CLEANUP_DIR);
        fs::create_dir_all(cleanup_dir.join("backup")).map_err(|error| error.to_string())?;
        fs::write(cleanup_dir.join("backup/0"), b"old").map_err(|error| error.to_string())?;
        fs::write(root.path().join("a.dll"), b"new").map_err(|error| error.to_string())?;
        recover(root.path())?;
        assert_eq!(fs::read(root.path().join("a.dll")).map_err(|error| error.to_string())?, b"new");
        assert!(!cleanup_dir.exists());
        Ok(())
    }

    #[test]
    fn failed_preloader_validation_rolls_back_entire_commit() -> Result<(), String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        fs::write(root.path().join("a.dll"), b"old").map_err(|error| error.to_string())?;
        fs::write(root.path().join(LOCK_FILE_NAME), b"old-lock").map_err(|error| error.to_string())?;
        let mut transaction = Transaction::new(root.path())?;
        let staged = transaction.temporary.path().join("new");
        fs::write(&staged, b"new").map_err(|error| error.to_string())?;
        transaction.set("a.dll".into(), Some(staged));
        assert!(transaction.commit(root.path(), &InstallLock::default(), Some("1.0.0")).is_err());
        assert_eq!(fs::read(root.path().join("a.dll")).map_err(|error| error.to_string())?, b"old");
        assert_eq!(fs::read(root.path().join(LOCK_FILE_NAME)).map_err(|error| error.to_string())?, b"old-lock");
        assert!(!root.path().join(TRANSACTION_DIR).exists());
        Ok(())
    }
}

#[cfg(test)]
mod workspace_lock_tests {
    use super::*;

    #[test]
    fn workspace_lock_is_exclusive_and_instance_scoped() -> Result<(), String> {
        let first = tempfile::tempdir().map_err(|error| error.to_string())?;
        let second = tempfile::tempdir().map_err(|error| error.to_string())?;
        let guard = lock_workspace(first.path())?;
        assert!(lock_workspace(first.path()).is_err());
        let _other = lock_workspace(second.path())?;
        drop(guard);
        let _reacquired = lock_workspace(first.path())?;
        Ok(())
    }
}

#[cfg(test)]
mod incremental_tests {
    use super::*;

    #[test]
    fn legacy_adoption_requires_exact_content() -> Result<(), String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let original = root.path().join("original");
        let candidate = root.path().join("candidate");
        fs::write(&original, vec![7_u8; 128 * 1024 + 3]).map_err(|error| error.to_string())?;
        fs::copy(&original, &candidate).map_err(|error| error.to_string())?;
        assert!(AssetReader::open(&original, false)?.matches(0, &candidate)?);
        let mut changed = fs::read(&candidate).map_err(|error| error.to_string())?;
        changed[128 * 1024 + 2] = 9;
        fs::write(&candidate, &changed).map_err(|error| error.to_string())?;
        assert!(!AssetReader::open(&original, false)?.matches(0, &candidate)?);
        fs::write(&candidate, b"short").map_err(|error| error.to_string())?;
        assert!(!AssetReader::open(&original, false)?.matches(0, &candidate)?);
        Ok(())
    }
}

#[cfg(test)]
mod archive_transaction_tests {
    use super::*;
    use crate::core::levilamina::lip::{PackageId, PackageInfo, PackageManifest, PackageVariant};
    use crate::core::levilamina::planner::PackageDisposition;
    use std::io::Write as _;
    use zip::write::SimpleFileOptions;

    fn asset(path: &Path, bytes: &[u8]) -> Result<DownloadedAsset, String> {
        let file = fs::File::create(path).map_err(|error| error.to_string())?;
        let mut writer = zip::ZipWriter::new(file);
        writer.start_file("mod.dll", SimpleFileOptions::default())
            .map_err(|error| error.to_string())?;
        writer.write_all(bytes).map_err(|error| error.to_string())?;
        writer.finish().map_err(|error| error.to_string())?;
        Ok(DownloadedAsset {
            archive_path: path.to_path_buf(),
            strip_root: false,
            kind: AssetKind::Zip,
            placements: vec![AssetPlacement {
                kind: PlacementKind::File,
                src: "mod.dll".into(),
                destination: "mods/test.dll".into(),
            }],
        })
    }

    fn package(version: &str) -> Result<ResolvedPackage, String> {
        let id = PackageId::parse("github.com/Test/Mod")?;
        Ok(ResolvedPackage {
            manifest: PackageManifest {
                format_version: 4,
                format_uuid: String::new(),
                source_commit: None,
                tooth: id.path.clone(),
                version: version.into(),
                info: PackageInfo::default(),
                variants: Vec::new(),
            },
            id,
            variant: PackageVariant::default(),
            dependencies: Vec::new(),
            explicit: true,
            disposition: PackageDisposition::Install,
        })
    }

    #[test]
    fn final_asset_adopts_existing_file_without_replacement() -> Result<(), String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let cache = tempfile::tempdir().map_err(|error| error.to_string())?;
        fs::create_dir(root.path().join("mods")).map_err(|error| error.to_string())?;
        let target = root.path().join("mods/test.dll");
        fs::write(&target, b"final").map_err(|error| error.to_string())?;
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        fs::OpenOptions::new().write(true).open(&target)
            .and_then(|file| file.set_modified(time)).map_err(|error| error.to_string())?;
        let before = fs::metadata(&target).and_then(|metadata| metadata.modified())
            .map_err(|error| error.to_string())?;

        let first = asset(&cache.path().join("first.zip"), b"other")?;
        let last = asset(&cache.path().join("last.zip"), b"final")?;
        let expected = read_snapshot(root.path())?;
        install_packages(
            root.path(),
            vec![(package("1.0.0")?, vec![first, last])],
            &expected,
            Vec::new(),
            None,
            None,
        )?;

        assert_eq!(fs::read(&target).map_err(|error| error.to_string())?, b"final");
        assert_eq!(
            fs::metadata(&target).and_then(|metadata| metadata.modified()).map_err(|error| error.to_string())?,
            before
        );
        let installed = read_snapshot(root.path())?;
        assert_eq!(installed.packages.len(), 1);
        assert_eq!(installed.lock.packages[0].files, ["mods/test.dll"]);
        assert!(!root.path().join(TRANSACTION_DIR).exists());

        let replacement = asset(&cache.path().join("replacement.zip"), b"newer")?;
        install_packages(
            root.path(),
            vec![(package("1.0.1")?, vec![replacement])],
            &installed,
            Vec::new(),
            None,
            None,
        )?;
        assert_eq!(fs::read(&target).map_err(|error| error.to_string())?, b"newer");
        assert_eq!(read_snapshot(root.path())?.packages[0].version, "1.0.1");
        Ok(())
    }
}

#[cfg(test)]
mod removal_tests {
    use super::*;

    #[test]
    fn loader_removal_protects_retained_mods() {
        let mut lock = InstallLock {
            format_version: 1,
            packages: vec![LockedPackage {
                package_id: "github.com/Test/Mod".into(),
                variant: String::new(),
                version: "1.0.0".into(),
                explicit: true,
                files: Vec::new(),
                preserve: Vec::new(),
                dependencies: Some(std::collections::HashMap::from([
                    ("github.com/LiteLDev/LeviLamina#client".into(), "26.60.*".into()),
                ])),
                manifest_format: None,
                manifest_label: None,
                source_commit: None,
                identities: BTreeMap::new(),
                disabled_manifests: BTreeSet::new(),
            }],
        };
        assert!(validate_loader_removal(&lock).is_err());
        lock.packages[0].dependencies = None;
        assert!(validate_loader_removal(&lock).is_err());
        lock.packages[0].dependencies = Some(Default::default());
        assert!(validate_loader_removal(&lock).is_ok());
    }
}

#[cfg(test)]
mod role_tests {
    use super::*;
    use crate::core::levilamina::lip::{PackageManifest, PackageVariant};
    use crate::core::levilamina::planner::PackageDisposition;

    fn record(format: u32) -> LockedPackage {
        LockedPackage {
            package_id: "github.com/Test/Mod".into(),
            variant: "client".into(),
            version: "1.0.0".into(),
            explicit: true,
            files: vec!["mods/test.dll".into()],
            preserve: Vec::new(),
            dependencies: Some(Default::default()),
            manifest_format: Some(format),
            manifest_label: Some("client".into()),
            source_commit: None,
            identities: BTreeMap::new(),
            disabled_manifests: BTreeSet::new(),
        }
    }

    fn candidate() -> ResolvedPackage {
        ResolvedPackage {
            id: PackageId { path: "github.com/Test/Mod".into(), variant: String::new() },
            manifest: PackageManifest {
                format_version: 4,
                format_uuid: String::new(),
                source_commit: None,
                tooth: "github.com/Test/Mod".into(),
                version: "2.0.0".into(),
                info: Default::default(),
                variants: Vec::new(),
            },
            variant: PackageVariant::default(),
            dependencies: Vec::new(),
            explicit: true,
            disposition: PackageDisposition::Install,
        }
    }

    #[test]
    fn transfers_only_verified_legacy_role_ownership() -> Result<(), String> {
        for format in [3, 4] {
            let mut lock = InstallLock { format_version: 1, packages: vec![record(format)] };
            let mut owners = ownership(&lock)?;
            migrate_role(&mut lock, &mut owners, &candidate(), &Default::default())?;
            let expected = if format == 3 { "" } else { "client" };
            assert_eq!(lock.packages[0].variant, expected);
            assert_eq!(owners["mods/test.dll"].1, expected);
        }
        Ok(())
    }

    #[test]
    fn legacy_dependent_can_follow_compatible_new_role() -> Result<(), String> {
        let mut dependent = record(3);
        dependent.package_id = "github.com/Test/Other".into();
        dependent.files.clear();
        dependent.dependencies = Some(std::collections::HashMap::from([
            ("github.com/Test/Mod#client".into(), ">=1.0.0 <3.0.0".into()),
        ]));
        let mut lock = InstallLock { format_version: 1, packages: vec![record(3), dependent] };
        let mut owners = ownership(&lock)?;
        let mut candidate = candidate();
        candidate.explicit = false;
        migrate_role(&mut lock, &mut owners, &candidate, &Default::default())?;
        assert_eq!(lock.packages[0].variant, "");
        assert_eq!(owners["mods/test.dll"].1, "");
        Ok(())
    }

    #[test]
    fn refuses_role_replacement_while_referenced() -> Result<(), String> {
        let mut dependent = record(4);
        dependent.package_id = "github.com/Test/Other".into();
        dependent.files.clear();
        dependent.dependencies = Some(std::collections::HashMap::from([
            ("github.com/Test/Mod#client".into(), "1.0.0".into()),
        ]));
        let mut lock = InstallLock { format_version: 1, packages: vec![record(3), dependent] };
        let mut owners = ownership(&lock)?;
        assert!(migrate_role(&mut lock, &mut owners, &candidate(), &Default::default()).is_err());
        assert_eq!(lock.packages[0].variant, "client");
        Ok(())
    }
}

#[cfg(test)]
mod package_removal_tests {
    use super::*;

    fn package(id: &str, variant: &str, files: &[&str]) -> LockedPackage {
        LockedPackage {
            package_id: id.into(),
            variant: variant.into(),
            version: "1.0.0".into(),
            explicit: true,
            files: files.iter().map(|path| (*path).to_owned()).collect(),
            preserve: Vec::new(),
            dependencies: Some(Default::default()),
            manifest_format: Some(4),
            manifest_label: Some(variant.into()),
            source_commit: None,
            identities: BTreeMap::new(),
            disabled_manifests: BTreeSet::new(),
        }
    }

    #[test]
    fn uninstall_removes_only_owned_files_and_preserves_user_data() -> Result<(), String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        fs::create_dir(root.path().join("mods")).map_err(|error| error.to_string())?;
        for path in ["mods/a.dll", "mods/config.json", "mods/user.txt", "mods/b.dll"] {
            fs::write(root.path().join(path), b"test").map_err(|error| error.to_string())?;
        }
        let mut a = package("github.com/Test/A", "", &["mods/a.dll", "mods/config.json"]);
        a.preserve.push("mods/config.json".into());
        let b = package("github.com/Test/B", "", &["mods/b.dll"]);
        let mut lock = InstallLock { format_version: 1, packages: vec![a, b] };
        let id = PackageId::parse("github.com/test/a#")?;
        lock.packages[1].dependencies = Some(std::collections::HashMap::from([
            ("github.com/Test/A".into(), "1.0.0".into()),
        ]));
        fs::write(root.path().join(LOCK_FILE_NAME), serde_json::to_vec(&lock).unwrap())
            .map_err(|error| error.to_string())?;
        assert!(uninstall_package(root.path(), &id).is_err());
        assert!(root.path().join("mods/a.dll").is_file());

        lock.packages[1].dependencies = Some(Default::default());
        fs::write(root.path().join(LOCK_FILE_NAME), serde_json::to_vec(&lock).unwrap())
            .map_err(|error| error.to_string())?;
        uninstall_package(root.path(), &id)?;
        assert!(!root.path().join("mods/a.dll").exists());
        for path in ["mods/config.json", "mods/user.txt", "mods/b.dll"] {
            assert!(root.path().join(path).is_file());
        }
        assert_eq!(read_lock(root.path())?.packages, vec![lock.packages.remove(1)]);
        Ok(())
    }
}

#[cfg(test)]
mod canonical_lock_tests {
    use super::*;

    fn record(id: &str) -> LockedPackage {
        LockedPackage {
            package_id: id.into(),
            variant: String::new(),
            version: "1.0.0".into(),
            explicit: true,
            files: Vec::new(),
            preserve: Vec::new(),
            dependencies: Some(Default::default()),
            manifest_format: Some(4),
            manifest_label: Some(String::new()),
            source_commit: None,
            identities: BTreeMap::new(),
            disabled_manifests: BTreeSet::new(),
        }
    }

    #[test]
    fn canonical_lock_serialization_ignores_package_and_dependency_order() {
        let mut a = record("github.com/Test/A");
        a.files = vec!["mods/b.dll".into(), "mods/a.dll".into()];
        a.dependencies = Some(std::collections::HashMap::from([
            ("github.com/Test/C".into(), "1.0.0".into()),
            ("github.com/Test/D".into(), "1.0.0".into()),
        ]));
        let b = record("github.com/Test/B");
        let mut left = InstallLock { format_version: 1, packages: vec![a.clone(), b.clone()] };
        a.files.reverse();
        a.dependencies = Some(std::collections::HashMap::from([
            ("github.com/Test/D".into(), "1.0.0".into()),
            ("github.com/Test/C".into(), "1.0.0".into()),
        ]));
        let mut right = InstallLock { format_version: 1, packages: vec![b, a] };
        left.canonicalize();
        right.canonicalize();
        assert_eq!(left, right);
        assert_eq!(serde_json::to_vec(&left).unwrap(), serde_json::to_vec(&right).unwrap());
    }

    #[test]
    fn lock_ownership_rejects_duplicate_identities_and_nested_paths() {
        let mut a = record("github.com/Test/A");
        let mut b = record("github.com/test/a");
        let mut lock = InstallLock { format_version: 1, packages: vec![a.clone(), b.clone()] };
        assert!(ownership(&lock).is_err());
        b.package_id = "github.com/Test/B".into();
        a.files.push("mods/test".into());
        b.files.push("Mods/Test/child.dll".into());
        lock.packages = vec![a, b];
        assert!(ownership(&lock).is_err());
    }
}

#[cfg(test)]
mod directory_removal_tests {
    use super::*;

    #[test]
    fn disabled_manifest_is_recorded_and_removed_transactionally() -> Result<(), String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let directory = root.path().join("mods/Test");
        fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        let enabled = directory.join("manifest.json");
        let disabled = directory.join(".manifest.json");
        fs::write(&enabled, b"test").map_err(|error| error.to_string())?;
        let lock = InstallLock {
            format_version: 1,
            packages: vec![LockedPackage {
                package_id: "github.com/Test/Mod".into(),
                variant: String::new(),
                version: "1.0.0".into(),
                explicit: true,
                files: vec!["mods/Test/manifest.json".into()],
                preserve: Vec::new(),
                dependencies: Some(Default::default()),
                manifest_format: Some(4),
                manifest_label: Some(String::new()),
                source_commit: None,
                identities: BTreeMap::new(),
                disabled_manifests: BTreeSet::new(),
            }],
        };
        fs::write(root.path().join(LOCK_FILE_NAME), serde_json::to_vec(&lock).unwrap())
            .map_err(|error| error.to_string())?;
        set_registered_mod_enabled(root.path(), &enabled, &disabled, false, "test-toggle")?;
        assert!(!enabled.exists());
        assert!(disabled.is_file());
        assert!(read_lock(root.path())?.packages[0].disabled_manifests.contains("mods/Test/manifest.json"));
        assert_eq!(read_snapshot(root.path())?.packages.len(), 1);
        uninstall_package(root.path(), &PackageId::parse("github.com/Test/Mod")?)?;
        assert!(!disabled.exists());
        Ok(())
    }

    #[test]
    fn registered_directory_routes_to_owned_file_transaction() -> Result<(), String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let directory = root.path().join("mods/Test");
        fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        for name in ["manifest.json", "test.dll", "user.json"] {
            fs::write(directory.join(name), b"test").map_err(|error| error.to_string())?;
        }
        let lock = InstallLock {
            format_version: 1,
            packages: vec![LockedPackage {
                package_id: "github.com/Test/Mod".into(),
                variant: String::new(),
                version: "1.0.0".into(),
                explicit: true,
                files: vec!["mods/Test/manifest.json".into(), "mods/Test/test.dll".into()],
                preserve: Vec::new(),
                dependencies: Some(Default::default()),
                manifest_format: Some(4),
                manifest_label: Some(String::new()),
                source_commit: None,
                identities: BTreeMap::new(),
                disabled_manifests: BTreeSet::new(),
            }],
        };
        fs::write(root.path().join(LOCK_FILE_NAME), serde_json::to_vec(&lock).unwrap())
            .map_err(|error| error.to_string())?;
        let removed = remove_registered_mods(root.path(), &[directory.clone()], "test-removal")?;
        assert!(matches!(removed, ModRemoval::Registered(1)));
        assert!(directory.join("user.json").is_file());
        assert!(!directory.join("test.dll").exists());
        assert!(read_lock(root.path())?.packages.is_empty());
        Ok(())
    }
}
