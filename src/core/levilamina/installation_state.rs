use std::collections::{BTreeMap, BTreeSet, HashMap};
use super::identity::{FileIdentity, IdentityReader};
use std::path::{Path, PathBuf};
use std::fs::{self, File, OpenOptions};

mod transaction;
mod updates;
pub(super) use transaction::install_packages;
pub(crate) use transaction::{ModRemoval, remove_registered_mods, set_registered_mod_enabled};

const MUTATION_LOCK: &str = ".bmcbl-lip-txn-lock";

/// One native exclusive lock per game directory; it is held only while reading
/// recovery state or staging and publishing an explicit filesystem operation.
fn lock_workspace(game_directory: &Path) -> Result<File, String> {
    let path = game_directory.join(MUTATION_LOCK);
    if fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.file_type().is_file() || super::archive::is_link(&metadata)) {
        return Err("Lip 实例锁路径不安全".to_string());
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|error| format!("打开 Lip 实例锁失败: {error}"))?;
    file.try_lock()
        .map_err(|error| format!("Lip 实例正在被其他安装操作占用: {error}"))?;
    Ok(file)
}

use serde::{Deserialize, Serialize};

use super::install::{
    CRASH_LOGGER_PACKAGE, LEVILAMINA_PACKAGE, LOCATION_PACKAGE, LeviLaminaInstallation,
    PRELOADER_PACKAGE, RUNTIME_DATA_PACKAGE,
};
use super::lip::{PackageId, legacy_role};
use super::planner::PendingPackage;

/// A registered package identity, not a guess based on its Mod directory.
/// Querying these records does not scan or modify game files.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackageRegistration {
    pub package_id: String,
    pub variant: String,
    pub version: String,
    pub explicit: bool,
    pub loader_component: bool,
    pub enabled: bool,
    pub(super) manifest_format: Option<u32>,
    pub(super) manifest_label: Option<String>,
}

pub async fn registrations(game_directory: PathBuf) -> Result<Vec<PackageRegistration>, String> {
    crate::tasks::runtime::blocking::run_io(move || {
        if transaction::is_pending(&game_directory)? {
            return Err("Lip 安装事务尚未完成，请稍后重新查询".to_string());
        }
        let lock = read_lock(&game_directory)?;
        if transaction::is_pending(&game_directory)? {
            return Err("Lip 安装事务尚未完成，请稍后重新查询".to_string());
        }
        Ok(lock.packages.into_iter().map(|package| PackageRegistration {
            loader_component: is_loader_component(&package.package_id),
            enabled: package.disabled_manifests.is_empty(),
            package_id: package.package_id,
            variant: package.variant,
            version: package.version,
            explicit: package.explicit,
            manifest_format: package.manifest_format,
            manifest_label: package.manifest_label,
        }).collect())
    }).await?
}

/// Read once per requested Mod snapshot or path-change batch. No remote
/// catalog access and no file contents are read for registration badges.
pub(crate) struct ModRegistrationIndex {
    manifests: HashMap<String, PackageRegistration>,
}

impl ModRegistrationIndex {
    pub(crate) fn get(&self, root: &Path, manifest: &Path) -> Option<&PackageRegistration> {
        let relative = manifest.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
        self.manifests.get(&relative.to_ascii_lowercase())
    }
}

pub(crate) fn mod_registration_index(root: &Path) -> Result<ModRegistrationIndex, String> {
    if transaction::is_pending(root)? {
        return Err("Lip 安装事务尚未完成".to_string());
    }
    let lock = read_lock(root)?;
    let mut manifests = HashMap::new();
    for package in lock.packages {
        let registration = PackageRegistration {
            loader_component: is_loader_component(&package.package_id),
            package_id: package.package_id,
            variant: package.variant,
            version: package.version,
            explicit: package.explicit,
            manifest_format: package.manifest_format,
            manifest_label: package.manifest_label,
            enabled: package.disabled_manifests.is_empty(),
        };
        for relative in package.files {
            if !relative.rsplit('/').next().is_some_and(|name| matches!(name, "manifest.json" | "bloader.json")) {
                continue;
            }
            let physical = physical_path(&relative, &package.disabled_manifests)?;
            if manifests.insert(physical.to_ascii_lowercase(), registration.clone()).is_some() {
                return Err("Lip 清单所有权冲突".to_string());
            }
        }
    }
    if transaction::is_pending(root)? {
        return Err("Lip 安装事务尚未完成".to_string());
    }
    Ok(ModRegistrationIndex { manifests })
}

