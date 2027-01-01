//! Managed preparation of experimental Windows-on-ARM translation components.
//! Driver/system emulator replacement is never an ordinary dependency install.
//! Registration is inspected read-only, and the OS capability probe remains
//! authoritative regardless of which package is downloaded or configured.
mod package;

pub(crate) use package::{Component, PreparedState};

use crate::{
    core::minecraft::package_architecture::{self, PackageArchitecture},
    tasks::{
        TaskStage,
        task_manager::{
            ProgressUpdate, TaskControl, TaskFinishStatus, TaskOptions, TaskType, create_task,
            finish_task, reset_progress, task_control, update_progress,
        },
    },
};
use anyhow::{Context, Result, ensure};
use std::{
    io::ErrorKind,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use winreg::{
    RegKey,
    enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY},
};

const RELEASE_API: &str = "https://api.github.com/repos/ptitSeb/box64/releases/latest";
const MAX_RELEASE_RESPONSE: u64 = 4 * 1024 * 1024;
static BOX64_PREPARING: AtomicBool = AtomicBool::new(false);
static WOWBOX_PREPARING: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfiguredProvider {
    WindowsDefault,
    Box64Ec,
    WowBox64,
    Fex,
    Other,
    Unknown,
}

#[derive(Clone, Debug)]
pub(crate) struct ComponentStatus {
    pub component: Component,
    pub prepared: PreparedState,
    pub configured: ConfiguredProvider,
    pub configured_matches_prepared: Option<bool>,
}

pub(crate) fn supported() -> bool {
    package_architecture::host_architecture() == PackageArchitecture::Arm64
}

fn classify_provider(component: Component, value: &str) -> ConfiguredProvider {
    let value = value.trim();
    if value.is_empty()
        || (component == Component::WowBox64 && value.eq_ignore_ascii_case("xtajit.dll"))
    {
        ConfiguredProvider::WindowsDefault
    } else if component == Component::Box64Ec && value.eq_ignore_ascii_case("box64ec.dll") {
        ConfiguredProvider::Box64Ec
    } else if component == Component::WowBox64 && value.eq_ignore_ascii_case("wowbox64.dll") {
        ConfiguredProvider::WowBox64
    } else if (component == Component::Box64Ec && value.eq_ignore_ascii_case("libarm64ecfex.dll"))
        || (component == Component::WowBox64 && value.eq_ignore_ascii_case("libwow64fex.dll"))
    {
        ConfiguredProvider::Fex
    } else {
        ConfiguredProvider::Other
    }
}

fn configured(component: Component) -> ConfiguredProvider {
    let key = match component {
        Component::Box64Ec => r"SOFTWARE\Microsoft\Wow64\amd64",
        Component::WowBox64 => r"SOFTWARE\Microsoft\Wow64\x86",
    };
    let root = RegKey::predef(HKEY_LOCAL_MACHINE);
    let read = root
        .open_subkey_with_flags(key, KEY_READ | KEY_WOW64_64KEY)
        .and_then(|key| key.get_value::<String, _>(""));
    match read {
        Ok(value) => classify_provider(component, &value),
        Err(error) if error.kind() == ErrorKind::NotFound => ConfiguredProvider::WindowsDefault,
        Err(_) => ConfiguredProvider::Unknown,
    }
}

fn system_directory() -> Option<PathBuf> {
    let mut buffer = vec![0u16; 32768];
    let size = unsafe {
        windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut buffer))
    } as usize;
    (size != 0 && size < buffer.len())
        .then(|| PathBuf::from(std::ffi::OsString::from_wide(&buffer[..size])))
}

fn configured_match(
    component: Component,
    provider: ConfiguredProvider,
    verified: &package::Verified,
) -> Option<bool> {
    if !matches!(
        (component, provider),
        (Component::Box64Ec, ConfiguredProvider::Box64Ec)
            | (Component::WowBox64, ConfiguredProvider::WowBox64)
    ) {
        return None;
    }
    let system_file = system_directory()?.join(component.entry());
    match package::system_file_digest(&system_file) {
        Ok(hash) => Some(hash == verified.dll_sha256),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            Some(false)
        }
        Err(_) => None,
    }
}

/// Read only: this may verify the archive and DLL and must run off the UI thread.
pub(crate) fn inspect() -> Vec<ComponentStatus> {
    if !supported() {
        return Vec::new();
    }
    let root = crate::utils::file_ops::runtime_dir();
    Component::ALL
        .into_iter()
        .map(|component| {
            let configured = configured(component);
            let (prepared, configured_matches_prepared) =
                match package::read_current(&root, component) {
                    Ok(Some(verified)) => {
                        let matches = configured_match(component, configured, &verified);
                        (
                            PreparedState::Verified {
                                version: verified.version,
                                directory: verified.directory,
                            },
                            matches,
                        )
                    }
                    Ok(None) => (PreparedState::Missing, None),
                    Err(error) => (
                        PreparedState::Damaged {
                            detail: error.to_string(),
                        },
                        None,
                    ),
                };
            ComponentStatus {
                component,
                prepared,
                configured,
                configured_matches_prepared,
            }
        })
        .collect()
}

