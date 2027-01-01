use crate::tasks::TaskStage;
use crate::tasks::task_manager::TaskFinishStatus;
use anyhow::{Context as _, Result};
use gpui::SharedString;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tracing::debug;

use crate::core::version::launch_versions::{self, LaunchVersionEntry};
use super::locations;

// Directory discovery is blocking filesystem work. A small catalog can finish
// on the same already-running I/O executor rather than creating every Rayon
// worker before the first window is presented. Larger catalogs still use the
// application CPU pool for PE/resource and manifest parsing.
const SERIAL_CATALOG_LIMIT: usize = 4;

enum CatalogPlan {
    Ready(Vec<LaunchVersionEntry>),
    Parallel(Vec<PathBuf>),
}

fn authoritative_paths(paths: impl IntoIterator<Item = PathBuf>,
    directory: impl Fn(&str) -> PathBuf,
) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    paths.into_iter().filter(|path| {
        path.file_name().and_then(|name| name.to_str())
            .is_some_and(|folder| directory(folder) == *path)
            && seen.insert(path.clone())
    }).collect()
}

fn discover_catalog_paths() -> Result<Vec<PathBuf>> {
    let started_at = Instant::now();
    let default = locations::default_root();
    let mut paths = if default.try_exists()? {
        super::installed::discover(&default)?
    } else { Vec::new() };
    let legacy = locations::legacy_root().filter(|root| *root != default && root.is_dir());
    if let Some(root) = &legacy {
        paths.extend(super::installed::discover(root)?);
    }
    // Refresh the registry before resolving authoritative ownership. Missing,
    // symlinked, or shadowed paths are excluded before expensive PE parsing.
    let registered = locations::registered()?;
    let paths = if legacy.is_none() && registered.is_empty() {
        // The default root alone cannot contain duplicates or shadowed entries.
        // It will still be validated immediately before publication.
        paths
    } else {
        paths.extend(registered.into_iter().filter(|path| {
            fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
        }));
        authoritative_paths(paths, locations::directory)
    };
    tracing::info!(entries = paths.len(), elapsed_ms = started_at.elapsed().as_millis(),
        "本地版本目录枚举完成");
    Ok(paths)
}

fn validate_catalog_ownership(versions: &mut Vec<LaunchVersionEntry>) {
    // A catalog mutation can race discovery and parsing. Re-check ownership
    // just before publishing, as the former full scan did.
    versions.retain(|version| {
        locations::directory(&version.folder) == Path::new(version.path.as_ref())
    });
}

pub async fn list() -> Result<Vec<LaunchVersionEntry>> {
    let plan = crate::tasks::runtime::blocking::run_io(|| {
        let paths = discover_catalog_paths()?;
        if paths.len() <= SERIAL_CATALOG_LIMIT {
            let mut versions = super::installed::scan_discovered_serial(&paths);
            validate_catalog_ownership(&mut versions);
            Ok::<_, anyhow::Error>(CatalogPlan::Ready(load_statistics_sync(versions)))
        } else {
            Ok(CatalogPlan::Parallel(paths))
        }
    }).await.map_err(anyhow::Error::msg)??;
    match plan {
        CatalogPlan::Ready(versions) => Ok(versions),
        CatalogPlan::Parallel(paths) => {
            let versions = crate::tasks::runtime::run_cpu(move || {
                let mut versions = super::installed::scan_locations(&paths);
                validate_catalog_ownership(&mut versions);
                versions
            }).await.map_err(anyhow::Error::msg)?;
            load_statistics(versions).await
        }
    }
}

pub(crate) async fn list_changed(paths: &BTreeSet<PathBuf>) -> Result<Vec<LaunchVersionEntry>> {
    let paths = paths.iter().cloned().collect::<Vec<_>>();
    let versions = crate::tasks::runtime::run_cpu(move || {
        let paths = paths
            .into_iter()
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|folder| locations::directory(folder) == *path)
            })
            .collect::<Vec<_>>();
        super::installed::scan_locations(&paths)
    })
    .await
    .map_err(anyhow::Error::msg)?;
    load_statistics(versions).await
}

