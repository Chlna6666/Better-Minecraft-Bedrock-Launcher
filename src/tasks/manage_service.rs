use crate::tasks::TaskStage;
use crate::tasks::task_manager::TaskFinishStatus;
use gpui::SharedString;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::core::minecraft::capes::{CapePackInfo, import_pack, list_packs};
use crate::core::minecraft::paths::{GameDataRoot, GamePathOptions};
use crate::core::minecraft::resource_packs::McPackInfo;
use crate::core::minecraft::screenshots::McScreenshotInfo;
use crate::core::minecraft::servers::ExternalServerEntry;
use crate::core::minecraft::skin_packs::McSkinPackInfo;
use crate::core::minecraft::worlds::WorldSummary;
use crate::core::version::settings::VersionConfig;
use crate::core::version::settings::blocking::read_version_config;

use super::runtime::BlockingTaskOptions;
use super::runtime::blocking;

mod gdk_users;
mod scans;
pub use gdk_users::load_gdk_users;
pub(crate) use gdk_users::gdk_users_changed;

#[derive(Clone, Copy)]
pub enum PackKind {
    Resource,
    Behavior,
}

#[derive(Debug)]
pub struct ManagedModInfo {
    pub folder_name: String,
    pub name: String,
    pub file_path: PathBuf,
    pub folder_path: PathBuf,
    pub enabled: bool,
    pub mod_type: String,
    pub version: Option<String>,
    pub inject_delay_ms: u64,
    pub manifest_path: PathBuf,
    pub registration: Option<crate::core::levilamina::PackageRegistration>,
}