/// Explicit verification only. Preserved and historical unrecorded files
/// remain distinct from verified immutable package content.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct IntegrityReport {
    pub verified: usize,
    pub preserved: usize,
    pub unrecorded: Vec<String>,
    pub missing: Vec<String>,
    pub modified: Vec<String>,
}

pub async fn verify_package(game_directory: PathBuf, package_id: String) -> Result<IntegrityReport, String> {
    let id = PackageId::parse(&package_id)?;
    crate::tasks::runtime::blocking::run_io(move || verify_package_sync(&game_directory, &id)).await?
}

fn verify_package_sync(root: &Path, id: &PackageId) -> Result<IntegrityReport, String> {
    let _guard = lock_workspace(root)?;
    if transaction::is_pending(root)? {
        return Err("Lip 安装事务尚未完成".to_string());
    }
    let lock = read_lock(root)?;
    let mut packages = lock.packages.iter().filter(|package| {
        package.package_id.eq_ignore_ascii_case(&id.path) && package.variant == id.variant
    });
    let package = packages.next().ok_or("未登记的 Lip 包")?;
    if packages.next().is_some() {
        return Err("Lip 包身份重复".to_string());
    }
    let mut report = IntegrityReport::default();
    for relative in &package.files {
        if super::archive::is_preserved(Path::new(relative), &package.preserve) {
            report.preserved += 1;
            continue;
        }
        let path = safe_locked_path(root, &physical_path(relative, &package.disabled_manifests)?)?;
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                report.missing.push(relative.clone());
                continue;
            }
            Err(error) => return Err(error.to_string()),
        };
        let Some(expected) = package.identities.get(relative) else {
            report.unrecorded.push(relative.clone());
            continue;
        };
        if file.metadata().map_err(|error| error.to_string())?.len() != expected.size {
            report.modified.push(relative.clone());
            continue;
        }
        let mut reader = IdentityReader::new(file);
        std::io::copy(&mut reader, &mut std::io::sink()).map_err(|error| error.to_string())?;
        if reader.finish() == *expected {
            report.verified += 1;
        } else {
            report.modified.push(relative.clone());
        }
    }
    Ok(report)
}

const LOCK_FILE_NAME: &str = ".bmcbl-levilamina-lock.json";

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
struct InstallLock {
    format_version: u32,
    #[serde(default)]
    packages: Vec<LockedPackage>,
}

impl InstallLock {
    fn canonicalize(&mut self) {
        self.packages.sort_by_cached_key(|package| {
            (package.package_id.to_ascii_lowercase(), package.variant.clone())
        });
        for package in &mut self.packages {
            package.files.sort_unstable();
            package.files.dedup();
            package.preserve.sort_unstable();
            package.preserve.dedup();
        }
    }
}

