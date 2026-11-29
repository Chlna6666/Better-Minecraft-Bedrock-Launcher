use crate::core::minecraft::appx::utils::{
    find_any_game_executable, read_executable_product_version, read_identity,
};
use crate::core::version::launch_versions::LaunchVersionEntry;
use anyhow::{Context as _, Result};
use rayon::prelude::*;
use std::fs::DirEntry;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use tracing::{debug, info};

use super::platform::is_win32_version;

fn determine_kind_from_version(version: &str) -> &'static str {
    if is_win32_version(version) {
        "GDK"
    } else {
        "UWP"
    }
}

fn read_appx_version_entry(entry: DirEntry, root: &Path) -> Option<LaunchVersionEntry> {
    let file_type = match entry.file_type() {
        Ok(file_type) => file_type,
        Err(error) => {
            debug!("获取文件类型失败: {}", error);
            return None;
        }
    };

    if !file_type.is_dir() {
        debug!("跳过非目录: {:?}", entry.path());
        return None;
    }

    let path = entry.path();
    let folder = match entry.file_name().into_string() {
        Ok(folder) => folder,
        Err(_) => return None,
    };

    let display_path = absolute_display_path(root, &path);
    let executable_path = match find_any_game_executable(&path) {
        Some(executable_path) => executable_path,
        None => {
            debug!("跳过无效版本目录（缺少 exe）: {}", path.display());
            return None;
        }
    };

    let manifest_result = read_identity(&path);
    let pe_result = read_executable_product_version(&executable_path);

    let (name, manifest_version) = match manifest_result {
        Ok(identity) => identity,
        Err(error) => {
            debug!(
                "manifest 解析失败，跳过目录: dir={}, exe={}, error={}",
                path.display(),
                executable_path.display(),
                error
            );
            return None;
        }
    };

    let pe_version = match pe_result {
        Ok(Some(version)) => Some(version),
        Ok(None) => None,
        Err(error) => {
            debug!(
                "PE 版本解析失败，使用 manifest 版本: dir={}, exe={}, identity={}, manifest_version={}, error={}",
                path.display(),
                executable_path.display(),
                name,
                manifest_version,
                error
            );
            None
        }
    };

    let manifest_version: Arc<str> = Arc::from(manifest_version);
    let product_version_log = pe_version.as_deref().unwrap_or("-");
    let version_kind_source = pe_version.as_deref().unwrap_or(manifest_version.as_ref());
    let kind = determine_kind_from_version(version_kind_source);
    debug!(
        "版本条目解析成功: dir={}, exe={}, identity={}, manifest_version={}, product_version={}, kind={}",
        path.display(),
        executable_path.display(),
        name,
        manifest_version,
        product_version_log,
        kind
    );

    let version = match pe_version {
        Some(product_version) => Arc::<str>::from(product_version),
        None => manifest_version.clone(),
    };

    Some(LaunchVersionEntry {
        folder: Arc::<str>::from(folder),
        name: Arc::<str>::from(name),
        version,
        manifest_version,
        path: Arc::<str>::from(display_path),
        kind: Arc::<str>::from(kind),
        custom_icon_path: crate::core::version::icons::custom_version_icon_path(&path)
            .map(|icon_path| Arc::<str>::from(icon_path.to_string_lossy().into_owned())),
        mod_loaders: Arc::from(
            crate::core::minecraft::mod_loaders::detect_installed_mod_loaders(&path),
        ),
        game_info: Default::default(),
    })
}

fn absolute_display_path(root: &Path, path: &Path) -> String {
    if path.is_absolute() {
        return path.to_string_lossy().into_owned();
    }

    root.join(path).to_string_lossy().into_owned()
}

pub async fn list(folder: &Path) -> Result<Vec<LaunchVersionEntry>> {
    let folder = folder.to_path_buf();
    crate::tasks::runtime::run_cpu(move || scan(&folder))
        .await
        .map_err(anyhow::Error::msg)?
}

/// 在应用专用 CPU 池上扫描版本目录。
///
/// 调用方必须通过 [`crate::tasks::runtime::run_cpu`]（或 `install_cpu`）进入：`scan` 内部的
/// `into_par_iter` 依赖 rayon 的当前池，这样才会复用 `bmcbl-cpu-*`，不会新建全局 rayon 池。
/// 扫描不会占用 tokio 阻塞池，因此下载或解压占满阻塞线程时仍能完成。
pub(crate) fn scan(folder: &Path) -> Result<Vec<LaunchVersionEntry>> {
    let _ui_io = crate::utils::ui_thread::blocking_scope("installed::scan");
    let start = Instant::now();
    debug!("开始读取目录: {}", folder.display());

    let read_dir = std::fs::read_dir(folder)
        .with_context(|| format!("读取版本目录失败: {}", folder.display()))?;

    let entries = read_dir
        .filter_map(|entry| match entry {
            Ok(entry) => Some(Ok(entry)),
            Err(error) => Some(Err(error)),
        })
        .collect::<std::io::Result<Vec<_>>>()
        .context("遍历版本目录失败")?;
    let enumerated = start.elapsed();
    let entry_count = entries.len();
    let concurrency = num_cpus::get().max(1);
    let versions = entries
        .into_par_iter()
        .filter_map(|entry| read_appx_version_entry(entry, folder))
        .collect::<Vec<_>>();

    info!(
        entries = entry_count,
        versions = versions.len(),
        enumerate_ms = enumerated.as_secs_f64() * 1000.0,
        parse_ms = (start.elapsed() - enumerated).as_secs_f64() * 1000.0,
        concurrency,
        "版本目录扫描完成"
    );
    Ok(versions)
}

#[cfg(test)]
mod tests {
    use super::list;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn version_scan_does_not_wait_for_tokio_blocking_pool() {
        crate::tasks::runtime::initialize_app_runtime()
            .expect("application runtime should initialize");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(1)
            .enable_time()
            .build()
            .expect("test runtime should build");
        let (blocking_started_sender, blocking_started_receiver) = mpsc::channel();
        let (release_blocking_sender, release_blocking_receiver) = mpsc::channel();
        let blocker = runtime.spawn_blocking(move || {
            blocking_started_sender
                .send(())
                .expect("test should observe blocking worker startup");
            release_blocking_receiver
                .recv()
                .expect("test should release blocking worker");
        });
        blocking_started_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("blocking worker should be occupied");

        let test_dir = std::env::temp_dir().join(format!(
            "bmcbl-version-scan-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&test_dir).expect("test directory should be created");
        let result = runtime.block_on(async {
            tokio::time::timeout(Duration::from_millis(500), list(&test_dir)).await
        });

        release_blocking_sender
            .send(())
            .expect("blocking worker should be released");
        runtime
            .block_on(blocker)
            .expect("blocking worker should finish");
        std::fs::remove_dir_all(&test_dir).expect("test directory should be removed");

        assert!(
            result
                .expect("version scan should bypass blocking pool")
                .expect("version scan should complete")
                .is_empty()
        );
    }
}