#[derive(Deserialize, Serialize)]
struct ModManifest {
    name: String,
    entry: String,
    #[serde(rename = "type")]
    mod_type: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    inject_delay_ms: Option<u64>,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

pub async fn load_version_config(folder_name: String) -> Result<VersionConfig, String> {
    blocking::run(
        BlockingTaskOptions::hidden("读取版本配置"),
        move || {
            // A user can open the library before the initial catalog prewarm finishes.
            // Publish this prefix's known folders before the UI applies its config snapshot.
            #[cfg(target_os = "linux")]
            crate::core::minecraft::paths::prime_wine_folders(&folder_name);
            read_version_config(&folder_name)
        },
    )
    .await
}

pub async fn load_mods(instance: std::sync::Arc<Path>) -> Result<Vec<ManagedModInfo>, String> {
    scans::run("读取 Mod", move || scan_mods(&instance)).await
}

pub async fn load_capes(root: GameDataRoot, lang: String, user: Option<SharedString>) -> Result<Vec<CapePackInfo>, String> {
    scans::run("读取披风包", move || Ok(list_packs(&root, &lang, user.as_deref()))).await
}

pub async fn import_cape(options: GamePathOptions, path: PathBuf) -> Result<PathBuf, String> {
    blocking::run(BlockingTaskOptions::hidden("导入披风包"), move || {
        let installed = import_pack(&options, &path, false)?;
        crate::core::minecraft::assets::notify_paths_changed(vec![installed.clone()]);
        Ok(installed)
    })
    .await
}

pub async fn load_packs(
    kind: PackKind,
    locale_code: String,
    root: GameDataRoot,
    user: Option<SharedString>,
) -> Result<Vec<McPackInfo>, String> {
    scans::run("读取资源包", move || {
        let kind = match kind {
            PackKind::Resource => "resource_packs",
            PackKind::Behavior => "behavior_packs",
        };
        crate::core::minecraft::resource_packs::read_packs_standard(kind, &locale_code, &root, user.as_deref())
            .map_err(|error| format!("读取资源包失败: {error:?}"))
    })
    .await
}

pub async fn load_skin_packs(
    locale_code: String,
    root: GameDataRoot,
    user: Option<SharedString>,
) -> Result<Vec<McSkinPackInfo>, String> {
    scans::run("读取皮肤包", move || {
        crate::core::minecraft::skin_packs::read_skin_packs_standard(&locale_code, &root, user.as_deref())
            .map_err(|error| format!("读取皮肤包失败: {error:?}"))
    })
    .await
}

pub async fn load_worlds(
    root: GameDataRoot,
    user: Option<SharedString>,
    size: bool,
) -> Result<Vec<WorldSummary>, String> {
    scans::run("读取存档", move || {
        crate::core::minecraft::worlds::list(&root, user.as_deref(), size)
            .map_err(|error| format!("读取存档失败: {error:?}"))
    })
    .await
}

pub async fn load_screenshots(
    root: GameDataRoot,
    user: Option<SharedString>,
) -> Result<Vec<McScreenshotInfo>, String> {
    scans::run("读取截图", move || {
        crate::core::minecraft::screenshots::list_screenshots_standard(&root, user.as_deref())
            .map_err(|error| format!("读取截图失败: {error:?}"))
    })
    .await
}

pub async fn load_external_servers(
    root: GameDataRoot,
    user: Option<SharedString>,
) -> Result<Vec<ExternalServerEntry>, String> {
    scans::run("读取服务器", move || {
        crate::core::minecraft::servers::read_external_servers(&root, user.as_deref())
            .map_err(|error| format!("读取服务器失败: {error:?}"))
    })
    .await
}

fn is_bloader_mod_type(kind: &str) -> bool {
    matches!(
        kind,
        "mod-preload" | "mod-native" | "hot-native" | "hot-inject"
    )
}

pub(crate) fn mod_roots(game_dir: &Path) -> [(&'static str, PathBuf); 2] {
    [("bloader", game_dir.join("BLoader").join("mods")), ("shared", game_dir.join("mods"))]
}

fn scan_mods(game_dir: &Path) -> Result<Vec<ManagedModInfo>, String> {
    let registrations = crate::core::levilamina::mod_registration_index(game_dir)?;
    let mut mods = Vec::new();
    for (owner, root) in mod_roots(game_dir) {
        if !root.is_dir() {
            continue;
        }
        let entries = fs::read_dir(&root).map_err(|error| format!("读取 Mod 目录失败: {error}"))?;
        for entry in entries.filter_map(Result::ok) {
            let folder_path = entry.path();
            if !folder_path.is_dir() {
                continue;
            }
            if let Some(record) = registered_mod_manifest(game_dir, &folder_path, owner == "bloader", &registrations) {
                mods.push(record);
            }
        }
    }
    Ok(mods)
}

pub(crate) fn registered_mod_manifest(
    root: &Path,
    folder_path: &Path,
    bloader_root: bool,
    registrations: &crate::core::levilamina::ModRegistrationIndex,
) -> Option<ManagedModInfo> {
    let mut record = mod_manifest(folder_path, bloader_root)?;
    record.registration = registrations.get(root, &record.manifest_path).cloned();
    Some(record)
}

pub(crate) fn mod_manifest(folder_path: &Path, bloader_root: bool) -> Option<ManagedModInfo> {
    // A BLoader-specific descriptor is never registered with
    // LeviLamina's scanner. Its files stay in their original folder.
    let candidates = [
        ("bloader.json", true),
        (".bloader.json", false),
        ("manifest.json", true),
        (".manifest.json", false),
    ];
    let mut selected = None;
    for (name, enabled) in candidates {
        let path = folder_path.join(name);
        if !path.is_file() {
            continue;
        }
        let manifest = match fs::read_to_string(&path)
            .map_err(|error| error.to_string())
            .and_then(|content| {
                serde_json::from_str::<ModManifest>(&content).map_err(|error| error.to_string())
            }) {
            Ok(manifest) => manifest,
            Err(error) => {
                warn!(path = %path.display(), %error, "mod manifest skipped");
                continue;
            }
        };
        let bloader = is_bloader_mod_type(&manifest.mod_type);
        // A bootstrap is not a user Mod and is shown in the
        // LeviLamina installation/version page instead.
        if manifest.mod_type == "preloader-bootstrap" {
            selected = None;
            break;
        }
        if bloader_root && !bloader {
            warn!(path = %path.display(), "foreign Mod type under BLoader root");
            continue;
        }
        if !bloader_root && name.contains("bloader") && !bloader {
            warn!(path = %path.display(), "unsupported BLoader descriptor");
            continue;
        }
        let mod_owner = if bloader {
            if !bloader_root {
                "bloader-shared"
            } else {
                "bloader"
            }
        } else {
            "levilamina"
        };
        selected = Some((enabled, manifest, mod_owner, path));
        break;
    }
    let (enabled, manifest, mod_owner, manifest_path) = selected?;
    Some(ManagedModInfo {
        folder_name: format!("{mod_owner}:{}", folder_path.file_name()?.to_string_lossy()),
        file_path: folder_path.join(&manifest.entry),
        folder_path: folder_path.to_path_buf(),
        enabled,
        name: manifest.name,
        mod_type: manifest.mod_type,
        version: manifest
            .version
            .filter(|version| !version.trim().is_empty()),
        inject_delay_ms: manifest.inject_delay_ms.unwrap_or(0),
        manifest_path,
        registration: None,
    })
}

fn mod_directory(version_folder: &str, mod_id: &str) -> Result<PathBuf, String> {
    let (owner, folder) = mod_id
        .split_once(':')
        .ok_or_else(|| "无效的 Mod 归属标识".to_string())?;
    if version_folder.trim().is_empty()
        || folder.trim().is_empty()
        || folder.contains("..")
        || folder.contains('/')
        || folder.contains('\\')
        || folder.contains(':')
    {
        return Err("无效的 Mod 标识".to_string());
    }
    let game_dir = crate::core::version::locations::directory(version_folder);
    let directory = match owner {
        "bloader" => game_dir.join("BLoader").join("mods").join(folder),
        "bloader-shared" | "levilamina" => game_dir.join("mods").join(folder),
        _ => return Err("未知 Mod 加载器".to_string()),
    };
    if !directory.is_dir() {
        return Err(format!("Mod 目录不存在: {mod_id}"));
    }
    Ok(directory)
}

fn manifest_paths(version_folder: &str, mod_id: &str) -> Result<(PathBuf, PathBuf), String> {
    let dir = mod_directory(version_folder, mod_id)?;
    let has_sidecar = dir.join("bloader.json").is_file() || dir.join(".bloader.json").is_file();
    let base = if (mod_id.starts_with("bloader-shared:") || mod_id.starts_with("bloader:"))
        && has_sidecar
    {
        "bloader.json"
    } else {
        // Older BLoader Mod packages may still have manifest.json before
        // the native loader's one-time metadata normalization.
        "manifest.json"
    };
    let disabled = format!(".{base}");
    Ok((dir.join(base), dir.join(disabled)))
}

fn editable_manifest_path(version_folder: &str, mod_id: &str) -> Result<PathBuf, String> {
    let (enabled, disabled) = manifest_paths(version_folder, mod_id)?;
    if enabled.is_file() {
        return Ok(enabled);
    }
    if disabled.is_file() {
        return Ok(disabled);
    }
    Err(format!("未找到对应 Mod 的启用或禁用清单: {mod_id}"))
}

fn task_path_token(task_id: &str) -> String {
    let mut token = String::with_capacity(task_id.len().min(64));
    for ch in task_id.chars().take(64) {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            token.push(ch);
        } else {
            token.push('_');
        }
    }
    if token.is_empty() {
        "task".to_string()
    } else {
        token
    }
}

fn sibling_transaction_path(path: &Path, task_id: &str, role: &str) -> Result<PathBuf, String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("Manifest 没有父目录: {}", path.display()))?;
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("manifest.json");
    Ok(parent.join(format!(".{name}.bmcb-{role}-{}", task_path_token(task_id))))
}