fn serialize_dependencies<S>(
    dependencies: &Option<HashMap<String, String>>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    dependencies.as_ref().map(|dependencies| {
        dependencies.iter().collect::<std::collections::BTreeMap<_, _>>()
    }).serialize(serializer)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct LockedPackage {
    package_id: String,
    variant: String,
    version: String,
    explicit: bool,
    files: Vec<String>,
    #[serde(default)]
    preserve: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", serialize_with = "serialize_dependencies")]
    dependencies: Option<HashMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manifest_format: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manifest_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_commit: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    identities: BTreeMap<String, FileIdentity>,
    /// Canonical paths of manifests whose physical names have been disabled.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    disabled_manifests: BTreeSet<String>,
}

fn disabled_manifest_path(relative: &str) -> Result<String, String> {
    let (parent, name) = relative.rsplit_once('/').ok_or("无效 Mod 清单路径")?;
    if !matches!(name, "manifest.json" | "bloader.json") {
        return Err("无效 Mod 清单名称".to_string());
    }
    Ok(format!("{parent}/.{name}"))
}

fn physical_path(relative: &str, disabled: &BTreeSet<String>) -> Result<String, String> {
    if disabled.contains(relative) {
        disabled_manifest_path(relative)
    } else {
        Ok(relative.to_owned())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct InstalledPackage {
    pub(super) id: PackageId,
    pub(super) version: String,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(super) struct InstallSnapshot {
    lock: InstallLock,
    pub(super) packages: Vec<InstalledPackage>,
}

#[derive(Clone)]
pub(super) struct InstalledConstraints {
    pub(super) owner: PackageId,
    pub(super) requirements: Vec<(PackageId, String)>,
    pub(super) manifest_format: Option<u32>,
}

pub(super) struct LegacyMetadata {
    pub(super) id: PackageId,
    pub(super) version: String,
    pub(super) dependencies: HashMap<String, String>,
    pub(super) preserve: Vec<String>,
    pub(super) manifest_format: u32,
    pub(super) manifest_label: String,
}

impl LegacyMetadata {
    pub(super) fn constraints(&self) -> Result<InstalledConstraints, String> {
        let requirements = self.dependencies.iter().map(|(id, range)| {
            Ok((PackageId::parse(id)?, range.clone()))
        }).collect::<Result<Vec<_>, String>>()?;
        Ok(InstalledConstraints { owner: self.id.clone(), requirements, manifest_format: Some(self.manifest_format) })
    }
}

impl InstallSnapshot {
    pub(super) fn legacy(&self, roots: &[PendingPackage]) -> Vec<InstalledPackage> {
        self.packages.iter().filter(|installed| {
            self.lock.packages.iter().any(|package| {
                package.package_id.eq_ignore_ascii_case(&installed.id.path)
                    && package.variant == installed.id.variant
                    && package.version == installed.version
                    && (package.dependencies.is_none()
                        || (package.manifest_format.is_none()
                            && roots.iter().any(|root| {
                                let requested = &root.id;
                                installed.id.path.eq_ignore_ascii_case(&requested.path)
                                    && installed.id != *requested
                                    && (legacy_role(&installed.id.variant) == Some(requested.variant.as_str())
                                        || legacy_role(&requested.variant) == Some(installed.id.variant.as_str()))
                            })))
            })
        }).cloned().collect()
    }

    /// Legacy records have no dependency metadata. Never invent constraints
    /// or issue catalog-wide requests to populate them during inspection.
    pub(super) fn constraints(&self) -> Result<Vec<InstalledConstraints>, String> {
        let mut constraints = Vec::new();
        for package in &self.lock.packages {
            let id = PackageId {
                path: package.package_id.clone(),
                variant: package.variant.clone(),
            };
            if !self.packages.iter().any(|installed| installed.id == id) {
                continue;
            }
            if let Some(deps) = &package.dependencies {
                let requirements = deps.iter().map(|(id, range)| {
                    Ok((PackageId::parse(id)?, range.clone()))
                }).collect::<Result<Vec<_>, String>>()?;
                constraints.push(InstalledConstraints { owner: id, requirements, manifest_format: package.manifest_format });
            }
        }
        Ok(constraints)
    }
}

pub(super) async fn inspect_installation(
    game_directory: PathBuf,
) -> Result<LeviLaminaInstallation, String> {
    crate::tasks::runtime::blocking::run_io(move || inspect_installation_sync(&game_directory))
        .await?
}

pub(super) async fn snapshot(
    game_directory: &Path,
) -> Result<InstallSnapshot, String> {
    let game_directory = game_directory.to_path_buf();
    crate::tasks::runtime::blocking::run_io(move || {
        // A parent game download may not have created the target yet. Do not
        // create the game directory or an instance lock ahead of extraction.
        if !game_directory.exists() {
            return Ok(InstallSnapshot::default());
        }
        let _guard = lock_workspace(&game_directory)?;
        transaction::recover(&game_directory)?;
        read_snapshot(&game_directory)
    })
    .await?
}

pub(super) async fn uninstall_package(game_directory: PathBuf, id: PackageId) -> Result<(), String> {
    crate::tasks::runtime::blocking::run_archive(move || {
        transaction::uninstall_package(&game_directory, &id)
    }).await?
}

pub(super) async fn uninstall_loader(game_directory: &Path) -> Result<(), String> {
    let game_directory = game_directory.to_path_buf();
    crate::tasks::runtime::blocking::run_archive(move || transaction::uninstall(&game_directory)).await?
}

fn inspect_installation_sync(game_directory: &Path) -> Result<LeviLaminaInstallation, String> {
    // Status inspection must be read-only: no DLL moves while the user
    // selects a game version or opens the manage page.
    let loader_version = read_mod_manifest_version(&game_directory.join("mods/LeviLamina"))?;
    let preloader_version = validated_preloader_version(game_directory)?;
    Ok(LeviLaminaInstallation {
        loader_version,
        preloader_version,
        has_runtime_data: game_directory.join("bedrock_runtime_data").is_file(),
    })
}

/// Read-only installation validation. A lock record is insufficient: older
/// BMCBL builds could record a bootstrap DLL at the wrong path and then
/// report it as installed even though the runtime could not discover it.
pub(super) fn validated_preloader_version(game_directory: &Path) -> Result<Option<String>, String> {
    let dir = game_directory.join("mods").join("PreLoader");
    if !dir.join("PreLoader.dll").is_file() {
        return Ok(None);
    }
    let path = dir.join("bloader.json");
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read(&path)
        .map_err(|error| format!("读取 PreLoader 元数据失败 {}: {error}", path.display()))?;
    let value: serde_json::Value = match serde_json::from_slice(&raw) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "PreLoader 元数据损坏，安装器将重新下载而非误判依赖已安装"
            );
            return Ok(None);
        }
    };
    let valid = value.get("type").and_then(serde_json::Value::as_str)
        == Some("preloader-bootstrap")
        && value.get("entry").and_then(serde_json::Value::as_str)
            == Some("PreLoader.dll");
    if !valid {
        return Ok(None);
    }
    Ok(value.get("version")
        .and_then(serde_json::Value::as_str)
        .filter(|version| !version.trim().is_empty())
        .map(str::to_owned))
}

/// Recognize only BLoader's historical PreLoader bootstrap descriptors.
/// Installation performs any migration through the file transaction.
fn preloader_descriptor(path: &Path) -> Result<Option<serde_json::Value>, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if !metadata.file_type().is_file() || super::archive::is_link(&metadata) {
        return Err(format!("PreLoader 元数据路径不安全: {}", path.display()));
    }
    if metadata.len() > 1024 * 1024 {
        return Ok(None);
    }
    let raw = fs::read(path).map_err(|error| error.to_string())?;
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&raw) else {
        return Ok(None);
    };
    let owned = matches!(
        value.get("name").and_then(serde_json::Value::as_str),
        Some("PreLoader" | "LeviLamina PreLoader")
    ) && value.get("entry").and_then(serde_json::Value::as_str) == Some("PreLoader.dll")
        && matches!(
            value.get("type").and_then(serde_json::Value::as_str),
            Some("preload" | "preload-native" | "preloader-bootstrap")
        );
    Ok(owned.then_some(value))
}