struct PreparationGuard(&'static AtomicBool);

impl PreparationGuard {
    fn acquire(component: Component) -> Result<Self> {
        let slot = match component {
            Component::Box64Ec => &BOX64_PREPARING,
            Component::WowBox64 => &WOWBOX_PREPARING,
        };
        ensure!(
            slot.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "Package preparation already running"
        );
        Ok(Self(slot))
    }
}
impl Drop for PreparationGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Cancel-safe, bounded response body. No bytes are written to disk until the
/// authoritative digest, package size and native PE architecture all match.
async fn body(
    response: reqwest::Response,
    limit: u64,
    control: &TaskControl,
    task: Option<&str>,
) -> Result<Vec<u8>> {
    let mut response = response
        .error_for_status()
        .map_err(|error| error.without_url())?;
    ensure!(
        response.content_length().is_none_or(|size| size <= limit),
        "Response too large"
    );
    let mut bytes = Vec::with_capacity(response.content_length().unwrap_or(0).min(limit) as usize);
    loop {
        let chunk = tokio::select! {
            biased;
            _ = control.wait_cancelled() => anyhow::bail!("Cancelled"),
            chunk = tokio::time::timeout(Duration::from_secs(20), response.chunk()) => {
                chunk.context("Response stopped")?.map_err(|error| error.without_url())?
            }
        };
        let Some(chunk) = chunk else { break };
        ensure!(
            bytes.len() as u64 + chunk.len() as u64 <= limit,
            "Response exceeds declared size"
        );
        bytes.extend_from_slice(&chunk);
        if let Some(task) = task {
            update_progress(task, ProgressUpdate::advance(chunk.len() as u64));
        }
    }
    Ok(bytes)
}

async fn official_release(
    component: Component,
    control: &TaskControl,
) -> Result<package::Artifact> {
    let client = crate::http::proxy::clients::client()?;
    let response = tokio::select! {
        biased;
        _ = control.wait_cancelled() => anyhow::bail!("Cancelled"),
        response = crate::github::api_request(&client, RELEASE_API).timeout(Duration::from_secs(60)).send() => {
            response.map_err(|error| error.without_url())?
        }
    };
    ensure!(
        response.url().scheme() == "https" && response.url().host_str() == Some("api.github.com"),
        "Unexpected release metadata origin"
    );
    let release =
        serde_json::from_slice(&body(response, MAX_RELEASE_RESPONSE, control, None).await?)?;
    package::select_release(component, release)
}

async fn download(
    artifact: &package::Artifact,
    control: &TaskControl,
    task: &str,
) -> Result<Vec<u8>> {
    let client = crate::http::proxy::clients::download_client()?;
    let candidates = crate::github::configured_download_urls(&artifact.url)
        .unwrap_or_else(|_| vec![artifact.url.clone()]);
    let mut last = None;
    // Configured mirrors are transport only: no release metadata is accepted
    // from them, and their bytes cannot bypass the official digest.
    for url in candidates {
        ensure!(!control.cancelled_requested(), "Cancelled");
        if !reqwest::Url::parse(&url).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
        }) {
            continue;
        }
        reset_progress(task, Some(artifact.size), Some(TaskStage::DOWNLOADING));
        let attempt = async {
            let response = tokio::select! {
                biased;
                _ = control.wait_cancelled() => anyhow::bail!("Cancelled"),
                response = client.get(&url).timeout(Duration::from_secs(180)).send() => {
                    response.map_err(|error| error.without_url())?
                }
            };
            ensure!(
                response.url().scheme() == "https",
                "Insecure asset redirect"
            );
            let bytes = body(response, artifact.size, control, Some(task)).await?;
            ensure!(
                bytes.len() as u64 == artifact.size && package::sha256(&bytes) == artifact.sha256,
                "Download SHA-256 or size mismatch"
            );
            Ok::<_, anyhow::Error>(bytes)
        }
        .await;
        match attempt {
            Ok(bytes) => return Ok(bytes),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("No valid download source")))
}

async fn run(
    component: Component,
    id: &str,
    control: Arc<TaskControl>,
) -> Result<package::Verified> {
    reset_progress(id, None, Some(TaskStage::RESOLVING_URL));
    let artifact = official_release(component, &control).await?;
    let root = crate::utils::file_ops::runtime_dir();
    reset_progress(id, None, Some(TaskStage::VERIFYING));
    let cached_root = root.clone();
    let cached_artifact = artifact.clone();
    let existing = tokio::task::spawn_blocking(move || {
        package::current_for_release(&cached_root, component, &cached_artifact)
    })
    .await??;
    ensure!(!control.cancelled_requested(), "Cancelled");
    if let Some(existing) = existing {
        return Ok(existing);
    }
    let bytes = download(&artifact, &control, id).await?;
    reset_progress(id, None, Some(TaskStage::EXTRACTING));
    tokio::task::spawn_blocking(move || {
        package::prepare(&root, component, &artifact, &bytes, || {
            control.cancelled_requested()
        })
    })
    .await?
}

