use crate::core::minecraft::appx::utils::find_any_game_executable;
use crate::core::version::launch_versions::LaunchVersionEntry;
use anyhow::{Context as _, Result};
use rayon::prelude::*;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use tracing::{debug, info};

use super::platform::is_win32_version;

pub(super) mod metadata;

#[cfg(windows)]
pub(crate) fn contains_instance(root: &Path) -> bool {
    std::fs::read_dir(root).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_dir())
                && find_any_game_executable(&entry.path()).is_some()
                && metadata::identity(&entry.path()).is_ok()
        })
    })
}

fn determine_kind_from_version(version: &str) -> &'static str {
    if is_win32_version(version) {
        "GDK"
    } else {
        "UWP"
    }
}

fn read_appx_version_entry(path: &Path, root: &Path) -> Option<LaunchVersionEntry> {
    let folder = path.file_name()?.to_str()?;
    let display_path = absolute_display_path(root, path);
    let executable_path = match find_any_game_executable(path) {
        Some(executable_path) => executable_path,
        None => {
            debug!("跳过无效版本目录（缺少 exe）: {}", path.display());
            return None;
        }
    };

    let manifest_result = metadata::identity(path);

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

    let pe_version = match metadata::product_version(&executable_path) {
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

    #[cfg(windows)]
    let architecture = {
        use crate::core::minecraft::package_architecture::{inspect_executable, inspect_instance, PackageArchitecture};
        let actual = inspect_executable(&executable_path);
        if actual == PackageArchitecture::Unknown { inspect_instance(path).package } else { actual }
    };
    #[cfg(not(windows))]
    let architecture = Default::default();
    Some(LaunchVersionEntry {
        architecture,
        folder: Arc::<str>::from(folder),
        name: Arc::<str>::from(name),
        version,
        manifest_version,
        path: Arc::<str>::from(display_path),
        kind: Arc::<str>::from(kind),
        custom_icon_path: crate::core::version::icons::custom_version_icon_path(path)
            .map(|icon_path| Arc::<str>::from(icon_path.to_string_lossy().into_owned())),
        mod_loaders: Arc::from(
            crate::core::minecraft::mod_loaders::detect_installed_mod_loaders(path),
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
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| read_appx_version_entry(&entry.path(), folder))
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

/// Enumerates directory entries without opening manifests or executable mappings.
pub(super) fn discover(folder: &Path) -> Result<Vec<std::path::PathBuf>> {
    let _ui_io = crate::utils::ui_thread::blocking_scope("installed::discover");
    let entries = std::fs::read_dir(folder)
        .with_context(|| format!("读取版本目录失败: {}", folder.display()))?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.context("遍历版本目录失败")?;
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            paths.push(entry.path());
        }
    }
    Ok(paths)
}

pub(super) fn scan_discovered_serial(paths: &[std::path::PathBuf]) -> Vec<LaunchVersionEntry> {
    let _ui_io = crate::utils::ui_thread::blocking_scope("installed::scan_discovered_serial");
    let start = Instant::now();
    let versions: Vec<_> = paths.iter()
        .filter(|path| std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()))
        .filter_map(|path| read_appx_version_entry(path, path.parent()?))
        .collect();
    info!(entries = paths.len(), versions = versions.len(), elapsed_ms = start.elapsed().as_millis(),
        concurrency = 1, "本地小型版本目录扫描完成");
    versions
}

pub(super) fn scan_locations(paths: &[std::path::PathBuf]) -> Vec<LaunchVersionEntry> {
    paths
        .par_iter()
        .filter(|path| std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()))
        .filter_map(|path| read_appx_version_entry(path, path.parent()?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::list;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn scoped_catalog_scan_reads_only_requested_instances() {
        let directory = tempfile::tempdir().unwrap();
        for name in ["selected", "sibling"] {
            let instance = directory.path().join(name);
            std::fs::create_dir(&instance).unwrap();
            std::fs::write(instance.join("Minecraft.exe"), b"not an actual executable").unwrap();
            std::fs::write(
                instance.join("AppxManifest.xml"),
                r#"<Package><Identity Name="Minecraft" Version="1.2.3.4" /></Package>"#,
            )
            .unwrap();
        }
        let paths = [
            directory.path().join("selected"),
            directory.path().join("removed"),
        ];
        let entries = super::scan_locations(&paths);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].folder.as_ref(), "selected");
        assert_eq!(entries[0].version.as_ref(), "1.2.3.4");
    }

    #[test]
    fn small_serial_catalog_matches_parallel_scan_for_valid_and_missing_paths() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        for name in ["a", "b", "broken"] {
            let instance = root.join(name);
            std::fs::create_dir(&instance).unwrap();
            if name != "broken" {
                std::fs::write(instance.join("Minecraft.exe"), b"not an actual executable").unwrap();
                std::fs::write(instance.join("AppxManifest.xml"),
                    r#"<Package><Identity Name="Minecraft" Version="1.2.3.4" /></Package>"#).unwrap();
            }
        }
        std::fs::write(root.join("not_a_directory"), b"ignore").unwrap();
        let mut paths = super::discover(root).unwrap();
        assert_eq!(paths.len(), 3);
        paths.push(root.join("missing"));
        let mut serial = super::scan_discovered_serial(&paths);
        let mut parallel = super::scan_locations(&paths);
        serial.sort_by(|a,b| a.folder.cmp(&b.folder));
        parallel.sort_by(|a,b| a.folder.cmp(&b.folder));
        assert_eq!(serial, parallel);
        assert_eq!(serial.len(), 2);
    }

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