fn read_mod_manifest_version(directory: &Path) -> Result<Option<String>, String> {
    let path = directory.join("manifest.json");
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = std::fs::read(&path)
        .map_err(|error| format!("读取 Mod 清单失败 {}: {error}", path.display()))?;
    let json: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("解析 Mod 清单失败 {}: {error}", path.display()))?;
    Ok(json
        .get("version")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned))
}

fn is_loader_component(package_path: &str) -> bool {
    [
        LEVILAMINA_PACKAGE,
        PRELOADER_PACKAGE,
        RUNTIME_DATA_PACKAGE,
        CRASH_LOGGER_PACKAGE,
        LOCATION_PACKAGE,
    ]
    .iter()
    .any(|component| package_path.eq_ignore_ascii_case(component))
}

fn read_lock(game_directory: &Path) -> Result<InstallLock, String> {
    let path = game_directory.join(LOCK_FILE_NAME);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_file() && !super::archive::is_link(&metadata) => {}
        Ok(_) => return Err("Lip 安装记录不是普通文件".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(InstallLock::default()),
        Err(error) => return Err(error.to_string()),
    }
    let bytes =
        std::fs::read(&path).map_err(|error| format!("读取 LeviLamina 锁文件失败: {error}"))?;
    let mut lock: InstallLock = serde_json::from_slice(&bytes)
        .map_err(|error| format!("解析 LeviLamina 锁文件失败: {error}"))?;
    if lock.format_version == 0 && lock.packages.is_empty() {
        return Ok(InstallLock::default());
    }
    if lock.format_version != 1 {
        return Err(format!("不支持的 LeviLamina 安装记录格式: {}", lock.format_version));
    }
    lock.canonicalize();
    Ok(lock)
}