fn remove_file_if_exists(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("清理临时文件失败 {}: {error}", path.display())),
    }
}

fn ensure_mod_task_active(task_id: &str) -> Result<(), String> {
    if crate::tasks::task_manager::is_cancelled(task_id) {
        Err("Mod 操作已取消".to_string())
    } else {
        Ok(())
    }
}

fn write_manifest_transactionally(
    manifest_path: &Path,
    manifest: &ModManifest,
    task_id: &str,
) -> Result<(), String> {
    let staging = sibling_transaction_path(manifest_path, task_id, "staging")?;
    let backup = sibling_transaction_path(manifest_path, task_id, "backup")?;
    remove_file_if_exists(&staging)?;
    remove_file_if_exists(&backup)?;

    let formatted = serde_json::to_vec_pretty(manifest)
        .map_err(|error| format!("Manifest 序列化失败: {error}"))?;
    let mut staging_file = fs::File::create(&staging)
        .map_err(|error| format!("创建 Manifest staging 失败: {error}"))?;
    if let Err(error) = staging_file.write_all(&formatted) {
        let _ = remove_file_if_exists(&staging);
        return Err(format!("写入 Manifest staging 失败: {error}"));
    }
    if let Err(error) = staging_file.sync_all() {
        let _ = remove_file_if_exists(&staging);
        return Err(format!("刷新 Manifest staging 失败: {error}"));
    }
    drop(staging_file);

    if let Err(error) = ensure_mod_task_active(task_id) {
        let _ = remove_file_if_exists(&staging);
        return Err(error);
    }

    fs::rename(manifest_path, &backup).map_err(|error| {
        let _ = remove_file_if_exists(&staging);
        format!("备份旧 Manifest 失败: {error}")
    })?;

    if let Err(error) = ensure_mod_task_active(task_id) {
        let restore_result = fs::rename(&backup, manifest_path);
        let _ = remove_file_if_exists(&staging);
        return match restore_result {
            Ok(()) => Err(error),
            Err(restore_error) => Err(format!("{error}；恢复旧 Manifest 失败: {restore_error}")),
        };
    }

    if let Err(error) = fs::rename(&staging, manifest_path) {
        let restore_result = fs::rename(&backup, manifest_path);
        let _ = remove_file_if_exists(&staging);
        return match restore_result {
            Ok(()) => Err(format!("提交 Manifest 失败: {error}")),
            Err(restore_error) => Err(format!(
                "提交 Manifest 失败: {error}；恢复旧 Manifest 也失败: {restore_error}"
            )),
        };
    }

    // Atomic rename above is the commit boundary. A late cancellation must not roll back the
    // already complete manifest; only best-effort cleanup remains.
    if let Err(error) = remove_file_if_exists(&backup) {
        warn!(
            path = %backup.display(),
            %error,
            "manifest committed but backup cleanup failed"
        );
    }
    Ok(())
}