pub(crate) fn start_prepare(component: Component) -> Result<String, String> {
    if !supported() {
        return Err("Windows-on-ARM host required".into());
    }
    let guard = PreparationGuard::acquire(component).map_err(|error| error.to_string())?;
    let task = create_task(
        TaskOptions::new(
            format!(
                "{} · {}",
                component.title(),
                t!("LaunchPrereq.emulation.prepare")
            ),
            TaskStage::READY,
        )
        .kind(TaskType::Operation)
        .in_current_scope(),
    )?;
    let id = task.clone();
    let spawned = crate::tasks::runtime::spawn_archive_task(task.clone(), async move {
        let _guard = guard;
        let Some(control) = task_control(&id) else {
            finish_task(
                &id,
                TaskFinishStatus::Error,
                Some("Task control unavailable".into()),
            );
            return;
        };
        let result = run(component, &id, Arc::clone(&control)).await;
        match result {
            // Selection was atomically committed (or already verified). A
            // late cancellation must not misrepresent a committed package.
            Ok(verified) => finish_task(
                &id,
                TaskFinishStatus::Completed,
                Some(format!("{} · {}", component.title(), verified.version)),
            ),
            Err(_) if control.cancelled_requested() => {
                finish_task(&id, TaskFinishStatus::Cancelled, None)
            }
            Err(error) => finish_task(&id, TaskFinishStatus::Error, Some(error.to_string())),
        }
    });
    if let Err(error) = spawned {
        finish_task(&task, TaskFinishStatus::Error, Some(error.clone()));
        return Err(error);
    }
    Ok(task)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_providers_are_not_execution_proof() {
        assert_eq!(
            classify_provider(Component::Box64Ec, ""),
            ConfiguredProvider::WindowsDefault
        );
        assert_eq!(
            classify_provider(Component::Box64Ec, "BOX64EC.dll"),
            ConfiguredProvider::Box64Ec
        );
        assert_eq!(
            classify_provider(Component::WowBox64, "xtajit.dll"),
            ConfiguredProvider::WindowsDefault
        );
        assert_eq!(
            classify_provider(Component::WowBox64, "wowbox64.dll"),
            ConfiguredProvider::WowBox64
        );
        assert_eq!(
            classify_provider(Component::Box64Ec, "libarm64ecfex.dll"),
            ConfiguredProvider::Fex
        );
        assert_eq!(
            classify_provider(Component::Box64Ec, "wowbox64.dll"),
            ConfiguredProvider::Other
        );
        assert_eq!(
            classify_provider(Component::WowBox64, r"D:\untrusted\wowbox64.dll"),
            ConfiguredProvider::Other
        );
    }
}

fn removal_allowed(component: Component) -> Result<()> {
    let x64 = configured(Component::Box64Ec);
    let x86 = configured(Component::WowBox64);
    ensure!(
        ![x64, x86].into_iter().any(|provider| matches!(
            provider,
            ConfiguredProvider::Other | ConfiguredProvider::Unknown
        )),
        "Cannot safely determine whether the system references this package"
    );
    ensure!(
        !matches!(
            (component, x64, x86),
            (Component::Box64Ec, ConfiguredProvider::Box64Ec, _)
                | (Component::WowBox64, _, ConfiguredProvider::WowBox64)
        ),
        "The system still selects this translation component"
    );
    Ok(())
}

pub(crate) fn start_remove(component: Component) -> Result<String, String> {
    if !supported() {
        return Err("Windows-on-ARM host required".into());
    }
    let guard = PreparationGuard::acquire(component).map_err(|error| error.to_string())?;
    let task = create_task(
        TaskOptions::new(
            format!("{} · {}", component.title(), t!("common.delete")),
            TaskStage::READY,
        )
        .kind(TaskType::Operation)
        .in_current_scope(),
    )?;
    let id = task.clone();
    let spawned = crate::tasks::runtime::spawn_archive_task(task.clone(), async move {
        let _guard = guard;
        let Some(control) = task_control(&id) else {
            finish_task(
                &id,
                TaskFinishStatus::Error,
                Some("Task control unavailable".into()),
            );
            return;
        };
        reset_progress(&id, None, Some(TaskStage::DELETING_ASSETS));
        let root = crate::utils::file_ops::runtime_dir();
        let worker_control = Arc::clone(&control);
        let result = tokio::task::spawn_blocking(move || {
            package::remove_cached(&root, component, || {
                ensure!(!worker_control.cancelled_requested(), "Cancelled");
                removal_allowed(component)
            })
        })
        .await;
        match result {
            Ok(Ok(())) => finish_task(
                &id,
                TaskFinishStatus::Completed,
                Some(component.title().into()),
            ),
            Ok(Err(_)) if control.cancelled_requested() => {
                finish_task(&id, TaskFinishStatus::Cancelled, None)
            }
            Ok(Err(error)) => finish_task(&id, TaskFinishStatus::Error, Some(error.to_string())),
            Err(error) => finish_task(&id, TaskFinishStatus::Error, Some(error.to_string())),
        }
    });
    if let Err(error) = spawned {
        finish_task(&task, TaskFinishStatus::Error, Some(error.clone()));
        return Err(error);
    }
    Ok(task)
}
