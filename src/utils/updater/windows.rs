use super::UpdateArgs;
use crate::downloads::manager::{DownloadOptions, DownloadRequest, DownloaderManager};
use crate::http::proxy::clients::client;
use crate::result::CoreResult;
use crate::tasks::TaskStage;
use crate::tasks::task_manager::{
    TaskFinishStatus, TaskOptions, create_task, finish_task, is_cancelled,
    register_cooperative_cancel, reset_progress, set_task_message,
};
use crate::utils::file_ops;
use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tracing::{error, info};

pub async fn update(args: UpdateArgs) -> Result<serde_json::Value, String> {
    let url = args.url;
    let filename_hint = args.filename_hint;

    let target_exe_path = args.target_exe_path.unwrap_or_else(|| "".to_string());
    let timeout_secs = args.timeout_secs.unwrap_or(60u64);
    let auto_quit = args.auto_quit.unwrap_or(true);

    let mut options = TaskOptions::new(
        t!("TaskTitle.download_update").to_string(),
        TaskStage::READY,
    );
    if let Some(task_id) = args.task_id {
        options = options.id(task_id);
    }
    if let Some(filename) = filename_hint.clone() {
        options = options.detail(filename);
    }
    let task_id = create_task(options)?;
    register_cooperative_cancel(task_id.clone());

    info!("开始下载并应用：url={} task_id={}", url, task_id);

    let downloads_dir = file_ops::update_downloads_dir();
    if let Err(e) = fs::create_dir_all(&downloads_dir) {
        let message = format!("创建下载目录失败：{}", e);
        error!("{message}");
        return Err(fail_update_task(&task_id, message));
    }

    let fname = filename_hint.unwrap_or_else(|| {
        url.split('/')
            .last()
            .map(|s| s.to_string())
            .unwrap_or_else(|| "download.bin".to_string())
    });
    let meta = args
        .windows_update
        .filter(|m| m.accepts(&fname))
        .ok_or_else(|| fail_update_task(&task_id, "缺少有效的 Windows 更新包信息".to_string()))?;
    let download = tempfile::Builder::new()
        .prefix("update-")
        .tempdir_in(&downloads_dir)
        .map_err(|e| fail_update_task(&task_id, e.to_string()))?;
    let target = download.path().join(&fname);
    info!("保存为：{}", target.display());

    let client =
        client().map_err(|e| fail_update_task(&task_id, format!("构建 HTTP 客户端失败：{}", e)))?;
    let manager = DownloaderManager::with_client(client);
    let download_urls =
        crate::github::configured_download_urls(&url).map_err(|e| fail_update_task(&task_id, e))?;
    info!(
        source_url = %url,
        candidate_count = download_urls.len(),
        "更新包使用统一 GitHub 下载候选链"
    );

    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("User-Agent", "BMCBL-Updater".parse().unwrap());

    let options = DownloadOptions {
        headers: Some(headers),
        ..Default::default()
    };
    let request = DownloadRequest::new(&task_id, download_urls, target.clone()).options(options);
    let res = manager.download(&request).await;

    let bytes_len = match res {
        Ok(CoreResult::Success(_)) => {
            let bytes_len = fs::metadata(&target)
                .map_err(|e| fail_update_task(&task_id, format!("获取文件大小失败：{}", e)))?
                .len();
            reset_progress(&task_id, None, Some(TaskStage::PREPARING_UPDATE));
            set_task_message(&task_id, Some("更新包已下载，正在准备更新程序".to_string()));
            bytes_len
        }
        Ok(CoreResult::Cancelled) => {
            info!("下载任务已取消：{}", task_id);
            let _ = fs::remove_file(&target);
            finish_task(
                &task_id,
                TaskFinishStatus::Cancelled,
                Some("下载已取消".into()),
            );
            return Ok(serde_json::json!({
                "cancelled": true,
                "task_id": task_id
            }));
        }
        Ok(CoreResult::Error(err)) => {
            finish_task(
                &task_id,
                TaskFinishStatus::Error,
                Some(format!("{:?}", err)),
            );
            let _ = fs::remove_file(&target);
            return Err(format!("下载失败：{:?}", err));
        }
        Err(e) => {
            finish_task(&task_id, TaskFinishStatus::Error, Some(format!("{:?}", e)));
            let _ = fs::remove_file(&target);
            return Err(format!("下载错误：{:?}", e));
        }
    };

    info!("下载完成：{} bytes", bytes_len);

    if is_cancelled(&task_id) {
        let _ = fs::remove_file(&target);
        finish_task(
            &task_id,
            TaskFinishStatus::Cancelled,
            Some("更新已取消".into()),
        );
        return Ok(serde_json::json!({
            "cancelled": true,
            "task_id": task_id
        }));
    }

    let dst = if target_exe_path.trim().is_empty() {
        std::env::current_exe()
            .map_err(|e| fail_update_task(&task_id, format!("获取当前 exe 失败：{}", e)))?
    } else {
        normalize_file_arg(&target_exe_path)
            .map_err(|e| fail_update_task(&task_id, format!("处理目标路径失败：{}", e)))?
    };

    let package = target.clone();
    let destination = dst.clone();
    let staged =
        crate::tasks::runtime::blocking::run_archive(move || meta.stage(&package, &destination))
            .await
            .map_err(|e| fail_update_task(&task_id, e.to_string()))?
            .map_err(|e| fail_update_task(&task_id, format!("更新包校验失败: {e}")))?;
    // No longer retain the compressed download alongside both executable copies.
    drop(download);
    let src = staged.path().to_path_buf();
    let exe = std::env::current_exe()
        .map_err(|e| fail_update_task(&task_id, format!("获取 current_exe 失败：{}", e)))?;
    let exe_str = exe.to_string_lossy().to_string();

    info!(
        "[rust] download_and_apply called: exe='{}' src='{}' dst='{}' timeout={} auto_quit={}",
        exe_str,
        src.display(),
        dst.display(),
        timeout_secs,
        auto_quit
    );

    let updater_filename = format!("updater_runner_{}.exe", std::process::id());
    let updater_path = downloads_dir.join(&updater_filename);

    let _ = std::fs::remove_file(&updater_path);

    std::fs::copy(&exe, &updater_path).map_err(|e| {
        fail_update_task(
            &task_id,
            format!(
                "复制 updater 可执行失败：{} -> {} : {}",
                exe.display(),
                updater_path.display(),
                e
            ),
        )
    })?;

    if is_cancelled(&task_id) {
        let _ = fs::remove_file(&updater_path);
        let _ = fs::remove_file(&target);
        finish_task(
            &task_id,
            TaskFinishStatus::Cancelled,
            Some("更新已取消".into()),
        );
        return Ok(serde_json::json!({
            "cancelled": true,
            "task_id": task_id
        }));
    }

    // Drop the writer before starting the child (Windows image sharing).
    let stage = staged
        .into_temp_path()
        .keep()
        .map_err(|e| fail_update_task(&task_id, e.to_string()))?;
    set_task_message(&task_id, Some("正在启动更新程序".to_string()));
    let child = Command::new(updater_path.clone())
        .arg("--updater")
        .arg(&src)
        .arg(&dst)
        .arg(timeout_secs.to_string())
        .spawn()
        .map_err(|e| {
            let _ = fs::remove_file(stage);
            let _ = fs::remove_file(&updater_path);
            fail_update_task(&task_id, format!("启动更新子进程失败：{e}"))
        })?;

    info!(
        "已启动更新子进程 pid={} (updater bin: {})",
        child.id(),
        updater_path.display()
    );
    finish_task(
        &task_id,
        TaskFinishStatus::Completed,
        Some(format!("更新程序已启动 (pid={})", child.id())),
    );

    if auto_quit {
        let delay_ms = 300u64;
        info!(
            "scheduling process exit in {} ms (pid {})",
            delay_ms,
            std::process::id()
        );
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay_ms));
            std::process::exit(0);
        });
    }

    Ok(serde_json::json!({
        "launched": true,
        "pid": child.id(),
        "bytes": bytes_len,
        "src": src.to_string_lossy(),
        "dst": dst.to_string_lossy(),
        "task_id": task_id
    }))
}

fn fail_update_task(task_id: &str, message: String) -> String {
    finish_task(task_id, TaskFinishStatus::Error, Some(message.clone()));
    message
}

/// 规范化路径 / file:// 前缀处理
fn normalize_file_arg(s: &str) -> Result<PathBuf> {
    let mut t = s.trim().to_string();
    if t.starts_with("file://") {
        t = t.trim_start_matches("file://").to_string();
        if cfg!(windows) && t.starts_with('/') {
            if t.chars().nth(2) == Some(':') {
                t = t.trim_start_matches('/').to_string();
            }
        }
    }
    let p = match Path::new(&t).canonicalize() {
        Ok(pathbuf) => pathbuf,
        Err(_) => PathBuf::from(t),
    };
    Ok(p)
}
