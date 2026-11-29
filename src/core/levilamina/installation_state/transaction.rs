//! Stage all assets before publishing a single installation record.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::{
    InstallLock, InstalledPackage, LOCK_FILE_NAME, LockedPackage, MUTATION, is_loader_component,
    read_installed_packages_sync, read_lock, safe_locked_path, validated_preloader_version,
};
use crate::core::levilamina::archive::{
    install_uncompressed_asset, install_zip_asset, is_preserved, plan_mcmod, plan_zip,
};
use crate::core::levilamina::install::{DownloadedAsset, PRELOADER_PACKAGE};
use crate::core::levilamina::lip::AssetKind;
use crate::core::levilamina::planner::ResolvedPackage;

type Owner = (String, String);

fn owner(id: &str, variant: &str) -> Owner {
    (id.to_ascii_lowercase(), variant.to_owned())
}

fn key(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

fn ownership(lock: &InstallLock) -> Result<BTreeMap<String, Owner>, String> {
    let mut owners = BTreeMap::new();
    for package in &lock.packages {
        let id = owner(&package.package_id, &package.variant);
        for path in &package.files {
            let path = key(path);
            if owners.insert(path.clone(), id.clone()).is_some_and(|old| old != id) {
                return Err(format!("Lip 安装记录存在文件所有权冲突: {path}"));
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

struct Applied {
    target: PathBuf,
    backup: Option<PathBuf>,
    installed: bool,
}

struct Transaction {
    temporary: tempfile::TempDir,
    changes: BTreeMap<String, Change>,
}

impl Transaction {
    fn new(root: &Path) -> Result<Self, String> {
        let temporary = tempfile::Builder::new().prefix(".bmcbl-lip-txn-")
            .tempdir_in(root).map_err(|error| format!("创建 Lip 暂存目录失败: {error}"))?;
        Ok(Self { temporary, changes: BTreeMap::new() })
    }

    fn set(&mut self, relative: String, staged: Option<PathBuf>) {
        self.changes.insert(key(&relative), Change { relative, staged });
    }

    fn commit(self, root: &Path, lock: &InstallLock, expected_preloader: Option<&str>) -> Result<(), String> {
        let backup_dir = self.temporary.path().join("backup");
        fs::create_dir(&backup_dir).map_err(|error| error.to_string())?;
        let lock_stage = self.temporary.path().join("new-lock.json");
        fs::write(&lock_stage, serde_json::to_vec_pretty(lock).map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
        let mut applied = Vec::new();
        let mut directories = Vec::new();
        let result = (|| {
            for (index, change) in self.changes.values().enumerate() {
                let target = safe_locked_path(root, &change.relative)?;
                apply(&target, change.staged.as_deref(), backup_dir.join(index.to_string()), &mut applied, &mut directories)?;
            }
            if let Some(expected) = expected_preloader
                && validated_preloader_version(root)?.as_deref() != Some(expected)
            {
                return Err(format!("PreLoader 安装验证失败: {expected}"));
            }
            let staged = (!lock.packages.is_empty()).then_some(lock_stage.as_path());
            apply(&root.join(LOCK_FILE_NAME), staged, backup_dir.join("lock"), &mut applied, &mut directories)?;
            Ok::<(), String>(())
        })();
        if let Err(error) = result {
            let mut failures = Vec::new();
            for item in applied.into_iter().rev() {
                if item.installed && let Err(error) = fs::remove_file(&item.target) {
                    failures.push(format!("{}: {error}", item.target.display()));
                    continue;
                }
                if let Some(backup) = item.backup
                    && let Err(error) = fs::rename(&backup, &item.target)
                {
                    failures.push(format!("{}: {error}", item.target.display()));
                }
            }
            for directory in directories.into_iter().rev() {
                let _ = fs::remove_dir(directory);
            }
            if !failures.is_empty() {
                let recovery = self.temporary.keep();
                return Err(format!("{error}; Lip 回滚失败: {}; 备份保留于 {}", failures.join("; "), recovery.display()));
            }
            return Err(error);
        }
        Ok(())
    }
}

fn create_parents(path: &Path, directories: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut missing = Vec::new();
    let mut parent = path.parent();
    while let Some(directory) = parent {
        if directory.exists() {
            break;
        }
        missing.push(directory.to_path_buf());
        parent = directory.parent();
    }
    for directory in missing.into_iter().rev() {
        fs::create_dir(&directory).map_err(|error| error.to_string())?;
        directories.push(directory);
    }
    Ok(())
}

fn apply(target: &Path, staged: Option<&Path>, backup: PathBuf, applied: &mut Vec<Applied>, directories: &mut Vec<PathBuf>) -> Result<(), String> {
    let old = match fs::symlink_metadata(target) {
        Ok(metadata) if metadata.file_type().is_file() => {
            fs::rename(target, &backup).map_err(|error| format!("备份 {} 失败: {error}", target.display()))?;
            Some(backup)
        }
        Ok(_) => return Err(format!("Lip 目标不是普通文件: {}", target.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.to_string()),
    };
    applied.push(Applied { target: target.to_path_buf(), backup: old, installed: false });
    if let Some(staged) = staged {
        create_parents(target, directories)?;
        fs::rename(staged, target).map_err(|error| format!("提交 {} 失败: {error}", target.display()))?;
        if let Some(item) = applied.last_mut() {
            item.installed = true;
        }
    }
    Ok(())
}

pub(in crate::core::levilamina) fn install_packages(
    root: &Path,
    downloaded: Vec<(ResolvedPackage, Vec<DownloadedAsset>)>,
    expected_installed: &[InstalledPackage],
    expected_preloader: Option<&str>,
    operation_id: Option<&str>,
) -> Result<(), String> {
    let _guard = MUTATION.lock().map_err(|error| error.to_string())?;
    if read_installed_packages_sync(root)?.as_slice() != expected_installed {
        return Err("Lip 安装状态已变化，请重新安装".to_string());
    }
    if downloaded.is_empty() {
        return Ok(());
    }
    let mut lock = read_lock(root)?;
    let mut owners = ownership(&lock)?;
    let mut transaction = Transaction::new(root)?;
    for (index, (package, assets)) in downloaded.into_iter().enumerate() {
        if operation_id.is_some_and(crate::tasks::task_manager::is_cancelled) {
            return Err("Lip 安装已取消".to_string());
        }
        let stage = transaction.temporary.path().join(format!("package-{index}"));
        fs::create_dir(&stage).map_err(|error| error.to_string())?;
        let id = owner(&package.id.path, &package.id.variant);
        let preserve = &package.variant.preserve_files;
        let mut paths = BTreeMap::new();
        for asset in assets {
            let installed = match asset.kind {
                AssetKind::Uncompressed => install_uncompressed_asset(&asset.archive_path, &stage, &asset.placements)?,
                _ => {
                    let plan = if asset.kind == AssetKind::Mcmod {
                        plan_mcmod(&asset.archive_path)?
                    } else {
                        plan_zip(&asset.archive_path, &asset.placements, asset.strip_root, package.manifest.format_version == 4)?
                    };
                    plan.validate_destinations(&stage)?;
                    install_zip_asset(&asset.archive_path, &stage, plan, &[])?
                }
            };
            for path in installed {
                let relative = path.strip_prefix(&stage).map_err(|error| error.to_string())?
                    .to_string_lossy().replace('\\', "/");
                if paths.insert(key(&relative), relative.clone()).is_some_and(|old| old != relative) {
                    return Err(format!("Lip 资产存在大小写路径冲突: {relative}"));
                }
            }
        }
        if package.id.path.eq_ignore_ascii_case(PRELOADER_PACKAGE) {
            let relative = "mods/PreLoader/bloader.json";
            if !stage.join("mods/PreLoader/PreLoader.dll").is_file() {
                return Err("PreLoader 资产缺少引导 DLL".to_string());
            }
            let metadata = serde_json::json!({
                "name": "PreLoader", "entry": "PreLoader.dll",
                "type": "preloader-bootstrap", "version": package.manifest.version,
            });
            fs::write(stage.join(relative), serde_json::to_vec_pretty(&metadata).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
            paths.insert(key(relative), relative.to_owned());
        }
        if !package.variant.scripts.pre_install.is_empty()
            || !package.variant.scripts.install.is_empty()
            || !package.variant.scripts.post_install.is_empty()
        {
            tracing::warn!(package = %package.id.display(), "忽略 Lip 生命周期脚本");
        }
        let mut retained = BTreeSet::new();
        let mut previous = Vec::new();
        let mut explicit = package.explicit;
        lock.packages.retain(|old| {
            if owner(&old.package_id, &old.variant) == id {
                previous.extend(old.files.iter().cloned());
                explicit |= old.explicit;
                false
            } else {
                true
            }
        });
        for path in previous {
            let target = safe_locked_path(root, &path)?;
            if target.is_file() && is_preserved(Path::new(&path), preserve) {
                retained.insert(path);
            } else if !paths.contains_key(&key(&path)) {
                transaction.set(path.clone(), None);
                // Keep old ownership until commit, so another package cannot claim it.
            }
        }
        for path in paths.into_values() {
            check_owner(&owners, &path, &id)?;
            let target = safe_locked_path(root, &path)?;
            if target.exists() {
                if !target.is_file() {
                    return Err(format!("Lip 安装目标不是文件: {path}"));
                }
                if is_preserved(Path::new(&path), preserve) {
                    if owners.get(&key(&path)) == Some(&id) {
                        retained.insert(path);
                    }
                    continue;
                }
                if owners.get(&key(&path)) != Some(&id) {
                    return Err(format!("Lip 拒绝覆盖未登记文件: {path}"));
                }
            }
            owners.insert(key(&path), id.clone());
            transaction.set(path.clone(), Some(stage.join(&path)));
            retained.insert(path);
        }
        lock.packages.push(LockedPackage {
            package_id: package.id.path,
            variant: package.id.variant,
            version: package.manifest.version,
            explicit,
            files: retained.into_iter().collect(),
            preserve: preserve.clone(),
        });
    }
    lock.format_version = 1;
    if operation_id.is_some_and(crate::tasks::task_manager::is_cancelled) {
        return Err("Lip 安装已取消".to_string());
    }
    transaction.commit(root, &lock, expected_preloader)
}

pub(super) fn uninstall(root: &Path) -> Result<(), String> {
    let _guard = MUTATION.lock().map_err(|error| error.to_string())?;
    let mut lock = read_lock(root)?;
    ownership(&lock)?;
    if !lock.packages.iter().any(|package| is_loader_component(&package.package_id)) {
        return Ok(());
    }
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
    fn late_failure_restores_existing_file_and_lock() -> Result<(), String> {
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