fn load_statistics_sync(mut versions: Vec<LaunchVersionEntry>) -> Vec<LaunchVersionEntry> {
    for version in &mut versions {
        match crate::core::version::game_info::load(Path::new(version.path.as_ref())) {
            Ok(game_info) => version.game_info = Arc::new(game_info),
            Err(error) => {
                Arc::make_mut(&mut version.game_info).load_failed = true;
                tracing::warn!(folder = %version.folder, %error, "failed to load game statistics");
            }
        }
    }
    launch_versions::sort(&mut versions);
    versions
}

async fn load_statistics(versions: Vec<LaunchVersionEntry>) -> Result<Vec<LaunchVersionEntry>> {
    if versions.is_empty() {
        return Ok(versions);
    }
    crate::tasks::runtime::blocking::run_io(move || load_statistics_sync(versions))
        .await
        .map_err(anyhow::Error::msg)
}

enum VersionMutationOutcome {
    Completed(String),
}

pub(super) fn validate_version_folder_component(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('\\')
        || value
            .chars()
            .any(|ch| matches!(ch, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return Err("无效的版本目录名称".to_string());
    }
    Ok(value.to_string())
}

fn version_task_token(task_id: &str) -> String {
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

fn ensure_version_task_active(task_id: &str) -> Result<(), String> {
    if crate::tasks::task_manager::is_cancelled(task_id) {
        Err("版本操作已取消".to_string())
    } else {
        Ok(())
    }
}

fn start_version_mutation_task<F>(
    title: SharedString,
    detail: String,
    stage: TaskStage,
    operation: F,
) -> Result<String, String>
where
    F: FnOnce(&str) -> Result<VersionMutationOutcome, String> + Send + 'static,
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
                Some("版本操作已取消".to_string()),
            );
            return;
        }

        let result =
            crate::tasks::runtime::blocking::run_io(move || operation(blocking_task_id.as_str()))
                .await;

        match result {
            Ok(Ok(VersionMutationOutcome::Completed(message))) => {
                crate::tasks::task_manager::finish_task(
                    &worker_task_id,
                    TaskFinishStatus::Completed,
                    Some(message),
                );
            }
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
    if let Err(error) = crate::tasks::runtime::spawn_io(async move {
        match workflow.await {
            Ok(()) => {
                let unfinished = crate::tasks::task_manager::snapshot_arc(&monitor_task_id)
                    .is_some_and(|snapshot| !snapshot.is_terminal());
                if unfinished {
                    let status = if crate::tasks::task_manager::is_cancelled(&monitor_task_id) {
                        crate::tasks::task_manager::TaskFinishStatus::Cancelled
                    } else {
                        crate::tasks::task_manager::TaskFinishStatus::Error
                    };
                    crate::tasks::task_manager::finish_task(
                        &monitor_task_id,
                        status,
                        Some("版本任务未正确收尾".to_string()),
                    );
                }
            }
            Err(error) => {
                let status = if crate::tasks::task_manager::is_cancelled(&monitor_task_id) {
                    crate::tasks::task_manager::TaskFinishStatus::Cancelled
                } else {
                    crate::tasks::task_manager::TaskFinishStatus::Error
                };
                crate::tasks::task_manager::finish_task(
                    &monitor_task_id,
                    status,
                    Some(format!("版本任务异常结束: {error}")),
                );
            }
        }
    }) {
        crate::tasks::task_manager::finish_task(
            &task_id,
            TaskFinishStatus::Error,
            Some(error.clone()),
        );
        return Err(error);
    }

    Ok(task_id)
}

