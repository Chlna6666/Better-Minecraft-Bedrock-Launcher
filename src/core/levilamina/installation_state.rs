use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::fs::{self, File, OpenOptions};

mod transaction;
pub(super) use transaction::install_packages;

const MUTATION_LOCK: &str = ".bmcbl-lip-txn-lock";

/// One native exclusive lock per game directory; it is held only while reading
/// recovery state or staging and publishing an explicit filesystem operation.
fn lock_workspace(game_directory: &Path) -> Result<File, String> {
    let path = game_directory.join(MUTATION_LOCK);
    if fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.file_type().is_file()) {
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
use super::lip::PackageId;

const LOCK_FILE_NAME: &str = ".bmcbl-levilamina-lock.json";

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
struct InstallLock {
    format_version: u32,
    #[serde(default)]
    packages: Vec<LockedPackage>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dependencies: Option<HashMap<String, String>>,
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

pub(super) struct InstalledConstraints {
    pub(super) owner: PackageId,
    pub(super) requirements: Vec<(PackageId, String)>,
}

impl InstallSnapshot {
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
                constraints.push(InstalledConstraints { owner: id, requirements });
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

/// LeviLamina scans manifest.json under mods/, including PreLoader itself.
/// BLoader metadata must therefore use bloader.json. Only BMCBL-owned
/// metadata is renamed; PreLoader.dll and directories are never touched.
pub(super) fn repair_preloader_manifest_type(game_directory: &Path) -> Result<(), String> {
    let dir = game_directory.join("mods").join("PreLoader");
    if !dir.join("PreLoader.dll").is_file() {
        return Ok(());
    }
    let legacy = dir.join("manifest.json");
    if !legacy.is_file() {
        return Ok(());
    }
    let raw = std::fs::read(&legacy)
        .map_err(|e| format!("读取旧 PreLoader 元数据失败 {}: {e}", legacy.display()))?;
    let mut value: serde_json::Value = match serde_json::from_slice(&raw) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(path = %legacy.display(), %error, "跳过损坏的 PreLoader 元数据");
            return Ok(());
        }
    };
    let owned = matches!(
        value.get("name").and_then(serde_json::Value::as_str),
        Some("PreLoader" | "LeviLamina PreLoader")
    ) && value.get("entry").and_then(serde_json::Value::as_str) == Some("PreLoader.dll")
        && matches!(
            value.get("type").and_then(serde_json::Value::as_str),
            Some("preload" | "preload-native" | "preloader-bootstrap")
        );
    if !owned {
        return Ok(());
    }
    let object = value.as_object_mut()
        .ok_or_else(|| "PreLoader Manifest 必须为 JSON 对象".to_string())?;
    object.insert("type".to_string(), serde_json::json!("preloader-bootstrap"));
    object.insert("name".to_string(), serde_json::json!("PreLoader"));
    let sidecar = dir.join("bloader.json");
    if !sidecar.exists() {
        let data = serde_json::to_vec_pretty(&value)
            .map_err(|e| format!("序列化 PreLoader 元数据失败: {e}"))?;
        std::fs::write(&sidecar, data)
            .map_err(|e| format!("写入 PreLoader 引导元数据失败 {}: {e}", sidecar.display()))?;
    }
    // Remove only the known BLoader-owned legacy JSON after the new
    // descriptor is durably present; never change DLL or package files.
    std::fs::remove_file(&legacy)
        .map_err(|e| format!("清理重复 PreLoader Manifest 失败 {}: {e}", legacy.display()))?;
    tracing::info!(
        path = %sidecar.display(),
        "PreLoader 使用独立 bloader.json，不再被 LeviLamina 识别为普通 Mod"
    );
    Ok(())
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
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => return Err("Lip 安装记录不是普通文件".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(InstallLock::default()),
        Err(error) => return Err(error.to_string()),
    }
    let bytes =
        std::fs::read(&path).map_err(|error| format!("读取 LeviLamina 锁文件失败: {error}"))?;
    let lock: InstallLock = serde_json::from_slice(&bytes)
        .map_err(|error| format!("解析 LeviLamina 锁文件失败: {error}"))?;
    if lock.format_version == 0 && lock.packages.is_empty() {
        return Ok(InstallLock::default());
    }
    if lock.format_version != 1 {
        return Err(format!("不支持的 LeviLamina 安装记录格式: {}", lock.format_version));
    }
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
            if !safe_locked_path(game_directory, relative_path)?.is_file() {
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