fn start_mod_mutation_task<F>(
    title: SharedString,
    detail: String,
    stage: TaskStage,
    operation: F,
) -> Result<String, String>
where
    F: FnOnce(&str) -> Result<String, String> + Send + 'static,
{
    let task_id = crate::tasks::task_manager::create_task(
        crate::tasks::task_manager::TaskOptions::new(title.clone(), stage.clone()).detail(detail),
    )?;
    crate::tasks::task_manager::register_cooperative_cancel(task_id.clone());

    let worker_task_id = task_id.clone();
    let blocking_task_id = task_id.clone();
    let workflow = crate::tasks::runtime::spawn_io(async move {
        crate::tasks::task_manager::reset_progress(&worker_task_id, None, Some(stage.clone()));
        if crate::tasks::task_manager::is_cancelled(&worker_task_id) {
            crate::tasks::task_manager::finish_task(
                &worker_task_id,
                TaskFinishStatus::Cancelled,
                Some("Mod 操作已取消".to_string()),
            );
            return;
        }

        let result =
            crate::tasks::runtime::blocking::run_io(move || operation(blocking_task_id.as_str()))
                .await;

        match result {
            Ok(Ok(message)) => crate::tasks::task_manager::finish_task(
                &worker_task_id,
                TaskFinishStatus::Completed,
                Some(message),
            ),
            Ok(Err(error))
                if crate::tasks::task_manager::is_cancelled(&worker_task_id)
                    && error.contains("已取消") =>
            {
                crate::tasks::task_manager::finish_task(
                    &worker_task_id,
                    TaskFinishStatus::Cancelled,
                    Some(error),
                );
            }
            Ok(Err(error)) => {
                crate::tasks::task_manager::finish_task(
                    &worker_task_id,
                    TaskFinishStatus::Error,
                    Some(error),
                );
            }
            Err(error) => {
                crate::tasks::task_manager::finish_task(
                    &worker_task_id,
                    TaskFinishStatus::Error,
                    Some(error),
                );
            }
        }
    })
    .map_err(|error| {
        crate::tasks::task_manager::finish_task(
            &task_id,
            TaskFinishStatus::Error,
            Some(error.clone()),
        );
        error
    })?;

    let monitor_task_id = task_id.clone();
    let _ = crate::tasks::runtime::spawn_io(async move {
        match workflow.await {
            Ok(()) => {
                let unfinished = crate::tasks::task_manager::snapshot_arc(&monitor_task_id)
                    .is_some_and(|snapshot| !snapshot.is_terminal());
                if unfinished {
                    let status = if crate::tasks::task_manager::is_cancelled(&monitor_task_id) {
                        TaskFinishStatus::Cancelled
                    } else {
                        TaskFinishStatus::Error
                    };
                    crate::tasks::task_manager::finish_task(
                        &monitor_task_id,
                        status,
                        Some("Mod 任务未正确收尾".to_string()),
                    );
                }
            }
            Err(error) => {
                let status = if crate::tasks::task_manager::is_cancelled(&monitor_task_id) {
                    TaskFinishStatus::Cancelled
                } else {
                    TaskFinishStatus::Error
                };
                crate::tasks::task_manager::finish_task(
                    &monitor_task_id,
                    status,
                    Some(format!("Mod 任务异常结束: {error}")),
                );
            }
        }
    });

    Ok(task_id)
}