fn read_snapshot(game_directory: &Path) -> Result<InstallSnapshot, String> {
    // This path runs only inside the explicit installer, never when launching
    // Minecraft or reading version details.
    let lock = read_lock(game_directory)?;
    let mut installed = Vec::with_capacity(lock.packages.len());
    for package in &lock.packages {
        if package.files.is_empty() {
            continue;
        }
        if package.package_id.eq_ignore_ascii_case(LEVILAMINA_PACKAGE)
            && read_mod_manifest_version(&game_directory.join("mods/LeviLamina"))?.as_deref()
                != Some(package.version.as_str())
        {
            continue;
        }
        if package.package_id.eq_ignore_ascii_case(PRELOADER_PACKAGE) {
            let valid_version = validated_preloader_version(game_directory)?;
            if valid_version.as_deref() != Some(package.version.as_str()) {
                tracing::info!(
                    package = %package.package_id,
                    expected = %package.version,
                    installed = ?valid_version,
                    "PreLoader 缺失或元数据不匹配，将重新安装而非复用旧锁记录"
                );
                continue;
            }
        }
        let mut files_present = true;
        for relative_path in &package.files {
            let path = safe_locked_path(game_directory, &physical_path(relative_path, &package.disabled_manifests)?)?;
            let Ok(metadata) = fs::metadata(&path) else {
                files_present = false;
                break;
            };
            if !metadata.is_file()
                || package.identities.get(relative_path).is_some_and(|identity| metadata.len() != identity.size)
            {
                files_present = false;
                break;
            }
        }
        if files_present {
            installed.push(InstalledPackage {
                id: PackageId {
                    path: package.package_id.clone(),
                    variant: package.variant.clone(),
                },
                version: package.version.clone(),
            });
        }
    }
    Ok(InstallSnapshot { lock, packages: installed })
}

pub(super) fn safe_locked_path(game_directory: &Path, relative: &str) -> Result<PathBuf, String> {
    let relative_path = Path::new(relative);
    if relative.contains('\\') || relative_path.is_absolute()
        || relative_path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(format!("锁文件包含不安全路径: {relative}"));
    }
    super::archive::safe_destination(game_directory, relative_path)
}


#[cfg(test)]
mod integrity_tests {
    use super::*;

    #[test]
    fn explicit_verification_detects_same_size_changes_and_missing_files() -> Result<(), String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let folder = root.path().join("mods/Test");
        fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
        fs::write(folder.join("test.dll"), b"abc").map_err(|error| error.to_string())?;
        fs::write(folder.join("config.json"), b"user").map_err(|error| error.to_string())?;
        fs::write(folder.join("legacy.dll"), b"legacy").map_err(|error| error.to_string())?;
        let identity = FileIdentity {
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
        };
        let lock = InstallLock {
            format_version: 1,
            packages: vec![LockedPackage {
                package_id: "github.com/Test/Mod".into(),
                variant: String::new(),
                version: "1.0.0".into(),
                explicit: true,
                files: vec!["mods/Test/test.dll".into(), "mods/Test/config.json".into(), "mods/Test/legacy.dll".into()],
                preserve: vec!["mods/Test/config.json".into()],
                dependencies: Some(Default::default()),
                manifest_format: Some(4),
                manifest_label: Some(String::new()),
                source_commit: None,
                identities: BTreeMap::from([("mods/Test/test.dll".into(), identity)]),
                disabled_manifests: BTreeSet::new(),
            }],
        };
        fs::write(root.path().join(LOCK_FILE_NAME), serde_json::to_vec(&lock).unwrap())
            .map_err(|error| error.to_string())?;
        let id = PackageId::parse("github.com/Test/Mod")?;
        let report = verify_package_sync(root.path(), &id)?;
        assert_eq!(report.verified, 1);
        assert_eq!(report.preserved, 1);
        assert_eq!(report.unrecorded, ["mods/Test/legacy.dll"]);
        fs::write(folder.join("test.dll"), b"xyz").map_err(|error| error.to_string())?;
        assert_eq!(verify_package_sync(root.path(), &id)?.modified, ["mods/Test/test.dll"]);
        fs::remove_file(folder.join("test.dll")).map_err(|error| error.to_string())?;
        assert_eq!(verify_package_sync(root.path(), &id)?.missing, ["mods/Test/test.dll"]);
        Ok(())
    }
}