pub fn start_delete_version_task(folder_name: String) -> Result<String, String> {
    let folder_name = validate_version_folder_component(&folder_name)?;
    let detail = folder_name.clone();

    start_version_mutation_task(
        t!("TaskTitle.delete_version"),
        detail,
        TaskStage::DELETING_VERSION,
        move |task_id| {
            let version_dir = locations::directory(&folder_name);
            if !version_dir.is_dir() {
                return Err(format!("版本目录不存在: {}", version_dir.display()));
            }

            ensure_version_task_active(task_id)?;
            let tombstone = version_dir.with_file_name(format!(
                ".{}.bmcb-delete-{}",
                folder_name,
                version_task_token(task_id)
            ));
            if tombstone.exists() {
                return Err(format!("删除暂存目录已存在: {}", tombstone.display()));
            }

            let started_at = Instant::now();
            fs::rename(&version_dir, &tombstone).map_err(|error| {
                format!(
                    "提交版本删除失败: {} -> {} ({error})",
                    version_dir.display(),
                    tombstone.display()
                )
            })?;
            if let Err(error) = locations::relocate(&folder_name, None) {
                fs::rename(&tombstone, &version_dir).map_err(|rollback| {
                    format!("无法保存实例登记：{error}，恢复目录失败：{rollback}")
                })?;
                return Err(error.to_string());
            }

            super::installed::metadata::relocate(&version_dir, None);
            super::catalog_events::notify_local_versions_changed([version_dir]);
            // Rename is the delete commit boundary. From this point cancellation cannot leave the
            // canonical version half-present; finish tombstone cleanup before publishing terminal.
            fs::remove_dir_all(&tombstone)
                .with_context(|| format!("清理已删除版本暂存目录失败: {}", tombstone.display()))
                .map_err(|error| error.to_string())?;

            debug!(
                folder = %folder_name,
                elapsed = ?started_at.elapsed(),
                "版本删除事务完成"
            );
            Ok(VersionMutationOutcome::Completed("版本已删除".to_string()))
        },
    )
}

pub fn start_rename_version_task(old_name: String, new_name: String) -> Result<String, String> {
    let old_name = validate_version_folder_component(&old_name)?;
    let new_name = validate_version_folder_component(&new_name)?;
    if old_name == new_name {
        return Err("新旧版本目录名称相同".to_string());
    }
    let detail = format!("{old_name} → {new_name}");

    start_version_mutation_task(
        t!("TaskTitle.rename_version"),
        detail,
        TaskStage::RENAMING_VERSION,
        move |task_id| {
            let old_dir = locations::directory(&old_name);
            let new_dir = old_dir.with_file_name(&new_name);
            if !old_dir.is_dir() {
                return Err(format!("原版本目录不存在: {}", old_dir.display()));
            }
            if locations::exists(&new_name).map_err(|error| error.to_string())? || new_dir.exists()
            {
                return Err(format!("已存在同名的游戏实例: {new_name}"));
            }

            ensure_version_task_active(task_id)?;
            fs::rename(&old_dir, &new_dir).map_err(|error| {
                format!(
                    "重命名版本目录失败: {} -> {} ({error})",
                    old_dir.display(),
                    new_dir.display()
                )
            })?;
            if let Err(error) = locations::relocate(&old_name, Some((&new_name, &new_dir))) {
                fs::rename(&new_dir, &old_dir).map_err(|rollback| {
                    format!("无法保存实例登记：{error}，恢复目录失败：{rollback}")
                })?;
                return Err(error.to_string());
            }

            super::installed::metadata::relocate(&old_dir, Some(&new_dir));
            super::catalog_events::notify_local_versions_changed([old_dir, new_dir]);
            // Directory rename is the atomic commit point. Late cancellation reports the committed
            // result instead of attempting a second rename rollback.
            Ok(VersionMutationOutcome::Completed(format!(
                "版本已重命名为 {new_name}"
            )))
        },
    )
}

#[cfg(test)]
mod startup_catalog_tests {
    use super::*;

    #[test]
    fn discovery_skips_shadowed_paths_and_deduplicates_before_parsing() {
        let root = std::env::temp_dir().join("catalog-test");
        let default = root.join("default/shadow");
        let legacy = root.join("legacy/shadow");
        let registered = root.join("registered/shadow");
        let other = root.join("default/other");
        let candidates = vec![default, legacy, registered.clone(), registered.clone(), other.clone()];
        let resolved = authoritative_paths(candidates, |folder| match folder {
            "shadow" => registered.clone(), "other" => other.clone(),
            _ => unreachable!("unexpected catalog entry"),
        });
        assert_eq!(resolved, vec![registered, other]);
    }
}