pub fn start_set_mod_enabled(
    version_folder: String,
    mod_id: String,
    enabled: bool,
) -> Result<String, String> {
    let detail = format!("{version_folder} · {mod_id}");
    start_mod_mutation_task(
        if enabled {
            t!("TaskTitle.enable_mod")
        } else {
            t!("TaskTitle.disable_mod")
        },
        detail,
        TaskStage::UPDATING_MOD_STATE,
        move |task_id| {
            let (enabled_path, disabled_path) = manifest_paths(&version_folder, &mod_id)?;
            let game_dir = crate::core::version::locations::directory(&version_folder);
            let _instance_guard = match crate::core::levilamina::set_registered_mod_enabled(
                &game_dir, &enabled_path, &disabled_path, enabled, task_id,
            )? {
                crate::core::levilamina::ModRemoval::Registered(_) => {
                    return Ok(if enabled { "Mod 已启用" } else { "Mod 已禁用" }.to_string());
                }
                crate::core::levilamina::ModRemoval::Unregistered(guard) => guard,
            };

            if enabled {
                if enabled_path.exists() {
                    return Ok("Mod 已启用".to_string());
                }
                if !disabled_path.exists() {
                    return Err("未找到 .manifest.json，无法启用".to_string());
                }
                ensure_mod_task_active(task_id)?;
                fs::rename(&disabled_path, &enabled_path)
                    .map_err(|error| format!("启用 Mod 失败: {error}"))?;
                return Ok("Mod 已启用".to_string());
            }

            if disabled_path.exists() {
                if enabled_path.exists() {
                    ensure_mod_task_active(task_id)?;
                    let trash = sibling_transaction_path(&enabled_path, task_id, "trash")?;
                    remove_file_if_exists(&trash)?;
                    fs::rename(&enabled_path, &trash)
                        .map_err(|error| format!("提交禁用 Mod 状态失败: {error}"))?;
                    if let Err(error) = remove_file_if_exists(&trash) {
                        warn!(path = %trash.display(), %error, "disabled Mod cleanup failed");
                    }
                }
                return Ok("Mod 已禁用".to_string());
            }

            if !enabled_path.exists() {
                return Err("未找到 manifest.json，无法禁用".to_string());
            }
            ensure_mod_task_active(task_id)?;
            fs::rename(&enabled_path, &disabled_path)
                .map_err(|error| format!("禁用 Mod 失败: {error}"))?;
            Ok("Mod 已禁用".to_string())
        },
    )
}

pub fn start_update_mod_settings(
    version_folder: String,
    mod_id: String,
    mod_type: String,
    inject_delay_ms: Option<u64>,
) -> Result<String, String> {
    if !mod_id.starts_with("bloader:") && !mod_id.starts_with("bloader-shared:") {
        return Err("LeviLamina Mod 的类型由 LeviLamina 管理，不能改写为 BLoader 类型".to_string());
    }
    if !matches!(
        mod_type.trim(),
        "mod-native" | "mod-preload" | "hot-native" | "hot-inject"
    ) {
        return Err(format!("无效的 BLoader Mod 类型: {mod_type}"));
    }
    let detail = format!("{version_folder} · {mod_id}");
    start_mod_mutation_task(
        t!("TaskTitle.update_mod_config"),
        detail,
        TaskStage::UPDATING_MOD_MANIFEST,
        move |task_id| {
            let manifest_path = editable_manifest_path(&version_folder, &mod_id)?;
            let content = fs::read_to_string(&manifest_path)
                .map_err(|error| format!("读取 Manifest 失败: {error}"))?;
            let mut manifest: ModManifest = serde_json::from_str(&content)
                .map_err(|error| format!("Manifest 解析失败: {error}"))?;
            manifest.mod_type = mod_type.trim().to_string();
            if let Some(inject_delay_ms) = inject_delay_ms {
                manifest.inject_delay_ms = Some(inject_delay_ms);
            }
            write_manifest_transactionally(&manifest_path, &manifest, task_id)?;
            Ok("Mod 配置已更新".to_string())
        },
    )
}

pub fn start_set_mod_inject_delay(
    version_folder: String,
    mod_id: String,
    inject_delay_ms: u64,
) -> Result<String, String> {
    let detail = format!("{version_folder} · {mod_id}");
    start_mod_mutation_task(
        t!("TaskTitle.update_mod_inject_delay"),
        detail,
        TaskStage::UPDATING_MOD_MANIFEST,
        move |task_id| {
            let manifest_path = editable_manifest_path(&version_folder, &mod_id)?;
            let content = fs::read_to_string(&manifest_path)
                .map_err(|error| format!("读取 Manifest 失败: {error}"))?;
            let mut manifest: ModManifest = serde_json::from_str(&content)
                .map_err(|error| format!("Manifest 解析失败: {error}"))?;
            manifest.inject_delay_ms = Some(inject_delay_ms);
            write_manifest_transactionally(&manifest_path, &manifest, task_id)?;
            Ok("Mod 注入延迟已更新".to_string())
        },
    )
}

fn rollback_staged_mod_directories(staged: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let mut errors = Vec::new();
    for (original, tombstone) in staged.iter().rev() {
        if !tombstone.exists() {
            continue;
        }
        if original.exists() {
            errors.push(format!("无法回滚 {}：原路径已重新出现", original.display()));
            continue;
        }
        if let Err(error) = fs::rename(tombstone, original) {
            errors.push(format!("恢复 {} 失败: {error}", original.display()));
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("；"))
    }
}

pub fn start_delete_mods_task(
    version_folder: String,
    mod_ids: Vec<String>,
) -> Result<String, String> {
    if mod_ids.is_empty() {
        return Err("没有选择要删除的 Mod".to_string());
    }
    let detail = format!("{version_folder} · {} 个 Mod", mod_ids.len());

    start_mod_mutation_task(
        t!("TaskTitle.delete_mod"),
        detail,
        TaskStage::DELETING_MODS,
        move |task_id| {
            let mut targets = Vec::with_capacity(mod_ids.len());
            for mod_id in &mod_ids {
                let path = mod_directory(&version_folder, mod_id)?;
                if !targets.contains(&path) {
                    targets.push(path);
                }
            }

            let game_dir = crate::core::version::locations::directory(&version_folder);
            let _instance_guard = match crate::core::levilamina::remove_registered_mods(
                &game_dir, &targets, task_id,
            )? {
                crate::core::levilamina::ModRemoval::Registered(count) => {
                    return Ok(format!("已卸载 {count} 个 Lip 包"));
                }
                crate::core::levilamina::ModRemoval::Unregistered(guard) => guard,
            };
            let mut planned = Vec::with_capacity(targets.len());
            for (index, target) in targets.iter().enumerate() {
                let parent = target
                    .parent()
                    .ok_or_else(|| format!("Mod 目录没有父目录: {}", target.display()))?;
                let name = target
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or("mod");
                let tombstone = parent.join(format!(
                    ".{name}.bmcb-delete-{}-{index}",
                    task_path_token(task_id)
                ));
                if tombstone.exists() {
                    return Err(format!("Mod 删除暂存目录已存在: {}", tombstone.display()));
                }
                planned.push((target.clone(), tombstone));
            }

            let mut staged: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(planned.len());
            for (target, tombstone) in planned {
                if let Err(error) = ensure_mod_task_active(task_id) {
                    if let Err(rollback_error) = rollback_staged_mod_directories(&staged) {
                        return Err(format!("{error}；{rollback_error}"));
                    }
                    return Err(error);
                }

                if let Err(error) = fs::rename(&target, &tombstone) {
                    let rollback_error = rollback_staged_mod_directories(&staged).err();
                    return Err(match rollback_error {
                        Some(rollback_error) => format!(
                            "暂存 Mod 删除失败 {}: {error}；{rollback_error}",
                            target.display()
                        ),
                        None => format!("暂存 Mod 删除失败 {}: {error}", target.display()),
                    });
                }
                staged.push((target, tombstone));
            }

            // All canonical Mod directories have been atomically removed from view. This is the
            // commit boundary; ignore late cancellation and finish tombstone cleanup.
            for (_, tombstone) in &staged {
                fs::remove_dir_all(tombstone).map_err(|error| {
                    format!("清理 Mod 删除暂存目录失败 {}: {error}", tombstone.display())
                })?;
            }

            Ok(format!("已删除 {} 个 Mod", staged.len()))
        },
    )
}
